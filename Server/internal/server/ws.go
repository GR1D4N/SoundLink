package server

import (
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net/http"
	"sync"
	"sync/atomic"
	"time"

	"github.com/gorilla/websocket"

	"soundlink/server/internal/extract"
	"soundlink/server/internal/model"
	"soundlink/server/internal/netguard"
	"soundlink/server/internal/room"
)

// Hub owns the realtime WebSocket connections per room. State/queue broadcasts
// are pushed on every mutation (room manager hooks) plus presence updates on
// join/leave. Commands mutate the room through the same code paths as REST.
type Hub struct {
	srv      *Server
	mu       sync.Mutex
	clients  map[string]map[*client]struct{} // roomID -> connections
	nextID   atomic.Int64
	upgrader websocket.Upgrader
}

func newHub(s *Server) *Hub {
	return &Hub{
		srv:     s,
		clients: map[string]map[*client]struct{}{},
		upgrader: websocket.Upgrader{
			ReadBufferSize:  4096,
			WriteBufferSize: 64 << 10,
			// Room access is token-gated (bearer), not origin-gated.
			CheckOrigin: func(r *http.Request) bool { return true },
		},
	}
}

type client struct {
	hub      *Hub
	conn     *websocket.Conn
	send     chan []byte
	quit     chan struct{}
	room     *room.Room
	listener *room.Listener
	role     room.Role
	closed   atomic.Bool
}

const (
	writeWait      = 10 * time.Second
	pongWait       = 75 * time.Second
	pingPeriod     = 25 * time.Second
	maxMessageSize = 32 << 10
)

// handleWS upgrades to the room's realtime channel.
func (s *Server) handleWS(w http.ResponseWriter, r *http.Request) {
	rm, role, ok := s.auth(w, r, false)
	if !ok {
		return
	}
	conn, err := s.hub.upgrader.Upgrade(w, r, nil)
	if err != nil {
		log.Printf("ws upgrade: %v", err)
		return
	}
	s.hub.serve(rm, role, conn)
}

func (h *Hub) serve(rm *room.Room, role room.Role, conn *websocket.Conn) {
	c := &client{
		hub:      h,
		conn:     conn,
		send:     make(chan []byte, 128),
		quit:     make(chan struct{}),
		room:     rm,
		listener: &room.Listener{ID: h.nextID.Add(1)},
		role:     role,
	}
	h.register(c)
	defer h.unregister(c)

	// Register with the room *before* taking the snapshot: the welcome then
	// already counts this listener, and a mutation racing with the handshake is
	// either visible in the snapshot or delivered as a regular broadcast. The
	// old order (welcome first) silently lost mutations in that window.
	rm.AddListener(c.listener)
	// welcome carries the full snapshot so joining needs no extra REST round-trip.
	c.writeJSON(map[string]any{
		"type":       "welcome",
		"role":       role.String(),
		"room":       publicRoom(rm.Snapshot()),
		"queueRev":   rm.QueueRev(),
		"serverTime": time.Now().UnixMilli(),
		"ticketTTL":  int64(h.srv.cfg.TicketTTL.Seconds()),
	})
	h.broadcastPresence(rm.ID())

	go c.writePump()
	c.readPump()
}

func (h *Hub) register(c *client) {
	h.mu.Lock()
	defer h.mu.Unlock()
	id := c.room.ID()
	if h.clients[id] == nil {
		h.clients[id] = map[*client]struct{}{}
	}
	h.clients[id][c] = struct{}{}
}

func (h *Hub) unregister(c *client) {
	h.mu.Lock()
	id := c.room.ID()
	if m, ok := h.clients[id]; ok {
		if _, exists := m[c]; exists {
			delete(m, c)
			if len(m) == 0 {
				delete(h.clients, id)
			}
		}
	}
	h.mu.Unlock()
	if _, froze := c.room.RemoveListener(c.listener); froze {
		h.srv.mgr.Flush(c.room)
	}
	h.broadcastPresence(id)
	c.close()
}

// closeRoom kicks all clients of a deleted room.
func (h *Hub) closeRoom(roomID string) {
	h.mu.Lock()
	clients := h.clients[roomID]
	delete(h.clients, roomID)
	h.mu.Unlock()
	for c := range clients {
		c.writeJSON(map[string]any{"type": "error", "code": "room_deleted", "message": "Комната удалена"})
		c.close()
	}
}

// ------------------------------------------------------------- broadcast ---

// broadcastState is the room.Manager.OnState hook: push a `state` message.
func (h *Hub) broadcastState(rm *room.Room) {
	// Playback just moved: warm the current and next streams while the
	// clients are still reading the state, so their first byte request hits a
	// ready source instead of starting yt-dlp.
	h.srv.prewarmPlayback(rm)
	msg := h.srv.statePayload(rm)
	msg["type"] = "state"
	h.push(rm.ID(), msg)
}

// broadcastQueue is the room.Manager.OnQueue hook: push the full queue snapshot.
func (h *Hub) broadcastQueue(rm *room.Room) {
	msg := h.srv.queuePayload(rm)
	msg["type"] = "queue"
	h.push(rm.ID(), msg)
}

func (h *Hub) broadcastPresence(roomID string) {
	rm, ok := h.srv.mgr.Get(roomID)
	if !ok {
		return
	}
	h.push(roomID, map[string]any{
		"type":      "presence",
		"listeners": rm.ListenerCount(),
	})
}

func (h *Hub) push(roomID string, msg map[string]any) {
	data, err := json.Marshal(msg)
	if err != nil {
		return
	}
	// Collect overflowing clients under the hub lock, but close them only after
	// unlocking: close() takes the room lock briefly and must never run while
	// hub.mu is held.
	var slow []*client
	h.mu.Lock()
	for c := range h.clients[roomID] {
		select {
		case c.send <- data:
		default:
			slow = append(slow, c)
		}
	}
	h.mu.Unlock()
	for _, c := range slow {
		c.closeSlow()
	}
}

// closeSlow disconnects a client whose outbound buffer overflowed. Dropping a
// message would leave that client permanently out of sync, so it is dropped
// instead: the client reconnects with backoff and receives a full snapshot.
func (c *client) closeSlow() {
	if c.close() {
		log.Printf("ws room %s: disconnecting slow client (send buffer full)", c.room.ID())
	}
}

// ------------------------------------------------------------- read pump ---

type wsMessage struct {
	Type       string          `json:"type"`
	ClientTime int64           `json:"clientTime"`
	Ref        string          `json:"ref"`
	Name       string          `json:"name"`
	Args       json.RawMessage `json:"args"`
}

func (c *client) readPump() {
	conn := c.conn
	conn.SetReadLimit(maxMessageSize)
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
		var msg wsMessage
		if err := json.Unmarshal(data, &msg); err != nil {
			c.writeJSON(map[string]any{"type": "error", "code": "bad_request", "message": "Некорректный JSON"})
			continue
		}
		switch msg.Type {
		case "ping":
			c.writeJSON(map[string]any{
				"type":       "pong",
				"clientTime": msg.ClientTime,
				"serverTime": time.Now().UnixMilli(),
			})
		case "cmd":
			c.handleCommand(msg)
		default:
			c.writeJSON(map[string]any{"type": "error", "code": "bad_request", "message": "Неизвестный тип сообщения"})
		}
	}
}

type cmdArgs struct {
	TrackID  string        `json:"trackID"`
	Position *float64      `json:"position"`
	Enabled  *bool         `json:"enabled"`
	URL      string        `json:"url"`
	Tracks   []model.Track `json:"tracks"`
	Queue    []string      `json:"queue"`
}

func (c *client) handleCommand(msg wsMessage) {
	rm := c.room
	if !rm.CanControl(c.role) {
		c.writeJSON(map[string]any{
			"type": "error", "ref": msg.Ref, "code": "forbidden",
			"message": "Комната управляется только хостом — включите «Общий доступ» на стороне хоста",
		})
		return
	}
	var args cmdArgs
	if len(msg.Args) > 0 {
		if err := json.Unmarshal(msg.Args, &args); err != nil {
			c.writeJSON(map[string]any{"type": "error", "ref": msg.Ref, "code": "bad_request", "message": "Некорректные аргументы"})
			return
		}
	}
	err := c.execute(msg.Name, args)
	if err != nil {
		code := "bad_request"
		switch {
		case errors.Is(err, room.ErrForbidden), errors.Is(err, extract.ErrLocalFilesDisabled), errors.Is(err, extract.ErrLocalFilesHostOnly):
			code = "forbidden"
		case errors.Is(err, extract.ErrToolMissing), errors.Is(err, extract.ErrNothingFound), errors.Is(err, extract.ErrToolFailed), errors.Is(err, extract.ErrTooLarge), errors.Is(err, extract.ErrLocalFileNotFound):
			code = "extract_failed"
		case errors.Is(err, errRateLimited):
			code = "rate_limited"
		case errors.Is(err, room.ErrTrackUnknown), errors.Is(err, room.ErrQueueEmpty):
			code = "bad_request"
		}
		c.writeJSON(map[string]any{"type": "error", "ref": msg.Ref, "code": code, "message": err.Error()})
		return
	}
	c.writeJSON(map[string]any{"type": "ack", "ref": msg.Ref, "name": msg.Name, "serverTime": time.Now().UnixMilli()})
	// state/queue broadcasts happen through the room mutation hooks.
}

func (c *client) execute(name string, args cmdArgs) error {
	rm := c.room
	switch name {
	case "play":
		pos := -1.0
		if args.Position != nil {
			pos = *args.Position
		}
		return rm.Play(args.TrackID, pos)
	case "pause":
		rm.Pause()
		return nil
	case "resume":
		return rm.Resume()
	case "seek":
		if args.Position == nil {
			return fmt.Errorf("%w: position required", room.ErrBadRequest)
		}
		return rm.Seek(*args.Position)
	case "next":
		return rm.Next()
	case "prev":
		return rm.Previous()
	case "shuffle":
		return rm.Shuffle(args.TrackID)
	case "repeat":
		if args.Enabled == nil {
			return fmt.Errorf("%w: enabled required", room.ErrBadRequest)
		}
		rm.SetRepeat(*args.Enabled)
		return nil
	case "addURL":
		if !c.hub.srv.extractLimiter.Allow("extract:ws:" + rm.ID()) {
			return errRateLimited
		}
		allowLocal := c.hub.srv.localFilesAllowed(c.role)
		allowPrivate := c.hub.srv.cfg.AllowPrivateSources
		if extract.IsLocalSource(args.URL) {
			if !allowLocal {
				if c.hub.srv.cfg.AllowLocalFiles {
					return extract.ErrLocalFilesHostOnly
				}
				return extract.ErrLocalFilesDisabled
			}
			if err := validateLocalSource(args.URL); err != nil {
				return err
			}
		} else {
			normalized, err := extract.NormalizeURL(args.URL)
			if err != nil {
				return err
			}
			// Same pre-flight SSRF check as the REST route: without it the
			// background extractor (yt-dlp) would be the first component to
			// touch a user-supplied private address.
			if err := netguard.ValidateSourceURL(normalized.String(), allowPrivate); err != nil {
				return fmt.Errorf("%w: %v", room.ErrBadRequest, err)
			}
		}
		// Extraction runs in the background; progress arrives as queue
		// broadcasts (and failures as room error messages).
		c.hub.srv.extractInBackground(rm, args.URL, allowLocal)
		return nil
	case "addTracks":
		if len(args.Tracks) == 0 {
			return fmt.Errorf("%w: tracks required", room.ErrBadRequest)
		}
		tracks, err := c.hub.srv.prepareTracks(args.Tracks, c.hub.srv.localFilesAllowed(c.role))
		if err != nil {
			return err
		}
		for i := range tracks {
			tracks[i].ID = room.NewTrackID()
			tracks[i].StreamURL = nil
		}
		rm.AddTracks(tracks)
		return nil
	case "removeTrack":
		return rm.RemoveTrack(args.TrackID)
	case "reorder":
		return rm.ReorderQueue(args.Queue)
	default:
		return fmt.Errorf("%w: unknown command %q", room.ErrBadRequest, name)
	}
}

// ------------------------------------------------------------- write pump --

func (c *client) writePump() {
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

func (c *client) writeJSON(v any) {
	data, err := json.Marshal(v)
	if err != nil {
		return
	}
	select {
	case c.send <- data:
	default:
		// The queue is full: the client cannot keep up, so drop the connection
		// (it will reconnect and resync) rather than silently losing messages.
		c.closeSlow()
	}
}

func (c *client) close() bool {
	if !c.closed.CompareAndSwap(false, true) {
		return false
	}
	close(c.quit)
	c.conn.Close()
	return true
}
