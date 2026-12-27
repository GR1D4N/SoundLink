// Package server wires the REST API, WebSocket sync and media proxy together.
package server

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"

	"soundlink/server/internal/config"
	"soundlink/server/internal/extract"
	"soundlink/server/internal/model"
	"soundlink/server/internal/room"
	"soundlink/server/internal/stream"
)

type Server struct {
	cfg     *config.Config
	mgr     *room.Manager
	stm     *stream.Manager
	ex      *extract.Extractor
	hub     *Hub
	chatHub *chatHub
	sm      *streamProxy
	live    *liveHub

	startTime      time.Time
	createLimiter  *rateLimiter
	extractLimiter *rateLimiter
	onceLog        sync.Once
}

func New(cfg *config.Config, mgr *room.Manager, ex *extract.Extractor) *Server {
	s := &Server{
		cfg:            cfg,
		mgr:            mgr,
		stm:            stream.NewManager(stream.Options{DataDir: cfg.DataDir, Secret: cfg.Secret, TicketTTL: cfg.TicketTTL}),
		ex:             ex,
		startTime:      time.Now(),
		createLimiter:  newRateLimiter(cfg.CreatePerHr, time.Hour),
		extractLimiter: newRateLimiter(cfg.ExtractPerMn, time.Minute),
	}
	s.hub = newHub(s)
	s.chatHub = newChatHub(s)
	s.sm = newStreamProxy(s)
	s.live = newLiveHub(s)
	if err := s.stm.Load(); err != nil {
		log.Printf("load streams: %v", err)
	}
	mgr.OnState = s.hub.broadcastState
	mgr.OnQueue = s.hub.broadcastQueue
	return s
}

// Handler builds the routing table.
func (s *Server) Handler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /healthz", s.handleHealth)
	mux.HandleFunc("GET /api/v1/info", s.handleInfo)
	mux.HandleFunc("POST /api/v1/rooms", s.handleCreateRoom)
	mux.HandleFunc("GET /api/v1/rooms/{id}", s.handleGetRoom)
	mux.HandleFunc("DELETE /api/v1/rooms/{id}", s.handleDeleteRoom)
	mux.HandleFunc("POST /api/v1/rooms/{id}/{action}", s.handleRoomAction)
	mux.HandleFunc("POST /api/v1/rooms/{id}/tracks/{sub}", s.handleRoomTracks)
	mux.HandleFunc("DELETE /api/v1/rooms/{id}/tracks/{trackID}", s.handleRemoveTrack)
	mux.HandleFunc("POST /api/v1/rooms/{id}/queue/reorder", s.handleReorder)
	mux.HandleFunc("POST /api/v1/rooms/{id}/upload", s.handleUpload)
	mux.HandleFunc("GET /api/v1/rooms/{id}/ticket", s.handleTicket)
	mux.HandleFunc("GET /api/v1/rooms/{id}/ws", s.handleWS)
	mux.HandleFunc("GET /stream/{id}/{trackID}", s.sm.handleStream)
	mux.HandleFunc("GET /stream/{id}/{trackID}/uri", s.sm.handleHLSURI)
	mux.HandleFunc("GET /stream/{id}/live", s.live.handleLive)
	mux.HandleFunc("GET /r/{id}", s.handleLanding)
	mux.HandleFunc("GET /s/{id}", s.handleStreamLanding)
	mux.HandleFunc("GET /j/{id}", s.handleUniversalLanding)

	// Live streams: ephemeral broadcast rooms with audio relay and chat.
	mux.HandleFunc("GET /api/v1/link", s.handleServerLink)
	mux.HandleFunc("POST /api/v1/streams", s.handleCreateStream)
	mux.HandleFunc("GET /api/v1/streams/{id}", s.handleGetStream)
	mux.HandleFunc("DELETE /api/v1/streams/{id}", s.handleStopStream)
	mux.HandleFunc("POST /api/v1/streams/{id}/stop", s.handleStopStream)
	mux.HandleFunc("POST /api/v1/streams/{id}/login", s.handleStreamLogin)
	mux.HandleFunc("GET /api/v1/streams/{id}/chat", s.handleStreamChatHistory)
	mux.HandleFunc("POST /api/v1/streams/{id}/chat", s.handleStreamChatSend)
	mux.HandleFunc("DELETE /api/v1/streams/{id}/chat/{messageID}", s.handleStreamChatDelete)
	mux.HandleFunc("GET /api/v1/streams/{id}/ticket", s.handleStreamTicket)
	mux.HandleFunc("GET /api/v1/streams/{id}/ws", s.handleStreamWS)
	mux.HandleFunc("GET /api/v1/streams/{id}/ingest", s.handleStreamIngest)
	return s.withMiddleware(mux)
}

// ------------------------------------------------------------ middleware ---

func (s *Server) withMiddleware(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		// Security + CORS headers on every response.
		h := w.Header()
		h.Set("X-Content-Type-Options", "nosniff")
		h.Set("Referrer-Policy", "no-referrer")
		if strings.HasPrefix(r.URL.Path, "/api/v1/") || r.URL.Path == "/healthz" {
			h.Set("Access-Control-Allow-Origin", s.cfg.CORSOrigin)
			h.Set("Access-Control-Allow-Headers", "Authorization, Content-Type")
			h.Set("Access-Control-Allow-Methods", "GET, POST, DELETE, OPTIONS")
			h.Set("Access-Control-Max-Age", "600")
			if r.Method == http.MethodOptions {
				w.WriteHeader(http.StatusNoContent)
				return
			}
		}
		if !s.cfg.Secure() {
			s.onceLog.Do(func() {
				log.Printf("WARNING: TLS is off — set SL_TLS_MODE=acme|file for production (API tokens and audio would travel in clear text)")
			})
		}
		next.ServeHTTP(w, r)
	})
}

// --------------------------------------------------------------- helpers ---

type apiError struct {
	Code    string `json:"error"`
	Message string `json:"message"`
}

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	enc := json.NewEncoder(w)
	enc.SetEscapeHTML(false)
	_ = enc.Encode(v)
}

func writeErr(w http.ResponseWriter, status int, code, msg string) {
	writeJSON(w, status, apiError{Code: code, Message: msg})
}

// errToHTTP maps domain errors to client responses.
func errToHTTP(w http.ResponseWriter, err error) {
	switch {
	case errors.Is(err, room.ErrNotFound):
		writeErr(w, http.StatusNotFound, "not_found", "Комната не найдена")
	case errors.Is(err, room.ErrForbidden):
		writeErr(w, http.StatusForbidden, "forbidden", "Недостаточно прав (комната только для хоста)")
	case errors.Is(err, room.ErrBadRequest), errors.Is(err, room.ErrTrackUnknown):
		writeErr(w, http.StatusBadRequest, "bad_request", err.Error())
	case errors.Is(err, room.ErrQueueEmpty):
		writeErr(w, http.StatusBadRequest, "bad_request", "Очередь пуста")
	case errors.Is(err, extract.ErrInvalidURL):
		writeErr(w, http.StatusBadRequest, "bad_request", "Не удалось распознать ссылку")
	case errors.Is(err, extract.ErrNothingFound):
		writeErr(w, http.StatusUnprocessableEntity, "extract_failed", "В ссылке не найдено аудио")
	case errors.Is(err, extract.ErrUnsupported):
		writeErr(w, http.StatusUnprocessableEntity, "extract_failed", err.Error())
	case errors.Is(err, extract.ErrToolMissing):
		writeErr(w, http.StatusServiceUnavailable, "extract_failed", "На сервере не установлен yt-dlp")
	case errors.Is(err, extract.ErrTooLarge):
		writeErr(w, http.StatusRequestEntityTooLarge, "bad_request", "Ответ слишком большой")
	case errors.Is(err, extract.ErrLocalFilesDisabled):
		writeErr(w, http.StatusForbidden, "forbidden", "Локальные файлы не разрешены на этом сервере")
	case errors.Is(err, extract.ErrLocalFilesHostOnly):
		writeErr(w, http.StatusForbidden, "forbidden", "Локальные файлы может добавлять только хост комнаты")
	case errors.Is(err, extract.ErrLocalFileNotFound):
		msg := "Локальный файл не найден на сервере"
		if detail := errorDetail(err, extract.ErrLocalFileNotFound); detail != "" {
			msg += ": " + detail
		}
		writeErr(w, http.StatusBadRequest, "bad_request", msg)
	case errors.Is(err, errRateLimited):
		writeErr(w, http.StatusTooManyRequests, "rate_limited", "Слишком много запросов, попробуйте позже")
	default:
		log.Printf("server error: %v", err)
		writeErr(w, http.StatusBadGateway, "extract_failed", "Не удалось обработать источник")
	}
}

var errRateLimited = errors.New("rate limited")

// auth resolves the room and the caller's role. Unknown rooms and invalid
// tokens answer identically (404) so rooms cannot be enumerated by probing.
func (s *Server) auth(w http.ResponseWriter, r *http.Request, needControl bool) (*room.Room, room.Role, bool) {
	id := r.PathValue("id")
	rm, ok := s.mgr.Wake(id)
	if !ok {
		writeErr(w, http.StatusNotFound, "not_found", "Комната не найдена")
		return nil, room.RoleNone, false
	}
	token := bearerToken(r)
	role := rm.Authorize(token)
	if role == room.RoleNone {
		writeErr(w, http.StatusNotFound, "not_found", "Комната не найдена")
		return nil, room.RoleNone, false
	}
	if needControl && !rm.CanControl(role) {
		writeErr(w, http.StatusForbidden, "forbidden", "Комната управляется только хостом")
		return nil, role, false
	}
	return rm, role, true
}

func bearerToken(r *http.Request) string {
	if h := r.Header.Get("Authorization"); strings.HasPrefix(h, "Bearer ") {
		return strings.TrimSpace(h[7:])
	}
	return r.URL.Query().Get("token")
}

func clientIP(r *http.Request) string {
	if xf := r.Header.Get("X-Forwarded-For"); xf != "" {
		if i := strings.IndexByte(xf, ','); i > 0 {
			return xf[:i]
		}
		return xf
	}
	host, _, err := net.SplitHostPort(r.RemoteAddr)
	if err != nil {
		return r.RemoteAddr
	}
	return host
}

// publicRoom strips secrets from a snapshot for API responses.
func publicRoom(snap model.Room) map[string]any {
	return map[string]any{
		"id":            snap.ID,
		"name":          snap.Name,
		"createdAt":     snap.CreatedAt,
		"collaborative": snap.Collaborative,
		"tracks":        snap.Tracks,
		"queue":         snap.Queue,
		"playback":      snap.Playback,
	}
}

// statePayload is the body sent on every state mutation and in `state` WS messages.
func (s *Server) statePayload(rm *room.Room) map[string]any {
	snap := rm.Snapshot()
	return map[string]any{
		"playback":   snap.Playback,
		"queue":      snap.Queue,
		"queueRev":   rm.QueueRev(),
		"listeners":  rm.ListenerCount(),
		"serverTime": time.Now().UnixMilli(),
	}
}

// ------------------------------------------------------------ rate limit ---

type bucket struct {
	count  int
	window time.Time
}

type rateLimiter struct {
	mu     sync.Mutex
	limit  int
	period time.Duration
	prefix string
	seen   map[string]*bucket
	lastGC time.Time
}

func newRateLimiter(limit int, period time.Duration) *rateLimiter {
	return &rateLimiter{limit: limit, period: period, seen: map[string]*bucket{}}
}

func (l *rateLimiter) Allow(key string) bool {
	if l.limit <= 0 {
		return true
	}
	now := time.Now()
	l.mu.Lock()
	defer l.mu.Unlock()
	if now.Sub(l.lastGC) > 10*l.period {
		l.lastGC = now
		for k, b := range l.seen {
			if now.Sub(b.window) > l.period {
				delete(l.seen, k)
			}
		}
	}
	b, ok := l.seen[key]
	if !ok || now.Sub(b.window) > l.period {
		l.seen[key] = &bucket{count: 1, window: now}
		return true
	}
	if b.count >= l.limit {
		return false
	}
	b.count++
	return true
}

// -------------------------------------------------------------- handlers ---

func (s *Server) handleHealth(w http.ResponseWriter, r *http.Request) {
	writeJSON(w, http.StatusOK, map[string]any{"ok": true, "uptime": time.Since(s.startTime).Round(time.Second).String()})
}

func (s *Server) handleInfo(w http.ResponseWriter, r *http.Request) {
	features := s.features()
	scheme := "http"
	if s.cfg.Secure() {
		scheme = "https"
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"product":    "soundlink-server",
		"name":       "SoundLink Server",
		"version":    Version,
		"tls":        string(s.cfg.TLSMode),
		"scheme":     scheme,
		"instanceID": s.cfg.InstanceID,
		"baseUrl":    s.baseURL(r),
		"features":   features,
		"time":       time.Now().UnixMilli(),
	})
}

// baseURL resolves the canonical public URL for share links.
func (s *Server) baseURL(r *http.Request) string {
	if s.cfg.BaseURL != "" {
		return s.cfg.BaseURL
	}
	scheme := "http"
	if s.cfg.Secure() {
		scheme = "https"
	}
	host := r.Host
	if h := r.Header.Get("X-Forwarded-Host"); h != "" {
		host = h
	}
	return scheme + "://" + host
}

func (s *Server) shareURL(r *http.Request, rm *room.Room) string {
	return fmt.Sprintf("%s/r/%s#%s", s.baseURL(r), rm.ID(), rm.GuestToken())
}

// handleCreateRoom: body {name, collaborative, tracks?, queue?, start?}
// `start` optionally begins playback immediately.
func (s *Server) handleCreateRoom(w http.ResponseWriter, r *http.Request) {
	if !s.createLimiter.Allow("create:" + clientIP(r)) {
		errToHTTP(w, errRateLimited)
		return
	}
	var body struct {
		Name          string        `json:"name"`
		Collaborative *bool         `json:"collaborative"`
		Tracks        []model.Track `json:"tracks"`
		Queue         []string      `json:"queue"`
		AutoPlay      bool          `json:"autoPlay"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, 16<<20)).Decode(&body); err != nil {
		writeErr(w, http.StatusBadRequest, "bad_request", "Ожидается JSON: {name, collaborative, tracks}")
		return
	}
	collab := true
	if body.Collaborative != nil {
		collab = *body.Collaborative
	}
	tracks := body.Tracks
	if len(tracks) > 0 {
		var err error
		if tracks, err = prepareTracks(tracks, s.cfg.AllowLocalFiles, s.cfg.AllowLocalFiles); err != nil {
			errToHTTP(w, err)
			return
		}
	}
	rm, err := s.mgr.Create(body.Name, collab)
	if err != nil {
		writeErr(w, http.StatusInternalServerError, "server_error", "Не удалось создать комнату")
		return
	}
	if len(tracks) > 0 {
		rm.AddTracks(tracks, true)
		if len(body.Queue) > 0 {
			_ = rm.ReorderQueue(body.Queue)
		}
		if body.AutoPlay {
			_ = rm.Play("", 0)
		}
	}
	writeJSON(w, http.StatusCreated, map[string]any{
		"room":      publicRoom(rm.Snapshot()),
		"shareURL":  s.shareURL(r, rm),
		"hostToken": rm.HostToken(),
	})
}

func (s *Server) handleGetRoom(w http.ResponseWriter, r *http.Request) {
	rm, role, ok := s.auth(w, r, false)
	if !ok {
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"room":       publicRoom(rm.Snapshot()),
		"role":       role.String(),
		"serverTime": time.Now().UnixMilli(),
	})
}

func (s *Server) handleDeleteRoom(w http.ResponseWriter, r *http.Request) {
	id := r.PathValue("id")
	rm, role, ok := s.auth(w, r, false)
	if !ok {
		return
	}
	if role != room.RoleHost {
		writeErr(w, http.StatusForbidden, "forbidden", "Удалять комнату может только хост")
		return
	}
	s.hub.closeRoom(id)
	if err := s.mgr.Delete(rm.ID()); err != nil {
		writeErr(w, http.StatusInternalServerError, "server_error", "Не удалось удалить комнату")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"deleted": id})
}

// handleRoomAction: play/pause/resume/seek/next/prev/shuffle/repeat/collaborative.
func (s *Server) handleRoomAction(w http.ResponseWriter, r *http.Request) {
	rm, _, ok := s.auth(w, r, true)
	if !ok {
		return
	}
	action := r.PathValue("action")
	var args struct {
		TrackID  string   `json:"trackID"`
		Position *float64 `json:"position"`
		Enabled  *bool    `json:"enabled"`
	}
	if r.ContentLength > 0 {
		if err := json.NewDecoder(io.LimitReader(r.Body, 1<<20)).Decode(&args); err != nil {
			errToHTTP(w, fmt.Errorf("%w: %v", room.ErrBadRequest, err))
			return
		}
	}
	switch action {
	case "play":
		pos := -1.0
		if args.Position != nil {
			pos = *args.Position
		}
		if err := rm.Play(args.TrackID, pos); err != nil {
			errToHTTP(w, err)
			return
		}
	case "pause":
		rm.Pause()
	case "resume":
		if err := rm.Resume(); err != nil {
			errToHTTP(w, err)
			return
		}
	case "seek":
		if args.Position == nil {
			errToHTTP(w, fmt.Errorf("%w: position required", room.ErrBadRequest))
			return
		}
		if err := rm.Seek(*args.Position); err != nil {
			errToHTTP(w, err)
			return
		}
	case "next":
		if err := rm.Next(); err != nil {
			errToHTTP(w, err)
			return
		}
	case "prev":
		if err := rm.Previous(); err != nil {
			errToHTTP(w, err)
			return
		}
	case "shuffle":
		if err := rm.Shuffle(args.TrackID); err != nil {
			errToHTTP(w, err)
			return
		}
	case "repeat":
		if args.Enabled == nil {
			errToHTTP(w, fmt.Errorf("%w: enabled required", room.ErrBadRequest))
			return
		}
		rm.SetRepeat(*args.Enabled)
	case "collaborative":
		if args.Enabled == nil {
			errToHTTP(w, fmt.Errorf("%w: enabled required", room.ErrBadRequest))
			return
		}
		rm.SetCollaborative(*args.Enabled)
	default:
		writeErr(w, http.StatusNotFound, "not_found", "Неизвестное действие")
		return
	}
	writeJSON(w, http.StatusOK, s.statePayload(rm))
}

// handleRoomTracks: addURL (server extracts) / add (client-resolved tracks).
func (s *Server) handleRoomTracks(w http.ResponseWriter, r *http.Request) {
	rm, role, ok := s.auth(w, r, true)
	if !ok {
		return
	}
	sub := r.PathValue("sub")
	switch sub {
	case "addURL":
		if !s.extractLimiter.Allow("extract:" + clientIP(r)) {
			errToHTTP(w, errRateLimited)
			return
		}
		var body struct {
			URL string `json:"url"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 1<<20)).Decode(&body); err != nil {
			writeErr(w, http.StatusBadRequest, "bad_request", "Ожидается {url}")
			return
		}
		// Parsing remote sources can take tens of seconds (yt-dlp, big
		// playlists). Accept immediately and deliver the result through the
		// realtime channel so clients never sit on a long HTTP request.
		allowLocal := s.localFilesAllowed(role)
		if extract.IsLocalSource(body.URL) {
			if !allowLocal {
				if s.cfg.AllowLocalFiles {
					errToHTTP(w, extract.ErrLocalFilesHostOnly)
				} else {
					errToHTTP(w, extract.ErrLocalFilesDisabled)
				}
				return
			}
			if err := validateLocalSource(body.URL); err != nil {
				errToHTTP(w, err)
				return
			}
		} else if _, err := extract.NormalizeURL(body.URL); err != nil {
			errToHTTP(w, err)
			return
		}
		s.extractInBackground(rm, body.URL, allowLocal)
		writeJSON(w, http.StatusAccepted, map[string]any{
			"status": "accepted",
			"state":  s.statePayload(rm),
			"queue":  s.queuePayload(rm),
		})
	case "add":
		var body struct {
			Tracks []model.Track `json:"tracks"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 16<<20)).Decode(&body); err != nil {
			writeErr(w, http.StatusBadRequest, "bad_request", "Ожидается {tracks:[Track]}")
			return
		}
		if len(body.Tracks) == 0 {
			errToHTTP(w, fmt.Errorf("%w: пустой список треков", room.ErrBadRequest))
			return
		}
		tracks, err := prepareTracks(body.Tracks, s.localFilesAllowed(role), s.cfg.AllowLocalFiles)
		if err != nil {
			errToHTTP(w, err)
			return
		}
		// Client-minted ids may collide across rooms; re-mint to be safe.
		for i := range tracks {
			tracks[i].ID = room.NewTrackID()
			tracks[i].StreamURL = nil
		}
		added := rm.AddTracks(tracks, true)
		writeJSON(w, http.StatusOK, map[string]any{
			"added": added,
			"state": s.statePayload(rm),
			"queue": s.queuePayload(rm),
		})
	case "meta":
		var body struct {
			TrackID string `json:"trackID"`
			Title   string `json:"title"`
			Artist  string `json:"artist"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 1<<20)).Decode(&body); err != nil {
			writeErr(w, http.StatusBadRequest, "bad_request", "Ожидается {trackID,title,artist}")
			return
		}
		if !rm.ApplyMeta(body.TrackID, body.Title, body.Artist) {
			errToHTTP(w, room.ErrTrackUnknown)
			return
		}
		writeJSON(w, http.StatusOK, s.queuePayload(rm))
	default:
		writeErr(w, http.StatusNotFound, "not_found", "Неизвестное действие")
	}
}

func (s *Server) handleRemoveTrack(w http.ResponseWriter, r *http.Request) {
	rm, _, ok := s.auth(w, r, true)
	if !ok {
		return
	}
	if err := rm.RemoveTrack(strings.ToLower(r.PathValue("trackID"))); err != nil {
		errToHTTP(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"state": s.statePayload(rm),
		"queue": s.queuePayload(rm),
	})
}

func (s *Server) handleReorder(w http.ResponseWriter, r *http.Request) {
	rm, _, ok := s.auth(w, r, true)
	if !ok {
		return
	}
	var body struct {
		Queue []string `json:"queue"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, 1<<20)).Decode(&body); err != nil {
		writeErr(w, http.StatusBadRequest, "bad_request", "Ожидается {queue:[trackID]}")
		return
	}
	if err := rm.ReorderQueue(body.Queue); err != nil {
		errToHTTP(w, err)
		return
	}
	writeJSON(w, http.StatusOK, s.queuePayload(rm))
}

func (s *Server) queuePayload(rm *room.Room) map[string]any {
	snap := rm.Snapshot()
	return map[string]any{
		"tracks":   snap.Tracks,
		"queue":    snap.Queue,
		"queueRev": rm.QueueRev(),
		"playback": snap.Playback,
	}
}

// handleUpload stores raw audio bytes for a track (host only).
func (s *Server) handleUpload(w http.ResponseWriter, r *http.Request) {
	rm, role, ok := s.auth(w, r, false)
	if !ok {
		return
	}
	if role != room.RoleHost {
		writeErr(w, http.StatusForbidden, "forbidden", "Загружать файлы может только хост")
		return
	}
	maxBytes := s.cfg.MaxUploadMB << 20
	r.Body = http.MaxBytesReader(w, r.Body, maxBytes)
	contentType := r.Header.Get("Content-Type")
	ext := audioExtension(contentType, r.Header.Get("X-Soundlink-Filename"))
	data, err := io.ReadAll(io.LimitReader(r.Body, maxBytes))
	if err != nil {
		writeErr(w, http.StatusRequestEntityTooLarge, "bad_request", fmt.Sprintf("Файл больше лимита (%d МБ)", s.cfg.MaxUploadMB))
		return
	}
	if len(data) == 0 {
		errToHTTP(w, fmt.Errorf("%w: пустой файл", room.ErrBadRequest))
		return
	}
	trackID := room.NewTrackID()
	dir, err := s.mgr.EnsureMediaDir(rm.ID())
	if err != nil {
		writeErr(w, http.StatusInternalServerError, "server_error", "Не удалось создать хранилище комнаты")
		return
	}
	fileName := trackID + "." + ext
	if err := writeFileAtomic(dir+"/"+fileName, data, 0o640); err != nil {
		writeErr(w, http.StatusInternalServerError, "server_error", "Не удалось сохранить файл")
		return
	}
	rm.SetUpload(trackID, fileName)
	source := "Upload"
	title := r.URL.Query().Get("title")
	if title == "" {
		title = fileName
	}
	artist := r.URL.Query().Get("artist")
	var duration *float64
	if v, err := strconv.ParseFloat(r.URL.Query().Get("duration"), 64); err == nil && v > 0 {
		duration = &v
	}
	now := time.Now().UTC().Truncate(time.Millisecond)
	tr := model.Track{
		ID:       trackID,
		Title:    title,
		Artist:   artist,
		Duration: duration,
		// Local source path kept for provenance; streaming goes via the room proxy.
		SourceURL: rm.ID() + "/" + fileName,
		Source:    &source,
		IsDirect:  true,
		AddedAt:   &now,
	}
	rm.AddTracks([]model.Track{tr}, true)
	writeJSON(w, http.StatusCreated, map[string]any{"track": tr, "state": s.statePayload(rm)})
}

func (s *Server) handleTicket(w http.ResponseWriter, r *http.Request) {
	rm, _, ok := s.auth(w, r, false)
	if !ok {
		return
	}
	trackID := strings.ToLower(r.URL.Query().Get("trackID"))
	if trackID == "" {
		writeErr(w, http.StatusBadRequest, "bad_request", "Нужен trackID")
		return
	}
	if _, found := rm.TrackByID(trackID); !found {
		writeErr(w, http.StatusNotFound, "not_found", "Трек не найден")
		return
	}
	token, exp := s.mgr.TicketFor(rm.ID(), trackID)
	writeJSON(w, http.StatusOK, map[string]any{
		"url":        fmt.Sprintf("/stream/%s/%s?exp=%d&t=%s", rm.ID(), trackID, exp, token),
		"expiresIn":  int64(s.cfg.TicketTTL.Seconds()),
		"serverTime": time.Now().UnixMilli(),
	})
}

// handleLanding renders a minimal invite page (no data leaks: room details
// require the fragment secret which browsers never send to the server).
func (s *Server) handleLanding(w http.ResponseWriter, r *http.Request) {
	id := r.PathValue("id")
	if !validRoomID(id) {
		writeErr(w, http.StatusNotFound, "not_found", "Комната не найдена")
		return
	}
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.WriteHeader(http.StatusOK)
	fmt.Fprint(w, landingHTML)
}

// --------------------------------------------------------- small utils -----

func validRoomID(id string) bool {
	if len(id) != 12 {
		return false
	}
	for _, c := range id {
		if !strings.ContainsRune("0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz", c) {
			return false
		}
	}
	return true
}

func audioExtension(contentType, filename string) string {
	ct := strings.ToLower(contentType)
	switch {
	case strings.Contains(ct, "mpeg"), strings.Contains(ct, "mp3"):
		return "mp3"
	case strings.Contains(ct, "mp4"), strings.Contains(ct, "m4a"), strings.Contains(ct, "aac"):
		return "m4a"
	case strings.Contains(ct, "flac"):
		return "flac"
	case strings.Contains(ct, "opus"):
		return "opus"
	case strings.Contains(ct, "ogg"):
		return "ogg"
	case (strings.Contains(ct, "wav") || strings.Contains(ct, "wave")):
		return "wav"
	}
	if filename != "" {
		if dot := strings.LastIndexByte(filename, '.'); dot >= 0 {
			ext := strings.ToLower(filename[dot+1:])
			switch ext {
			case "mp3", "m4a", "aac", "flac", "wav", "aiff", "aif", "mp4", "caf", "opus", "ogg", "oga", "m4b":
				return ext
			}
		}
	}
	return "mp3"
}

func writeFileAtomic(path string, data []byte, perm os.FileMode) error {
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, data, perm); err != nil {
		return err
	}
	return os.Rename(tmp, path)
}
