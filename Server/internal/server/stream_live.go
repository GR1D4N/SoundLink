package server

import (
	"net/http"
	"strconv"
	"sync"
	"time"

	"github.com/gorilla/websocket"
)

// liveHub fan-outs the broadcaster's ADTS AAC frames to HTTP listeners. It is
// deliberately tiny and in-memory: a live stream has no rewind/history, new
// listeners start from a short tail so playback begins almost immediately.
type liveHub struct {
	srv *Server

	mu    sync.Mutex
	rooms map[string]*liveRoom
}

type liveRoom struct {
	live      bool
	buf       []byte
	subs      map[*liveSub]struct{}
	bytes     int64
	at        time.Time
	lastFrame time.Time
	// ingest is the single broadcaster socket currently allowed to publish;
	// ingestGen identifies its generation so a superseded handler can tell it
	// no longer owns the stream.
	ingest    *websocket.Conn
	ingestGen int64
}

type liveSub struct {
	ch chan []byte
}

const (
	// liveTail keeps a short recent audio chunk so a new listener starts almost
	// immediately. It is intentionally small: replaying minutes of old audio is
	// worse than a tiny bit of initial buffering.
	liveTail = 32 << 10
	// liveSubBuffer bounds per-listener backlog; slow listeners drop frames
	// instead of stalling the broadcaster.
	liveSubBuffer = 192
)

func newLiveHub(s *Server) *liveHub {
	return &liveHub{srv: s, rooms: map[string]*liveRoom{}}
}

func (h *liveHub) roomLocked(id string) *liveRoom {
	room := h.rooms[id]
	if room == nil {
		room = &liveRoom{subs: map[*liveSub]struct{}{}}
		h.rooms[id] = room
	}
	return room
}

// claimIngest makes conn the only broadcaster socket for a stream and returns
// a generation token. A previous publisher is evicted: its socket is closed so
// a single stream can never be fed by two connections.
func (h *liveHub) claimIngest(id string, conn *websocket.Conn) (gen int64) {
	h.mu.Lock()
	room := h.roomLocked(id)
	old := room.ingest
	room.ingestGen++
	gen = room.ingestGen
	room.ingest = conn
	h.mu.Unlock()
	if old != nil && old != conn {
		_ = old.Close()
	}
	return gen
}

// isIngestOwner reports whether the given generation still owns publishing.
func (h *liveHub) isIngestOwner(id string, gen int64) bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	room := h.rooms[id]
	return room != nil && room.ingest != nil && room.ingestGen == gen
}

// releaseIngest gives up publishing rights for gen and reports whether gen
// still owned the stream. Ownership check, live-state reset and tail drop
// happen under one lock, so a superseded handler can never switch off a newer
// publisher's broadcast.
func (h *liveHub) releaseIngest(id string, gen int64) bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	room := h.rooms[id]
	if room == nil || room.ingest == nil || room.ingestGen != gen {
		return false
	}
	room.ingest = nil
	room.live = false
	// The old audio must not be replayed to a reconnecting listener.
	room.buf = room.buf[:0]
	room.lastFrame = time.Time{}
	if len(room.subs) == 0 {
		delete(h.rooms, id)
	}
	return true
}

// publish appends a frame to the tail and fans it out. Frames for unknown
// rooms are dropped instead of resurrecting a room entry.
func (h *liveHub) publish(id string, data []byte) {
	if len(data) == 0 {
		return
	}
	chunk := append([]byte(nil), data...)
	h.mu.Lock()
	room := h.rooms[id]
	if room == nil {
		h.mu.Unlock()
		return
	}
	// A long gap means the broadcaster switched source or stalled. Do not let
	// new listeners receive a stale tail from before the gap (it would sound
	// like a short looping fragment).
	if !room.lastFrame.IsZero() && time.Since(room.lastFrame) > 2*time.Second {
		room.buf = room.buf[:0]
	}
	room.bytes += int64(len(chunk))
	room.at = time.Now()
	room.lastFrame = room.at
	room.buf = append(room.buf, chunk...)
	if len(room.buf) > liveTail*2 {
		trimmed := make([]byte, liveTail)
		copy(trimmed, room.buf[len(room.buf)-liveTail:])
		room.buf = trimmed
	}
	for sub := range room.subs {
		select {
		case sub.ch <- chunk:
		default:
			// Listener is too slow: skip this frame. ADTS is self-synchronising,
			// so the decoder recovers on the next frame boundary.
		}
	}
	h.mu.Unlock()
}

// setLive flips the broadcast state and returns the current listener count.
func (h *liveHub) setLive(id string, live bool) int {
	h.mu.Lock()
	defer h.mu.Unlock()
	room := h.roomLocked(id)
	room.live = live
	if live {
		room.at = time.Now()
	} else {
		// The old audio must not be replayed to a reconnecting listener.
		room.buf = room.buf[:0]
		room.lastFrame = time.Time{}
		if len(room.subs) == 0 {
			delete(h.rooms, id)
			return 0
		}
	}
	return len(room.subs)
}

// recentAudio reports whether the broadcaster sent a frame recently.
func (h *liveHub) recentAudio(id string, maxAge time.Duration) bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	room := h.rooms[id]
	return room != nil && !room.lastFrame.IsZero() && time.Since(room.lastFrame) <= maxAge
}

// resetTail drops the buffered recent audio without changing the live state.
// Used when the broadcaster switches capture source.
func (h *liveHub) resetTail(id string) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if room := h.rooms[id]; room != nil {
		room.buf = room.buf[:0]
	}
}

func (h *liveHub) isLive(id string) bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	room := h.rooms[id]
	return room != nil && room.live
}

func (h *liveHub) count(id string) int {
	h.mu.Lock()
	defer h.mu.Unlock()
	if room := h.rooms[id]; room != nil {
		return len(room.subs)
	}
	return 0
}

// subscribe returns the current tail plus a frame channel for one listener.
func (h *liveHub) subscribe(id string) (tail []byte, sub *liveSub, count int, ok bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	room := h.rooms[id]
	if room == nil || !room.live {
		return nil, nil, 0, false
	}
	if !room.lastFrame.IsZero() && time.Since(room.lastFrame) <= 2*time.Second {
		tail = append([]byte(nil), room.buf...)
	}
	sub = &liveSub{ch: make(chan []byte, liveSubBuffer)}
	room.subs[sub] = struct{}{}
	return tail, sub, len(room.subs), true
}

func (h *liveHub) unsubscribe(id string, sub *liveSub) int {
	h.mu.Lock()
	defer h.mu.Unlock()
	room := h.rooms[id]
	if room == nil {
		return 0
	}
	delete(room.subs, sub)
	return len(room.subs)
}

// close drops all listeners of a finished stream and closes the broadcaster's
// socket so it cannot keep pushing audio into a deleted room.
func (h *liveHub) close(id string) {
	h.mu.Lock()
	room := h.rooms[id]
	delete(h.rooms, id)
	var ingest *websocket.Conn
	if room != nil {
		ingest, room.ingest = room.ingest, nil
		room.ingestGen++
	}
	h.mu.Unlock()
	if ingest != nil {
		_ = ingest.Close()
	}
	if room == nil {
		return
	}
	for sub := range room.subs {
		close(sub.ch)
	}
}

// handleLive serves the listener audio stream:
// GET /stream/{id}/live?exp=&t= (anonymous ticket, valid while live).
func (h *liveHub) handleLive(w http.ResponseWriter, r *http.Request) {
	id := r.PathValue("id")
	exp, _ := strconv.ParseInt(r.URL.Query().Get("exp"), 10, 64)
	token := r.URL.Query().Get("t")
	if !h.srv.stm.VerifyTicket(id, token, exp) {
		http.Error(w, "forbidden", http.StatusForbidden)
		return
	}
	st, ok := h.srv.stm.Get(id)
	if !ok {
		http.NotFound(w, r)
		return
	}
	// Do not hand AVPlayer a live URL that has no audio flowing: it would fail
	// and the client would reconnect in a loop, replaying the stale tail.
	if !h.recentAudio(id, 3*time.Second) {
		http.Error(w, "audio not ready", http.StatusConflict)
		return
	}
	// Fan-out cap (plan §2.1): refuse new listeners before subscribing so a
	// viral stream cannot pile up unbounded per-listener buffers. 0 = unlimited.
	// listeners_full + Retry-After: 10 lets clients back off politely.
	if lim := h.srv.cfg.MaxLiveListeners; lim > 0 && h.count(id) >= lim {
		w.Header().Set("Retry-After", "10")
		writeErr(w, http.StatusServiceUnavailable, "listeners_full", "Слишком много слушателей, попробуйте позже")
		return
	}
	tail, sub, count, ok := h.subscribe(id)
	if !ok {
		http.Error(w, "stream is not live", http.StatusConflict)
		return
	}
	defer func() {
		remaining := h.unsubscribe(id, sub)
		h.srv.chatHub.broadcastPresence(id, remaining)
	}()
	st.Touch()
	h.srv.chatHub.broadcastPresence(id, count)

	header := w.Header()
	header.Set("Content-Type", "audio/aac")
	header.Set("Cache-Control", "no-store")
	header.Set("Accept-Ranges", "none")
	header.Set("X-Content-Type-Options", "nosniff")
	w.WriteHeader(http.StatusOK)
	rc := http.NewResponseController(w)
	_ = rc.Flush()

	if len(tail) > 0 {
		if _, err := w.Write(tail); err != nil {
			return
		}
		_ = rc.Flush()
	}

	ctx := r.Context()
	for {
		select {
		case <-ctx.Done():
			return
		case data, open := <-sub.ch:
			if !open {
				return
			}
			if _, err := w.Write(data); err != nil {
				return
			}
			if err := rc.Flush(); err != nil {
				return
			}
		}
	}
}
