package server

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"time"

	"github.com/gorilla/websocket"

	"soundlink/server/internal/stream"
)

// ------------------------------------------------------------- handlers -----

// handleServerLink exposes the server's canonical public address plus the
// universal join prefix. Clients use it to fill the "server" field and build
// share links; the server itself decides from the id whether a link points to
// a room or to a live stream.
func (s *Server) handleServerLink(w http.ResponseWriter, r *http.Request) {
	base := s.baseURL(r)
	writeJSON(w, http.StatusOK, map[string]any{
		"product":  "soundlink-server",
		"baseUrl":  base,
		"joinURL":  base + "/j",
		"kinds":    []string{"room", "stream"},
		"features": s.features(),
	})
}

func (s *Server) features() []string {
	features := []string{"rooms", "streams", "ws-sync", "stream-proxy", "uploads", "vk", "stream-chat"}
	if s.ex.HasTool() {
		features = append(features, "ytdlp")
	}
	return features
}

func publicStream(st *stream.Stream, listeners int) map[string]any {
	return map[string]any{
		"id":        st.ID(),
		"name":      st.Name(),
		"createdAt": st.CreatedAt(),
		"live":      st.Live(),
		"listeners": listeners,
	}
}

func (s *Server) streamShareURL(r *http.Request, st *stream.Stream) string {
	return fmt.Sprintf("%s/s/%s#%s", s.baseURL(r), st.ID(), st.GuestToken())
}

// streamAuth resolves the stream and the caller's role. Unknown ids and bad
// tokens answer identically (404) so live streams cannot be enumerated.
func (s *Server) streamAuth(w http.ResponseWriter, r *http.Request, needHost bool) (*stream.Stream, stream.Role, string, bool) {
	id := r.PathValue("id")
	st, ok := s.stm.Get(id)
	if !ok {
		writeErr(w, http.StatusNotFound, "not_found", "Трансляция не найдена")
		return nil, stream.RoleNone, "", false
	}
	role, nick := st.Authorize(bearerToken(r))
	if role == stream.RoleNone {
		writeErr(w, http.StatusNotFound, "not_found", "Трансляция не найдена")
		return nil, stream.RoleNone, "", false
	}
	if needHost && role != stream.RoleHost {
		writeErr(w, http.StatusForbidden, "forbidden", "Трансляцией управляет только её автор")
		return nil, role, nick, false
	}
	return st, role, nick, true
}

// handleCreateStream: body {name}. Returns the share link and host token.
func (s *Server) handleCreateStream(w http.ResponseWriter, r *http.Request) {
	if !s.createLimiter.Allow("stream:" + s.clientIP(r)) {
		errToHTTP(w, errRateLimited)
		return
	}
	var body struct {
		Name string `json:"name"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, 1<<20)).Decode(&body); err != nil {
		writeErr(w, http.StatusBadRequest, "bad_request", "Ожидается JSON: {name}")
		return
	}
	st, err := s.stm.Create(body.Name)
	if err != nil {
		writeErr(w, http.StatusInternalServerError, "server_error", "Не удалось создать трансляцию")
		return
	}
	s.scheduleUnlivedStreamCleanup(st.ID())
	writeJSON(w, http.StatusCreated, map[string]any{
		"stream":    publicStream(st, 0),
		"shareURL":  s.streamShareURL(r, st),
		"hostToken": st.HostToken(),
	})
}

func (s *Server) handleGetStream(w http.ResponseWriter, r *http.Request) {
	st, role, nick, ok := s.streamAuth(w, r, false)
	if !ok {
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"stream":     publicStream(st, s.live.count(st.ID())),
		"role":       role.String(),
		"nick":       nick,
		"users":      st.UserCount(),
		"serverTime": time.Now().UnixMilli(),
	})
}

// handleStreamLogin claims a chat nick. A duplicate nick is a 409. Hardening
// (plan §2.1): cfg.LoginPerMin login attempts per (stream, client IP) per
// minute (429 rate_limited) and a users cap of cfg.MaxStreamUsers
// (507 stream_full). Login is REST-only; the WS path never logs in.
func (s *Server) handleStreamLogin(w http.ResponseWriter, r *http.Request) {
	id := r.PathValue("id")
	if !s.chatHub.loginLimiter.Allow("login:" + id + ":" + s.clientIP(r)) {
		writeErr(w, http.StatusTooManyRequests, "rate_limited", "Слишком много попыток входа, попробуйте позже")
		return
	}
	st, _, _, ok := s.streamAuth(w, r, false)
	if !ok {
		return
	}
	if max := s.cfg.MaxStreamUsers; max > 0 && st.UserCount() >= max {
		writeErr(w, http.StatusInsufficientStorage, "stream_full", "В трансляции достигнут лимит участников")
		return
	}
	var body struct {
		Nick string `json:"nick"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, 1<<20)).Decode(&body); err != nil {
		writeErr(w, http.StatusBadRequest, "bad_request", "Ожидается JSON: {nick}")
		return
	}
	token, err := st.Login(body.Nick)
	if err != nil {
		if errors.Is(err, stream.ErrNickTaken) {
			writeErr(w, http.StatusConflict, "nick_taken", "Этот ник уже занят — выберите другой")
			return
		}
		writeErr(w, http.StatusBadRequest, "bad_request", err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"token": token,
		"nick":  st.Nick(token),
		"role":  "user",
	})
}

func (s *Server) handleStreamChatHistory(w http.ResponseWriter, r *http.Request) {
	st, _, _, ok := s.streamAuth(w, r, false)
	if !ok {
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"messages":   st.Messages(),
		"serverTime": time.Now().UnixMilli(),
	})
}

// handleStreamChatSend posts a chat message over REST (Socket.IO-free fallback
// for clients that cannot keep a WebSocket). The host writes as the stream
// name; logged-in listeners write under their claimed nick. It shares the exact
// moderation state with the WS path (chat_policy.go): raw 4 KiB byte cap →
// 400 chat_too_long, token bucket → 429 rate_limited + Retry-After (s),
// spam-kick/mute → 403 chat_muted + Retry-After (s), rune cap → 400.
func (s *Server) handleStreamChatSend(w http.ResponseWriter, r *http.Request) {
	st, role, nick, ok := s.streamAuth(w, r, false)
	if !ok {
		return
	}
	if role != stream.RoleHost && role != stream.RoleUser {
		writeErr(w, http.StatusForbidden, "login_required", "Сначала войдите в чат")
		return
	}
	// Raw body byte cap (plan §2.1): bodies bigger than the whole 4 KiB chat
	// allowance are rejected before any JSON work.
	if r.ContentLength > chatMaxTextBytes {
		writeErr(w, http.StatusBadRequest, "chat_too_long", "Сообщение слишком большое (максимум 4 КБ)")
		return
	}
	var body struct {
		Text string `json:"text"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, 1<<20)).Decode(&body); err != nil {
		writeErr(w, http.StatusBadRequest, "bad_request", "Ожидается JSON: {text}")
		return
	}
	if len(body.Text) > chatMaxTextBytes {
		writeErr(w, http.StatusBadRequest, "chat_too_long", "Сообщение слишком большое (максимум 4 КБ)")
		return
	}
	if v := s.chatHub.policy.allow(chatIdentityKey(st.ID(), role, bearerToken(r), s.clientIP(r))); chatVerdictError(w, v) {
		return
	}
	msg, err := st.AddChat(nick, body.Text, role == stream.RoleHost, s.cfg.ChatMaxRunes)
	if err != nil {
		if errors.Is(err, stream.ErrChatTooLong) {
			writeErr(w, http.StatusBadRequest, "chat_too_long", chatTooLongMessage(s.cfg.ChatMaxRunes))
			return
		}
		writeErr(w, http.StatusBadRequest, "bad_request", err.Error())
		return
	}
	s.chatHub.broadcast(st.ID(), map[string]any{"type": "chat", "message": msg})
	writeJSON(w, http.StatusCreated, map[string]any{"message": msg})
}

// handleStreamChatDelete removes a chat message (broadcaster only) and tells
// every chat client to drop it.
func (s *Server) handleStreamChatDelete(w http.ResponseWriter, r *http.Request) {
	st, _, _, ok := s.streamAuth(w, r, true)
	if !ok {
		return
	}
	id := r.PathValue("messageID")
	if id == "" || !st.DeleteChat(id) {
		writeErr(w, http.StatusNotFound, "not_found", "Сообщение не найдено")
		return
	}
	s.chatHub.broadcast(st.ID(), map[string]any{"type": "chat_deleted", "id": id})
	writeJSON(w, http.StatusOK, map[string]any{"deleted": id})
}

func (s *Server) handleStreamTicket(w http.ResponseWriter, r *http.Request) {
	st, _, _, ok := s.streamAuth(w, r, false)
	if !ok {
		return
	}
	token, exp := s.stm.TicketFor(st.ID())
	writeJSON(w, http.StatusOK, map[string]any{
		"url":        fmt.Sprintf("/stream/%s/live?exp=%d&t=%s", st.ID(), exp, token),
		"expiresIn":  int64(s.cfg.TicketTTL.Seconds()),
		"live":       st.Live(),
		"audio":      s.live.recentAudio(st.ID(), 3*time.Second),
		"serverTime": time.Now().UnixMilli(),
	})
}

// handleStopStream ends the broadcast and deletes the room with all metadata.
func (s *Server) handleStopStream(w http.ResponseWriter, r *http.Request) {
	id := r.PathValue("id")
	st, _, _, ok := s.streamAuth(w, r, true)
	if !ok {
		return
	}
	s.finishStream(st.ID(), "Трансляция завершена автором")
	writeJSON(w, http.StatusOK, map[string]any{"deleted": id})
}

// finishStream tears down every trace of a live-stream room: listeners and
// chat sockets are closed, the audio hub forgets the stream and the manager
// removes the persisted record with its auth data and chat history. An
// immediate flush before the delete is pointless (delete removes the file and
// the manager drops pending debounced writes), so none is done here.
func (s *Server) finishStream(id, reason string) {
	if st, ok := s.stm.Get(id); ok {
		st.SetLive(false)
	}
	s.live.close(id)
	s.chatHub.closeStream(id, map[string]any{
		"type":    "ended",
		"message": reason,
	})
	if err := s.stm.Delete(id); err != nil {
		log.Printf("stream %s delete: %v", id, err)
	}
}

// defaultStreamGrace mirrors the config default (SL_STREAM_GRACE=45s) for
// environments where cfg.StreamGrace is unset/zero (e.g. hand-built Configs in
// tests): cleanup must never fire instantly on a reconnecting broadcaster.
const defaultStreamGrace = 45 * time.Second

// scheduleStreamCleanup removes a stream whose ingest disappeared unless the
// broadcaster reconnects within the grace period (cfg.StreamGrace, plan §2:
// a short mobile-network hiccup must not kill the broadcast).
func (s *Server) scheduleStreamCleanup(id string) {
	grace := s.cfg.StreamGrace
	if grace <= 0 {
		grace = defaultStreamGrace
	}
	time.AfterFunc(grace, func() {
		if s.live.isLive(id) {
			return
		}
		if _, ok := s.stm.Get(id); !ok {
			return
		}
		s.finishStream(id, "Трансляция прервалась")
		log.Printf("stream %s auto-removed after ingest disconnect", id)
	})
}

// ShutdownStreams deletes every live-stream room. Called on graceful shutdown:
// ingest sockets cannot survive the process, so their metadata must not either.
// The manager flush happens last: a debounced chat write must reach disk (or
// be dropped together with the record) before the process exits, so at most
// one debounce interval of history can be lost to a hard crash, never to an
// orderly shutdown.
func (s *Server) ShutdownStreams() {
	for _, id := range s.stm.IDs() {
		s.finishStream(id, "Сервер остановлен")
	}
	s.stm.Stop()
}

// scheduleUnlivedStreamCleanup drops a created stream that never started
// broadcasting (for example the user denied microphone access), so auth data
// and the chat record do not linger forever.
func (s *Server) scheduleUnlivedStreamCleanup(id string) {
	time.AfterFunc(10*time.Minute, func() {
		if s.live.isLive(id) {
			return
		}
		st, ok := s.stm.Get(id)
		if !ok || st.Live() {
			return
		}
		s.finishStream(id, "Трансляция не началась")
		log.Printf("stream %s auto-removed before first broadcast", id)
	})
}

// handleStreamIngest upgrades the broadcaster's audio socket. Binary frames
// carry ADTS AAC bytes and are relayed to listeners as they arrive.
func (s *Server) handleStreamIngest(w http.ResponseWriter, r *http.Request) {
	st, _, _, ok := s.streamAuth(w, r, true)
	if !ok {
		return
	}
	upgrader := s.hub.upgrader
	conn, err := upgrader.Upgrade(w, r, nil)
	if err != nil {
		log.Printf("stream ingest upgrade: %v", err)
		return
	}
	id := st.ID()
	// A newer ingest socket (for example after a client restart) replaces the
	// old one; the previous handler sees it no longer owns the stream and will
	// not tear it down on its way out.
	gen := s.live.claimIngest(id, conn)
	st.SetLive(true)
	listeners := s.live.setLive(id, true)
	s.chatHub.broadcastStatus(st, listeners)
	log.Printf("stream %s: ingest connected", id)

	conn.SetReadLimit(2 << 20)
	conn.SetReadDeadline(time.Now().Add(pongWait))
	conn.SetPongHandler(func(string) error {
		conn.SetReadDeadline(time.Now().Add(pongWait))
		return nil
	})
	// Keepalive: the ingest can be silent (muted broadcaster) for minutes, so
	// the server pings and waits for the client's automatic pongs.
	stopPing := make(chan struct{})
	go func() {
		ticker := time.NewTicker(pingPeriod)
		defer ticker.Stop()
		for {
			select {
			case <-stopPing:
				return
			case <-ticker.C:
				conn.SetWriteDeadline(time.Now().Add(writeWait))
				if err := conn.WriteMessage(websocket.PingMessage, nil); err != nil {
					conn.Close()
					return
				}
			}
		}
	}()
	defer func() {
		conn.Close()
		close(stopPing)
		if !s.live.isIngestOwner(id, gen) || !s.live.releaseIngest(id, gen) {
			// A newer publisher took over (or the stream was finished):
			// leaving the live state alone keeps the new broadcast running.
			log.Printf("stream %s: ingest disconnected (stream finished or superseded)", id)
			return
		}
		st.SetLive(false)
		s.chatHub.broadcastStatus(st, 0)
		s.scheduleStreamCleanup(id)
		log.Printf("stream %s: ingest disconnected", id)
	}()

	for {
		_, data, err := conn.ReadMessage()
		if err != nil {
			return
		}
		conn.SetReadDeadline(time.Now().Add(pongWait))
		if !s.live.isIngestOwner(id, gen) {
			return
		}
		if len(data) == 0 {
			continue
		}
		// Text frames are control messages (e.g. a keepalive); audio is binary.
		if len(data) > 0 && data[0] == '{' {
			var ctrl struct {
				Type string `json:"type"`
			}
			if json.Unmarshal(data, &ctrl) == nil && ctrl.Type == "reset" {
				s.live.resetTail(id)
			}
			continue
		}
		s.live.publish(id, data)
	}
}

// handleStreamLanding serves the invite page for /s/{id}.
func (s *Server) handleStreamLanding(w http.ResponseWriter, r *http.Request) {
	if !stream.ValidID(r.PathValue("id")) {
		writeErr(w, http.StatusNotFound, "not_found", "Трансляция не найдена")
		return
	}
	writeLanding(w, streamLandingHTML)
}

// handleUniversalLanding resolves /j/{id} to the right landing page, so one
// link shape works for both rooms and live streams.
func (s *Server) handleUniversalLanding(w http.ResponseWriter, r *http.Request) {
	id := r.PathValue("id")
	if _, ok := s.stm.Get(id); ok {
		http.Redirect(w, r, "/s/"+id, http.StatusFound)
		return
	}
	if validRoomID(id) {
		if _, ok := s.mgr.Wake(id); ok {
			http.Redirect(w, r, "/r/"+id, http.StatusFound)
			return
		}
	}
	writeLanding(w, landingHTML)
}

func writeLanding(w http.ResponseWriter, html string) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.WriteHeader(http.StatusOK)
	_, _ = io.WriteString(w, html)
}

const streamLandingHTML = `<!doctype html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex, nofollow">
<title>SoundLink — трансляция</title>
<style>
  body{margin:0;height:100vh;display:flex;align-items:center;justify-content:center;
       background:#000;color:rgba(255,255,255,.92);font:15px/1.5 -apple-system,'Segoe UI',Roboto,sans-serif;text-align:center}
  .card{max-width:420px;padding:36px 28px;border-radius:24px;background:rgba(255,255,255,.06);
        border:1px solid rgba(255,255,255,.12)}
  h1{font-size:20px;margin:0 0 10px}
  p{color:rgba(255,255,255,.6);margin:0 0 20px}
  a.btn{display:inline-block;padding:10px 22px;border-radius:999px;background:#7C5CFF;color:#fff;
        text-decoration:none;font-weight:600}
  code{background:rgba(255,255,255,.08);padding:2px 6px;border-radius:6px}
</style>
</head>
<body>
  <div class="card">
    <h1>Живая трансляция SoundLink</h1>
    <p>Откройте ссылку в приложении <b>SoundLink</b> для macOS — вставьте её в верхнее поле
    или нажмите кнопку ниже.</p>
    <a class="btn" href="#" id="open">Открыть в приложении</a>
    <p style="margin-top:18px;font-size:12px">Секрет приглашения хранится после
    <code>#</code> и обрабатывается только на клиенте.</p>
  </div>
<script>
  var btn = document.getElementById('open');
  btn.href = 'soundlink://join?server=' + encodeURIComponent(location.origin) +
             '&path=' + encodeURIComponent(location.pathname) +
             '&token=' + encodeURIComponent(location.hash.replace(/^#/, ''));
</script>
</body>
</html>
`
