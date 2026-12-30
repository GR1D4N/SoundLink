// Package server wires the REST API, WebSocket sync and media proxy together.
package server

import (
	"bufio"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"soundlink/server/internal/config"
	"soundlink/server/internal/extract"
	"soundlink/server/internal/ids"
	"soundlink/server/internal/model"
	"soundlink/server/internal/netguard"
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

	// httpc is the guarded client for every outbound fetch made on behalf of
	// a user (stream proxy, HLS sub-resources, redirects).
	httpc *http.Client
	// GuardProxy, when non-nil, is the in-process loopback forward proxy that
	// yt-dlp is pointed at via --proxy, so the external tool cannot resolve
	// DNS past the SSRF guard. Started in New, released by Close.
	GuardProxy *netguard.GuardProxy
	// trusted holds the pre-parsed SL_TRUSTED_PROXIES networks.
	trusted []*net.IPNet

	startTime      time.Time
	createLimiter  *rateLimiter
	extractLimiter *rateLimiter
	uploadLimiter  *rateLimiter
	onceLog        sync.Once
}

func New(cfg *config.Config, mgr *room.Manager, ex *extract.Extractor) *Server {
	s := &Server{
		cfg: cfg,
		mgr: mgr,
		stm: stream.NewManager(stream.Options{
			DataDir: cfg.DataDir, Secret: cfg.Secret, TicketTTL: cfg.TicketTTL,
			// P1: coalesced chat persistence (see internal/stream/manager.go).
			ChatSaveDebounce: cfg.ChatSaveDebounce,
		}),
		ex:             ex,
		httpc:          netguard.New(cfg.AllowPrivateSources),
		trusted:        parseTrustedProxies(cfg.TrustedProxies),
		startTime:      time.Now(),
		createLimiter:  newRateLimiter(cfg.CreatePerHr, time.Hour),
		extractLimiter: newRateLimiter(cfg.ExtractPerMn, time.Minute),
		uploadLimiter:  newRateLimiter(cfg.UploadPerHr, time.Hour),
	}
	s.hub = newHub(s)
	s.chatHub = newChatHub(s)
	s.sm = newStreamProxy(s)
	s.live = newLiveHub(s)
	if err := s.stm.Load(); err != nil {
		log.Printf("load streams: %v", err)
	}
	// Close the yt-dlp DNS-rebinding gap: run the external tool through the
	// in-process guard proxy (--proxy on loopback) so every connection it
	// makes passes this package's SSRF checks. Deliberate choice: when
	// AllowPrivateSources is on (dev/LAN installs) an *unguarded* proxy would
	// add no protection, so the proxy is not started at all and yt-dlp keeps
	// direct access — that mode already permits private destinations.
	if cfg.YtdlpProxy && ex.HasTool() && !cfg.AllowPrivateSources {
		gp, err := netguard.StartGuardProxy(false)
		if err != nil {
			log.Printf("yt-dlp guard proxy: %v — running yt-dlp unguarded", err)
		} else {
			ex.SetProxy(gp.URL())
			s.GuardProxy = gp
			log.Printf("yt-dlp guard proxy listening on %s", gp.URL())
		}
	}
	mgr.OnState = s.hub.broadcastState
	mgr.OnQueue = s.hub.broadcastQueue
	return s
}

// Close releases the background resources started by New — currently the
// yt-dlp guard proxy. The main binary must call it during shutdown, after the
// HTTP listeners have stopped serving.
func (s *Server) Close() {
	if s.GuardProxy != nil {
		s.GuardProxy.Close()
	}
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

// loggingWriter records the response status while preserving the optional
// interfaces (Flusher, Hijacker) used by WebSocket upgrades and streaming, so
// wrapping a request never changes its behavior.
type loggingWriter struct {
	http.ResponseWriter
	status int
}

func (l *loggingWriter) WriteHeader(code int) {
	if l.status == 0 {
		l.status = code
	}
	l.ResponseWriter.WriteHeader(code)
}

func (l *loggingWriter) Write(b []byte) (int, error) {
	if l.status == 0 {
		l.status = http.StatusOK
	}
	return l.ResponseWriter.Write(b)
}

func (l *loggingWriter) Flush() {
	if f, ok := l.ResponseWriter.(http.Flusher); ok {
		f.Flush()
	}
}

func (l *loggingWriter) Hijack() (net.Conn, *bufio.ReadWriter, error) {
	h, ok := l.ResponseWriter.(http.Hijacker)
	if !ok {
		return nil, nil, errors.New("response writer does not support hijacking")
	}
	return h.Hijack()
}

func (l *loggingWriter) Unwrap() http.ResponseWriter { return l.ResponseWriter }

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
		// Access logging never includes tokens or the query string: those may
		// carry bearer secrets (stream tickets, ?token=).
		lw := &loggingWriter{ResponseWriter: w}
		start := time.Now()
		next.ServeHTTP(lw, r)
		if lw.status == 0 {
			lw.status = http.StatusOK
		}
		elapsed := time.Since(start).Round(time.Millisecond)
		switch {
		case s.cfg.LogRequests || lw.status >= http.StatusInternalServerError:
			log.Printf("%s %s %d %s", r.Method, r.URL.Path, lw.status, elapsed)
		}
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
	case errors.Is(err, netguard.ErrBlockedSource):
		writeErr(w, http.StatusBadRequest, "bad_request", "Источник недоступен: "+err.Error())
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
	case errors.Is(err, extract.ErrToolFailed):
		// Network/tooling failures while talking to a source are the only
		// gateway-grade errors; anything else is a server bug.
		log.Printf("extract failed: %v", err)
		writeErr(w, http.StatusBadGateway, "extract_failed", "Не удалось обработать источник")
	default:
		log.Printf("server error: %v", err)
		writeErr(w, http.StatusInternalServerError, "server_error", "Внутренняя ошибка сервера")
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

// parseTrustedProxies turns SL_TRUSTED_PROXIES entries (CIDR or bare IP) into
// networks. An empty/invalid list simply trusts nobody, so X-Forwarded-* is
// ignored by default.
func parseTrustedProxies(entries []string) []*net.IPNet {
	var out []*net.IPNet
	for _, raw := range entries {
		raw = strings.TrimSpace(raw)
		if raw == "" {
			continue
		}
		if !strings.Contains(raw, "/") {
			ip := net.ParseIP(raw)
			if ip == nil {
				log.Printf("config: ignoring invalid SL_TRUSTED_PROXIES entry %q", raw)
				continue
			}
			bits := 8 * net.IPv6len
			if v4 := ip.To4(); v4 != nil {
				ip, bits = v4, 8*net.IPv4len
			}
			out = append(out, &net.IPNet{IP: ip, Mask: net.CIDRMask(bits, bits)})
			continue
		}
		_, network, err := net.ParseCIDR(raw)
		if err != nil {
			log.Printf("config: ignoring invalid SL_TRUSTED_PROXIES entry %q", raw)
			continue
		}
		out = append(out, network)
	}
	return out
}

// remoteIP is the peer address of the TCP connection (never a header).
func remoteIP(r *http.Request) string {
	host, _, err := net.SplitHostPort(r.RemoteAddr)
	if err != nil {
		return r.RemoteAddr
	}
	return host
}

// trustsProxy reports whether the direct peer is one of the configured
// reverse proxies.
func (s *Server) trustsProxy(ip string) bool {
	if len(s.trusted) == 0 {
		return false
	}
	parsed := net.ParseIP(strings.TrimSpace(ip))
	if parsed == nil {
		return false
	}
	for _, network := range s.trusted {
		if network.Contains(parsed) {
			return true
		}
	}
	return false
}

// clientIP resolves the rate-limiting identity. X-Forwarded-For is only
// honored when the request arrived from a trusted proxy; otherwise a client
// could forge any IP and dodge the limits.
func (s *Server) clientIP(r *http.Request) string {
	peer := remoteIP(r)
	if s.trustsProxy(peer) {
		if xf := strings.TrimSpace(r.Header.Get("X-Forwarded-For")); xf != "" {
			first := xf
			if i := strings.IndexByte(xf, ','); i > 0 {
				first = strings.TrimSpace(xf[:i])
			}
			if net.ParseIP(first) != nil {
				return first
			}
		}
	}
	return peer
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
		"revision":   rm.Revision(),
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
	// cap hard-bounds the map size so a spoofed-IP flood cannot grow the
	// limiter without limit (memory is the failure mode, not fairness).
	cap int
}

// rateLimiterCap is the production memory ceiling per limiter instance.
const rateLimiterCap = 100_000

func newRateLimiter(limit int, period time.Duration) *rateLimiter {
	return newRateLimiterWithCap(limit, period, rateLimiterCap)
}

// newRateLimiterWithCap builds a limiter with an explicit key cap (tests use
// tiny caps; production goes through newRateLimiter).
func newRateLimiterWithCap(limit int, period time.Duration, capacity int) *rateLimiter {
	if capacity <= 0 {
		capacity = rateLimiterCap
	}
	return &rateLimiter{limit: limit, period: period, seen: map[string]*bucket{}, cap: capacity}
}

func (l *rateLimiter) Allow(key string) bool {
	if l.limit <= 0 {
		return true
	}
	now := time.Now()
	l.mu.Lock()
	defer l.mu.Unlock()
	// Opportunistic GC once per period: stale keys (window older than the
	// period) can never be reused, so they must not squat until overflow.
	if now.Sub(l.lastGC) > l.period {
		l.lastGC = now
		for k, b := range l.seen {
			if now.Sub(b.window) > l.period {
				delete(l.seen, k)
			}
		}
	}
	b, ok := l.seen[key]
	if !ok || now.Sub(b.window) > l.period {
		if !ok && len(l.seen) >= l.cap {
			l.makeRoom(now)
		}
		l.seen[key] = &bucket{count: 1, window: now}
		return true
	}
	if b.count >= l.limit {
		return false
	}
	b.count++
	return true
}

// makeRoom frees space for one new key at capacity: first drop expired
// windows, then — only if the map is still full — evict the oldest quarter by
// bucket.window (least recently started windows, i.e. the keys most likely
// idle). Overflow is rare, so sorting the whole map here is acceptable.
func (l *rateLimiter) makeRoom(now time.Time) {
	for k, b := range l.seen {
		if now.Sub(b.window) > l.period {
			delete(l.seen, k)
		}
	}
	if len(l.seen) < l.cap {
		return
	}
	type entry struct {
		key string
		at  time.Time
	}
	ents := make([]entry, 0, len(l.seen))
	for k, b := range l.seen {
		ents = append(ents, entry{k, b.window})
	}
	sort.Slice(ents, func(i, j int) bool { return ents[i].at.Before(ents[j].at) })
	for _, e := range ents[:len(ents)/4] {
		delete(l.seen, e.key)
	}
}

// -------------------------------------------------------------- handlers ---

func (s *Server) handleHealth(w http.ResponseWriter, r *http.Request) {
	checks := map[string]any{}
	healthy := true
	if err := checkDataDirWritable(s.cfg.DataDir); err != nil {
		healthy = false
		checks["dataDir"] = false
		log.Printf("health: data dir %q is not writable: %v", s.cfg.DataDir, err)
	} else {
		checks["dataDir"] = true
	}
	checks["ytDlp"] = s.ex != nil && s.ex.HasTool()
	if s.ex != nil && s.ex.HasTool() {
		if v := s.ex.Version(); v != "" {
			checks["ytDlpVersion"] = v
		}
	}
	body := map[string]any{
		"ok":     healthy,
		"uptime": time.Since(s.startTime).Round(time.Second).String(),
		"checks": checks,
	}
	if !healthy {
		writeJSON(w, http.StatusServiceUnavailable, body)
		return
	}
	writeJSON(w, http.StatusOK, body)
}

// checkDataDirWritable proves the data directory can hold new files (a
// read-only volume or a full disk must fail readiness, not the first upload).
func checkDataDirWritable(dir string) error {
	f, err := os.CreateTemp(dir, ".health-*")
	if err != nil {
		return err
	}
	name := f.Name()
	if err := f.Close(); err != nil {
		os.Remove(name)
		return err
	}
	return os.Remove(name)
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
		"limits": map[string]any{
			"maxUploadMB": s.cfg.MaxUploadMB,
			"maxTracks":   s.cfg.MaxTracks,
		},
		"time": time.Now().UnixMilli(),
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
	// Forwarded headers are attacker-controlled unless they come from a
	// configured proxy.
	if s.trustsProxy(remoteIP(r)) {
		if h := strings.TrimSpace(r.Header.Get("X-Forwarded-Host")); h != "" {
			host = h
		}
		if p := strings.ToLower(strings.TrimSpace(r.Header.Get("X-Forwarded-Proto"))); p == "http" || p == "https" {
			scheme = p
		}
	}
	return scheme + "://" + host
}

func (s *Server) shareURL(r *http.Request, rm *room.Room) string {
	return fmt.Sprintf("%s/r/%s#%s", s.baseURL(r), rm.ID(), rm.GuestToken())
}

// handleCreateRoom: body {name, collaborative, tracks?, queue?, start?}
// `start` optionally begins playback immediately.
func (s *Server) handleCreateRoom(w http.ResponseWriter, r *http.Request) {
	if !s.createLimiter.Allow("create:" + s.clientIP(r)) {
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
		if tracks, err = s.prepareTracks(tracks, s.cfg.AllowLocalFiles); err != nil {
			errToHTTP(w, err)
			return
		}
	}
	// Reject over-limit payloads before the room exists so no empty orphan is
	// left behind (the room-level cap in AddTracks truncates as a backstop).
	if s.cfg.MaxTracks > 0 && len(tracks) > s.cfg.MaxTracks {
		writeErr(w, http.StatusRequestEntityTooLarge, "room_full", "В комнате достигнут лимит треков")
		return
	}
	rm, err := s.mgr.Create(body.Name, collab)
	if err != nil {
		writeErr(w, http.StatusInternalServerError, "server_error", "Не удалось создать комнату")
		return
	}
	if len(tracks) > 0 {
		rm.AddTracks(tracks)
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
		TrackIDs []string `json:"trackIDs"`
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
	case "removeTracks":
		if len(args.TrackIDs) == 0 {
			errToHTTP(w, fmt.Errorf("%w: trackIDs required", room.ErrBadRequest))
			return
		}
		if err := rm.RemoveTracks(args.TrackIDs); err != nil {
			errToHTTP(w, err)
			return
		}
	case "clearQueue":
		rm.ClearQueue()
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
		if !s.extractLimiter.Allow("extract:" + s.clientIP(r)) {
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
		} else {
			normalized, err := extract.NormalizeURL(body.URL)
			if err != nil {
				errToHTTP(w, err)
				return
			}
			if err := netguard.ValidateSourceURL(normalized.String(), s.cfg.AllowPrivateSources); err != nil {
				errToHTTP(w, fmt.Errorf("%w: %v", room.ErrBadRequest, err))
				return
			}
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
		tracks, err := s.prepareTracks(body.Tracks, s.localFilesAllowed(role))
		if err != nil {
			errToHTTP(w, err)
			return
		}
		// Client-minted ids may collide across rooms; re-mint to be safe.
		for i := range tracks {
			tracks[i].ID = room.NewTrackID()
			tracks[i].StreamURL = nil
		}
		// Hard REST-level guard: AddTracks would truncate, but a client asking
		// for more than fits must learn why (413) instead of silently losing
		// tracks.
		if s.cfg.MaxTracks > 0 {
			if snap := rm.Snapshot(); len(snap.Tracks)+len(tracks) > s.cfg.MaxTracks {
				writeErr(w, http.StatusRequestEntityTooLarge, "room_full", "В комнате достигнут лимит треков")
				return
			}
		}
		added := rm.AddTracks(tracks)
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

// handleUpload stores raw audio bytes for a track (host only). The body is
// streamed into a temp file inside the room's media dir, so even a large
// upload never sits in memory; the per-room quota is enforced while copying.
func (s *Server) handleUpload(w http.ResponseWriter, r *http.Request) {
	rm, role, ok := s.auth(w, r, false)
	if !ok {
		return
	}
	if role != room.RoleHost {
		writeErr(w, http.StatusForbidden, "forbidden", "Загружать файлы может только хост")
		return
	}
	if !s.uploadLimiter.Allow("upload:" + s.clientIP(r)) {
		errToHTTP(w, errRateLimited)
		return
	}
	_, ext := uploadExtension(r)
	if ext == "" {
		writeErr(w, http.StatusUnsupportedMediaType, "unsupported_media", "Можно загружать только аудиофайлы")
		return
	}
	maxBytes := s.cfg.MaxUploadMB << 20
	tooLarge := fmt.Sprintf("Файл больше лимита (%d МБ)", s.cfg.MaxUploadMB)
	if maxBytes <= 0 || r.ContentLength > maxBytes {
		writeErr(w, http.StatusRequestEntityTooLarge, "file_too_large", tooLarge)
		return
	}

	dir, err := s.mgr.EnsureMediaDir(rm.ID())
	if err != nil {
		writeErr(w, http.StatusInternalServerError, "server_error", "Не удалось создать хранилище комнаты")
		return
	}
	quotaFull := fmt.Sprintf("Хранилище комнаты заполнено (лимит %d МБ)", s.cfg.MaxRoomMediaMB)
	limit := maxBytes
	quotaCapped := false
	if quota := s.cfg.MaxRoomMediaMB << 20; quota > 0 {
		remaining := quota - dirUsage(dir)
		if remaining <= 0 {
			writeErr(w, http.StatusRequestEntityTooLarge, "room_quota_exceeded", quotaFull)
			return
		}
		if remaining < limit {
			limit = remaining
			quotaCapped = true
		}
	}

	trackID := room.NewTrackID()
	tmp, err := os.CreateTemp(dir, trackID+".*.upload")
	if err != nil {
		writeErr(w, http.StatusInternalServerError, "server_error", "Не удалось сохранить файл")
		return
	}
	tmpName := tmp.Name()
	committed := false
	defer func() {
		if !committed {
			tmp.Close()
			os.Remove(tmpName)
		}
	}()

	written, err := io.Copy(tmp, http.MaxBytesReader(w, r.Body, limit))
	if err != nil {
		var tooBig *http.MaxBytesError
		if errors.As(err, &tooBig) {
			if quotaCapped {
				writeErr(w, http.StatusRequestEntityTooLarge, "room_quota_exceeded", quotaFull)
			} else {
				writeErr(w, http.StatusRequestEntityTooLarge, "file_too_large", tooLarge)
			}
			return
		}
		writeErr(w, http.StatusBadRequest, "bad_request", "Не удалось прочитать файл")
		return
	}
	if written == 0 {
		errToHTTP(w, fmt.Errorf("%w: пустой файл", room.ErrBadRequest))
		return
	}
	if err := tmp.Close(); err != nil {
		writeErr(w, http.StatusInternalServerError, "server_error", "Не удалось сохранить файл")
		return
	}
	if err := os.Chmod(tmpName, 0o640); err != nil {
		writeErr(w, http.StatusInternalServerError, "server_error", "Не удалось сохранить файл")
		return
	}
	fileName := trackID + "." + ext
	if err := os.Rename(tmpName, filepath.Join(dir, fileName)); err != nil {
		writeErr(w, http.StatusInternalServerError, "server_error", "Не удалось сохранить файл")
		return
	}
	committed = true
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
	rm.AddTracks([]model.Track{tr})
	writeJSON(w, http.StatusCreated, map[string]any{"track": tr, "state": s.statePayload(rm)})
}

// ticketTTLFor picks the stream-ticket lifetime for a track: at least
// cfg.TicketTTL, and long enough to cover the whole media plus a 2-minute
// margin (seeking near the end must not hit an expired grant). Capped at 24h.
func (s *Server) ticketTTLFor(t model.Track) time.Duration {
	const maxTicketTTL = 24 * time.Hour
	ttl := s.cfg.TicketTTL
	if t.Duration != nil {
		if need := time.Duration(*t.Duration*float64(time.Second)) + 2*time.Minute; need > ttl {
			ttl = need
		}
	}
	if ttl > maxTicketTTL {
		ttl = maxTicketTTL
	}
	return ttl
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
	track, found := rm.TrackByID(trackID)
	if !found {
		writeErr(w, http.StatusNotFound, "not_found", "Трек не найден")
		return
	}
	// `fresh=1` is the client's retry path after a playback failure: forget the
	// cached signed CDN URL (and the negative-cache marker) so the next stream
	// request runs a fresh extraction instead of serving the same dead link.
	if r.URL.Query().Get("fresh") == "1" {
		rm.DropResolved(trackID)
		s.sm.Invalidate(rm.ID(), trackID)
	}
	ttl := s.ticketTTLFor(track)
	token, exp := s.mgr.TicketForWithTTL(rm.ID(), trackID, ttl)
	writeJSON(w, http.StatusOK, map[string]any{
		"url":        fmt.Sprintf("/stream/%s/%s?exp=%d&t=%s", rm.ID(), trackID, exp, token),
		"expiresIn":  int64(ttl / time.Second),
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
	return ids.ValidID(id, 12)
}

// uploadExtension derives the stored file extension from the upload headers.
// An empty extension means the request does not look like audio: the
// Content-Type is neither audio/* nor application/octet-stream and the file
// name carries no known audio extension.
func uploadExtension(r *http.Request) (contentType, ext string) {
	contentType = strings.ToLower(strings.TrimSpace(r.Header.Get("Content-Type")))
	if i := strings.IndexByte(contentType, ';'); i >= 0 {
		contentType = strings.TrimSpace(contentType[:i])
	}
	filename := r.Header.Get("X-Soundlink-Filename")
	switch {
	case contentType == "application/octet-stream":
		// Opaque binary bodies are accepted, but prefer the real name.
		if e, ok := audioFileExtension(filename); ok {
			return contentType, e
		}
		return contentType, "mp3"
	case strings.HasPrefix(contentType, "audio/"):
		if e, ok := audioContentTypeExtension(contentType); ok {
			return contentType, e
		}
		if e, ok := audioFileExtension(filename); ok {
			return contentType, e
		}
		return contentType, "mp3"
	default:
		if e, ok := audioFileExtension(filename); ok {
			return contentType, e
		}
		return contentType, ""
	}
}

// audioContentTypeExtension maps a Content-Type to a stored extension.
func audioContentTypeExtension(contentType string) (string, bool) {
	ct := strings.ToLower(contentType)
	switch {
	case strings.Contains(ct, "mpeg"), strings.Contains(ct, "mp3"):
		return "mp3", true
	case strings.Contains(ct, "mp4"), strings.Contains(ct, "m4a"), strings.Contains(ct, "aac"):
		return "m4a", true
	case strings.Contains(ct, "flac"):
		return "flac", true
	case strings.Contains(ct, "opus"):
		return "opus", true
	case strings.Contains(ct, "ogg"):
		return "ogg", true
	case strings.Contains(ct, "wav"), strings.Contains(ct, "wave"):
		return "wav", true
	}
	return "", false
}

// audioFileExtension maps a file name to a stored audio extension.
func audioFileExtension(filename string) (string, bool) {
	if filename == "" {
		return "", false
	}
	dot := strings.LastIndexByte(filename, '.')
	if dot < 0 {
		return "", false
	}
	switch ext := strings.ToLower(filename[dot+1:]); ext {
	case "mp3", "m4a", "aac", "flac", "wav", "aiff", "aif", "mp4", "caf", "opus", "ogg", "oga", "m4b":
		return ext, true
	}
	return "", false
}

// dirUsage sums the sizes of the files directly inside dir (the room's media
// catalog).
func dirUsage(dir string) int64 {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return 0
	}
	var total int64
	for _, e := range entries {
		if e.IsDir() {
			continue
		}
		if info, err := e.Info(); err == nil {
			total += info.Size()
		}
	}
	return total
}
