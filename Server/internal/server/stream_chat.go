package server

import (
	"encoding/json"
	"errors"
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
// The hub also carries the stream-request hardening that has no better home:
// the chat moderation policy (shared with REST, see chat_policy.go) and the
// per-IP login limiter.
type chatHub struct {
	srv     *Server
	mu      sync.Mutex
	clients map[string]map[*chatClient]struct{}

	// policy is the token-bucket/mute state for both WS and REST chat sends.
	policy *chatPolicy
	// loginLimiter bounds login attempts per (stream, client IP) per minute
	// (cfg.LoginPerMin; <=0 disables).
	loginLimiter *rateLimiter
}

func newChatHub(s *Server) *chatHub {
	return &chatHub{
		srv:          s,
		clients:      map[string]map[*chatClient]struct{}{},
		policy:       newChatPolicy(s.cfg),
		loginLimiter: newRateLimiter(s.cfg.LoginPerMin, time.Minute),
	}
}

// chatFrame is one queued outbound message; the type lets a WS close frame
// (1008 "chat_spam") flow through the same pump as text so ordering holds.
type chatFrame struct {
	typ  int
	data []byte
}

type chatClient struct {
	hub    *chatHub
	conn   *websocket.Conn
	send   chan chatFrame
	quit   chan struct{}
	st     *stream.Stream
	role   stream.Role
	nick   string
	pkey   string // chatPolicy identity key (token hash or client IP)
	closed atomic.Bool
	kicked atomic.Bool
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
	// A kicked client must not be cut off mid-flush: the write pump closes the
	// socket after the queued 1008 frame goes out (with a watchdog below).
	if !c.kicked.Load() {
		c.close()
	}
}

// broadcast pushes a JSON message to every chat socket of a stream. A client
// whose send buffer is full is disconnected (like the room hub's closeSlow)
// instead of silently losing the message — a dropped chat frame would desync
// it forever, and the client recovers with a full snapshot on reconnect.
// Close is deferred until after the hub lock is released; the client's own
// read pump then unregisters it (unregister takes hub.mu, so doing it under
// the lock would deadlock).
func (h *chatHub) broadcast(streamID string, msg map[string]any) {
	data, err := json.Marshal(msg)
	if err != nil {
		return
	}
	var slow []*chatClient
	h.mu.Lock()
	for c := range h.clients[streamID] {
		select {
		case c.send <- chatFrame{typ: websocket.TextMessage, data: data}:
		default:
			slow = append(slow, c)
		}
	}
	h.mu.Unlock()
	for _, c := range slow {
		if c.close() {
			log.Printf("stream chat %s: disconnecting slow client (send buffer full)", streamID)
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
		send: make(chan chatFrame, 128),
		quit: make(chan struct{}),
		st:   st,
		role: role,
		nick: nick,
		pkey: chatIdentityKey(st.ID(), role, bearerToken(r), s.clientIP(r)),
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
			// Raw byte cap first: oversized frames never touch the policy or
			// the store (code chat_too_long, socket stays open).
			if len(msg.Text) > chatMaxTextBytes {
				c.writeJSON(map[string]any{
					"type": "error", "code": "chat_too_long",
					"message": "Сообщение слишком большое (максимум 4 КБ)",
				})
				continue
			}
			// Burst/mute policy shared with REST. Rejections never close the
			// socket except the spam kick itself; audio/listening are not
			// affected.
			switch v := c.hub.policy.allow(c.pkey); {
			case v.kicked:
				// 5 rejections in 15s: ban banner, then close 1008 "chat_spam".
				c.kick()
				return
			case v.muted:
				c.writeJSON(chatWSErr("chat_muted", "Временный бан за спам, попробуйте позже", v.retryAfter))
				continue
			case v.rate:
				c.writeJSON(chatWSErr("rate_limited", "Слишком много сообщений, попробуйте позже", v.retryAfter))
				continue
			}
			message, err := c.st.AddChat(c.nick, msg.Text, c.role == stream.RoleHost, c.hub.srv.cfg.ChatMaxRunes)
			if err != nil {
				if errors.Is(err, stream.ErrChatTooLong) {
					c.writeJSON(map[string]any{
						"type": "error", "code": "chat_too_long",
						"message": chatTooLongMessage(c.hub.srv.cfg.ChatMaxRunes),
					})
				} else {
					c.writeJSON(map[string]any{"type": "error", "code": "bad_request", "message": err.Error()})
				}
				continue
			}
			c.hub.broadcast(c.st.ID(), map[string]any{"type": "chat", "message": message})
		default:
			c.writeJSON(map[string]any{"type": "error", "code": "bad_request", "message": "Неизвестный тип сообщения"})
		}
	}
}

// chatWSErr builds a policy error frame; retryAfter is unix-ms of wait left.
func chatWSErr(code, message string, retryAfter time.Duration) map[string]any {
	return map[string]any{
		"type":       "error",
		"code":       code,
		"message":    message,
		"retryAfter": retryAfter.Milliseconds(),
	}
}

// kick sends the chat_kicked notice followed by a 1008/chat_spam close frame
// through the write pump (so both reach the client in order), then lets the
// pump finish the socket. The identity stays muted in the shared policy, so
// reconnects get chat_muted until cfg.ChatMute elapses.
func (c *chatClient) kick() {
	c.kicked.Store(true)
	notice, _ := json.Marshal(map[string]any{
		"type":    "error",
		"code":    "chat_kicked",
		"message": "Временный бан за спам",
	})
	closeMsg := websocket.FormatCloseMessage(websocket.ClosePolicyViolation, chatKickCloseReason)
	queued := c.enqueue(chatFrame{typ: websocket.TextMessage, data: notice}) &&
		c.enqueue(chatFrame{typ: websocket.CloseMessage, data: closeMsg})
	if !queued {
		// Buffer already full (a slow client): make the close best-effort via
		// a control frame — WriteControl is safe alongside the write pump —
		// and tear the socket down.
		_ = c.conn.WriteControl(websocket.CloseMessage, closeMsg, time.Now().Add(writeWait))
		c.close()
		return
	}
	// The write pump closes the socket after flushing; this watchdog covers a
	// write pump stuck on a dead peer so the kick always lands.
	time.AfterFunc(3*time.Second, func() { c.close() })
}

func (c *chatClient) enqueue(f chatFrame) bool {
	select {
	case c.send <- f:
		return true
	default:
		return false
	}
}

func (c *chatClient) writePump() {
	ticker := time.NewTicker(pingPeriod)
	defer ticker.Stop()
	for {
		select {
		case f, ok := <-c.send:
			c.conn.SetWriteDeadline(time.Now().Add(writeWait))
			if !ok {
				c.conn.Close()
				return
			}
			if err := c.conn.WriteMessage(f.typ, f.data); err != nil {
				c.close()
				return
			}
			if f.typ == websocket.CloseMessage {
				// The kick frame made it out: end the socket cleanly.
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
	c.enqueue(chatFrame{typ: websocket.TextMessage, data: data})
}

func (c *chatClient) close() bool {
	if c.closed.CompareAndSwap(false, true) {
		close(c.quit)
		c.conn.Close()
		return true
	}
	return false
}
