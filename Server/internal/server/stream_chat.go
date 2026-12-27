package server

import (
	"encoding/json"
	"log"
	"net/http"
	"sync"
	"sync/atomic"
	"time"

	"github.com/gorilla/websocket"

	"soundlink/server/internal/stream"
)

// chatHub owns the realtime chat sockets of every live stream. Sockets are
// keyed by stream id and closed as soon as the broadcaster ends the stream.
type chatHub struct {
	srv     *Server
	mu      sync.Mutex
	clients map[string]map[*chatClient]struct{}
}

func newChatHub(s *Server) *chatHub {
	return &chatHub{srv: s, clients: map[string]map[*chatClient]struct{}{}}
}

type chatClient struct {
	hub    *chatHub
	conn   *websocket.Conn
	send   chan []byte
	quit   chan struct{}
	st     *stream.Stream
	role   stream.Role
	nick   string
	closed atomic.Bool
}

func (h *chatHub) register(c *chatClient) {
	h.mu.Lock()
	defer h.mu.Unlock()
	id := c.st.ID()
	if h.clients[id] == nil {
		h.clients[id] = map[*chatClient]struct{}{}
	}
	h.clients[id][c] = struct{}{}
}

func (h *chatHub) unregister(c *chatClient) {
	h.mu.Lock()
	id := c.st.ID()
	if m, ok := h.clients[id]; ok {
		delete(m, c)
		if len(m) == 0 {
			delete(h.clients, id)
		}
	}
	h.mu.Unlock()
	c.close()
}

// broadcast pushes a JSON message to every chat socket of a stream.
func (h *chatHub) broadcast(streamID string, msg map[string]any) {
	data, err := json.Marshal(msg)
	if err != nil {
		return
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	for c := range h.clients[streamID] {
		select {
		case c.send <- data:
		default:
		}
	}
}

func (h *chatHub) broadcastPresence(streamID string, listeners int) {
	h.broadcast(streamID, map[string]any{
		"type":       "presence",
		"listeners":  listeners,
		"serverTime": time.Now().UnixMilli(),
	})
}

func (h *chatHub) broadcastStatus(st *stream.Stream, listeners int) {
	h.broadcast(st.ID(), map[string]any{
		"type":       "status",
		"live":       st.Live(),
		"listeners":  listeners,
		"serverTime": time.Now().UnixMilli(),
	})
}

// closeStream notifies everyone that the broadcast ended and disconnects them.
func (h *chatHub) closeStream(streamID string, payload map[string]any) {
	h.mu.Lock()
	clients := h.clients[streamID]
	delete(h.clients, streamID)
	h.mu.Unlock()
	for c := range clients {
		c.writeJSON(payload)
		go func(c *chatClient) {
			time.Sleep(150 * time.Millisecond)
			c.close()
		}(c)
	}
}

// handleStreamWS upgrades a chat connection:
// GET /api/v1/streams/{id}/ws?token=guest|user|host
func (s *Server) handleStreamWS(w http.ResponseWriter, r *http.Request) {
	st, role, nick, ok := s.streamAuth(w, r, false)
	if !ok {
		return
	}
	conn, err := s.chatHub.srv.hub.upgrader.Upgrade(w, r, nil)
	if err != nil {
		log.Printf("stream ws upgrade: %v", err)
		return
	}
	c := &chatClient{
		hub:  s.chatHub,
		conn: conn,
		send: make(chan []byte, 128),
		quit: make(chan struct{}),
		st:   st,
		role: role,
		nick: nick,
	}
	s.chatHub.register(c)
	defer s.chatHub.unregister(c)
	st.Touch()

	c.writeJSON(map[string]any{
		"type":       "welcome",
		"role":       role.String(),
		"nick":       nick,
		"stream":     publicStream(st, s.live.count(st.ID())),
		"chat":       st.Messages(),
		"serverTime": time.Now().UnixMilli(),
		"ticketTTL":  int64(s.cfg.TicketTTL.Seconds()),
	})

	go c.writePump()
	c.readPump()
}

func (c *chatClient) readPump() {
	conn := c.conn
	conn.SetReadLimit(64 << 10)
	conn.SetReadDeadline(time.Now().Add(pongWait))
	conn.SetPongHandler(func(string) error {
		conn.SetReadDeadline(time.Now().Add(pongWait))
		return nil
	})
	for {
		_, data, err := conn.ReadMessage()
		if err != nil {
			return
		}
		conn.SetReadDeadline(time.Now().Add(pongWait))
		var msg struct {
			Type       string `json:"type"`
			ClientTime int64  `json:"clientTime"`
			Text       string `json:"text"`
		}
		if err := json.Unmarshal(data, &msg); err != nil {
			c.writeJSON(map[string]any{"type": "error", "code": "bad_request", "message": "Некорректный JSON"})
			continue
		}
		switch msg.Type {
		case "ping":
			c.writeJSON(map[string]any{"type": "pong", "clientTime": msg.ClientTime, "serverTime": time.Now().UnixMilli()})
		case "chat":
			if c.role != stream.RoleHost && c.role != stream.RoleUser {
				c.writeJSON(map[string]any{"type": "error", "code": "login_required", "message": "Сначала войдите в чат"})
				continue
			}
			message, err := c.st.AddChat(c.nick, msg.Text, c.role == stream.RoleHost)
			if err != nil {
				c.writeJSON(map[string]any{"type": "error", "code": "bad_request", "message": err.Error()})
				continue
			}
			c.hub.broadcast(c.st.ID(), map[string]any{"type": "chat", "message": message})
		default:
			c.writeJSON(map[string]any{"type": "error", "code": "bad_request", "message": "Неизвестный тип сообщения"})
		}
	}
}

func (c *chatClient) writePump() {
	ticker := time.NewTicker(pingPeriod)
	defer ticker.Stop()
	for {
		select {
		case data, ok := <-c.send:
			c.conn.SetWriteDeadline(time.Now().Add(writeWait))
			if !ok {
				c.conn.Close()
				return
			}
			if err := c.conn.WriteMessage(websocket.TextMessage, data); err != nil {
				c.close()
				return
			}
		case <-ticker.C:
			c.conn.SetWriteDeadline(time.Now().Add(writeWait))
			if err := c.conn.WriteMessage(websocket.PingMessage, nil); err != nil {
				c.close()
				return
			}
		case <-c.quit:
			return
		}
	}
}

func (c *chatClient) writeJSON(v any) {
	data, err := json.Marshal(v)
	if err != nil {
		return
	}
	select {
	case c.send <- data:
	default:
	}
}

func (c *chatClient) close() {
	if c.closed.CompareAndSwap(false, true) {
		close(c.quit)
		c.conn.Close()
	}
}
