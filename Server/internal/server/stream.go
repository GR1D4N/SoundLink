package server

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"

	"soundlink/server/internal/extract"
	"soundlink/server/internal/model"
	"soundlink/server/internal/room"
)

// streamProxy relays audio to clients over the server's own HTTPS origin.
// Direct CDN links (and their signed tokens/headers) never reach clients: the
// room hides sources, and clients only ever see the server's domain.
type streamProxy struct {
	srv *Server

	mu      sync.Mutex
	pending map[string]*resolveCall    // singleflight per "room|track"
	failed  map[string]negativeResolve // recently failed "room|track"
	// playlists caches rewritten HLS playlists for a few seconds (AVPlayer
	// re-requests master/media while probing).
	playlists map[string]playlistEntry

	// resolveSem bounds concurrent yt-dlp resolutions; streamSem bounds
	// concurrently proxied audio/HLS-playlist streams (segments are free).
	resolveSem chan struct{}
	streamSem  chan struct{}
}

type negativeResolve struct {
	err   string
	until time.Time
}

type resolveCall struct {
	done    chan struct{}
	url     string
	headers map[string]string
	err     error
}

const (
	// resolveWorkers caps concurrent extractor runs (yt-dlp is heavy).
	resolveWorkers = 8
	// maxProxyStreams caps concurrent audio flows through the proxy.
	maxProxyStreams = 200
	// resolveTimeout bounds a shared resolution even when nobody waits anymore.
	resolveTimeout = 60 * time.Second
	// negativeTTL keeps a failed track from re-running yt-dlp on every request.
	negativeTTL = 15 * time.Second
	// maxNegativeResolves bounds the negative cache (expired entries are
	// evicted on insert, then an arbitrary entry is dropped if still full).
	maxNegativeResolves = 256
)

// errStreamBusy is returned when the resolver pool is saturated.
var errStreamBusy = errors.New("busy")

// upstreamError is a classified media-source failure. Clients must be able to
// tell these apart: a 403 is reserved for the room ticket, while an upstream
// rejection is a 503 (retry the same URL) or a 502 (needs a fresh resolution).
type upstreamError struct {
	Status     int
	Code       string
	Message    string
	RetryAfter int
}

func (e *upstreamError) Error() string { return e.Code + ": " + e.Message }

func newNotReadyError(detail string) *upstreamError {
	if detail == "" {
		detail = "источник ещё не готов отдавать поток"
	}
	return &upstreamError{
		Status:     http.StatusServiceUnavailable,
		Code:       "upstream_not_ready",
		Message:    detail,
		RetryAfter: 2,
	}
}

func newSourceError(detail string) *upstreamError {
	if detail == "" {
		detail = "источник недоступен"
	}
	return &upstreamError{
		Status:  http.StatusBadGateway,
		Code:    "source_unavailable",
		Message: detail,
	}
}

// writeStreamError writes the classified error as JSON. AVPlayer ignores the
// body, but the HTTP status drives the client retry policy and the JSON makes
// the cause visible in logs/diagnostics.
func writeStreamError(w http.ResponseWriter, err error) {
	if errors.Is(err, context.Canceled) {
		return
	}
	if errors.Is(err, errStreamBusy) {
		writeBusy(w)
		return
	}
	var ue *upstreamError
	if !errors.As(err, &ue) {
		ue = newSourceError(err.Error())
	}
	if ue.RetryAfter > 0 {
		w.Header().Set("Retry-After", strconv.Itoa(ue.RetryAfter))
	}
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(ue.Status)
	_ = json.NewEncoder(w).Encode(map[string]any{
		"error":      ue.Code,
		"message":    ue.Message,
		"retryAfter": ue.RetryAfter,
	})
}

// isTransientUpstream reports statuses that usually clear up on the same signed
// URL after a short delay (Google Video answers 403 for ~1–2 s after issuing a
// brand-new URL) or on a quick retry (CDN hiccups, 429/5xx).
func isTransientUpstream(code int) bool {
	switch code {
	case http.StatusUnauthorized, http.StatusForbidden, http.StatusRequestTimeout,
		http.StatusTooManyRequests:
		return true
	}
	return code >= 500
}

// warmDelays is the backoff used to wait for a freshly extracted URL to become
// playable. Measured against YouTube: 403 at +0/0.3/1 s, 206 at +2 s.
var warmDelays = []time.Duration{0, 300 * time.Millisecond, 700 * time.Millisecond, 1200 * time.Millisecond, 2000 * time.Millisecond}

const warmBudget = 6 * time.Second

// warmUp probes a freshly resolved URL with a tiny ranged GET until the origin
// serves it. It never uses HEAD: Google Video keeps answering 403 to HEAD long
// after a GET works.
func (p *streamProxy) warmUp(ctx context.Context, upstream string, headers map[string]string) error {
	if !isHTTPURL(upstream) {
		return nil
	}
	deadline := time.Now().Add(warmBudget)
	started := time.Now()
	var last string
	for attempt, delay := range warmDelays {
		if delay > 0 {
			select {
			case <-time.After(delay):
			case <-ctx.Done():
				return ctx.Err()
			}
		}
		if time.Now().After(deadline) {
			break
		}
		resp, err := p.fetchWithRange(ctx, upstream, headers, "bytes=0-0")
		if err != nil {
			if errors.Is(err, context.Canceled) || errors.Is(err, context.DeadlineExceeded) {
				return err
			}
			last = err.Error()
			continue
		}
		status := resp.StatusCode
		_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 4096))
		resp.Body.Close()
		switch {
		case status == http.StatusOK || status == http.StatusPartialContent || status == http.StatusRequestedRangeNotSatisfiable:
			if attempt > 0 {
				log.Printf("stream warm-up: %s became ready after %s (%d attempts)", shortenURL(upstream), time.Since(started).Round(100*time.Millisecond), attempt+1)
			}
			return nil
		case isTransientUpstream(status):
			last = fmt.Sprintf("upstream HTTP %d", status)
			continue
		default:
			// 404/410 and other definitive answers: re-extracting the source
			// is the only possible fix.
			return newSourceError(fmt.Sprintf("upstream HTTP %d", status))
		}
	}
	if last == "" {
		last = "upstream did not become ready"
	}
	return newNotReadyError(last)
}

func newStreamProxy(s *Server) *streamProxy {
	return &streamProxy{
		srv:        s,
		pending:    map[string]*resolveCall{},
		failed:     map[string]negativeResolve{},
		playlists:  map[string]playlistEntry{},
		resolveSem: make(chan struct{}, resolveWorkers),
		streamSem:  make(chan struct{}, maxProxyStreams),
	}
}

// writeBusy answers 503 with a short JSON body; Retry-After tells the client to
// back off instead of hammering the proxy.
func writeBusy(w http.ResponseWriter) {
	w.Header().Set("Retry-After", "5")
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(http.StatusServiceUnavailable)
	_, _ = io.WriteString(w, `{"error":"busy"}`+"\n")
}

// acquireStream reports whether another proxied stream slot is free. It never
// blocks: saturation must fail fast so the server does not pile up goroutines.
func (p *streamProxy) acquireStream() bool {
	select {
	case p.streamSem <- struct{}{}:
		return true
	default:
		return false
	}
}

func (p *streamProxy) releaseStream() { <-p.streamSem }

// failure returns the cached failure message for a track key, if unexpired.
func (p *streamProxy) failure(key string) (string, bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	entry, ok := p.failed[key]
	if !ok {
		return "", false
	}
	if time.Now().After(entry.until) {
		delete(p.failed, key)
		return "", false
	}
	return entry.err, true
}

// noteFailure remembers a failed resolution/upstream fetch for a short while.
func (p *streamProxy) noteFailure(key string, err error) {
	if err == nil || errors.Is(err, errStreamBusy) || errors.Is(err, context.Canceled) {
		return
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	now := time.Now()
	if len(p.failed) >= maxNegativeResolves {
		for k, entry := range p.failed {
			if now.After(entry.until) {
				delete(p.failed, k)
			}
		}
		for k := range p.failed {
			if len(p.failed) < maxNegativeResolves {
				break
			}
			delete(p.failed, k)
		}
	}
	p.failed[key] = negativeResolve{err: err.Error(), until: now.Add(negativeTTL)}
}

func (p *streamProxy) clearFailure(key string) {
	p.mu.Lock()
	delete(p.failed, key)
	p.mu.Unlock()
}

// Invalidate forgets the negative-cache entry for a track so the next stream
// request runs a fresh extraction. Paired with room.DropResolved by the ticket
// handler when a client asks for a fresh stream after a playback failure.
func (p *streamProxy) Invalidate(roomID, trackID string) {
	p.clearFailure(roomID + "|" + trackID)
}

func streamKey(rm *room.Room, trackID string) string { return rm.ID() + "|" + trackID }

// handleStream: GET /stream/{id}/{trackID}?exp=&t=
func (p *streamProxy) handleStream(w http.ResponseWriter, r *http.Request) {
	roomID, trackID := r.PathValue("id"), strings.ToLower(r.PathValue("trackID"))
	exp, _ := strconv.ParseInt(r.URL.Query().Get("exp"), 10, 64)
	tok := r.URL.Query().Get("t")
	if !p.srv.mgr.VerifyTicket(roomID, trackID, tok, exp) {
		// The ticket is the anonymous capability: invalid ones leak nothing.
		http.Error(w, "forbidden", http.StatusForbidden)
		return
	}
	rm, ok := p.srv.mgr.Wake(roomID)
	if !ok {
		http.NotFound(w, r)
		return
	}
	tr, found := rm.TrackByID(trackID)
	if !found {
		http.NotFound(w, r)
		return
	}
	rm.Touch()

	// 0) Server-local file: with SL_ALLOW_LOCAL_FILES the host can point at
	// paths on the server's disk.
	if p.srv.cfg.AllowLocalFiles && extract.IsLocalSource(tr.SourceURL) {
		p.serveLocal(w, r, tr)
		return
	}

	// 1) Uploaded file: serve locally with native Range support.
	if file := rm.UploadFile(trackID); file != "" {
		if f, err := os.Open(file); err == nil {
			st, serr := f.Stat()
			if serr == nil {
				defer f.Close()
				w.Header().Set("Accept-Ranges", "bytes")
				w.Header().Set("Cache-Control", "no-store")
				http.ServeContent(w, r, st.Name(), st.ModTime(), f)
				return
			}
			f.Close()
		}
	}

	// 2) Remote source: cached warmed URL or a fresh yt-dlp resolution.
	upstream, headers, fromCache, err := p.resolveSource(r.Context(), rm, tr)
	if err != nil {
		log.Printf("stream %s/%s: resolve failed: %v", roomID, trackID, err)
		writeStreamError(w, err)
		return
	}
	// HLS is detected by the resolved URL too: yt-dlp returns m3u8 manifests
	// for YouTube Live (protocol=m3u8_native) without marking the track as HLS.
	if isHLSTrack(tr) || isHLSURL(upstream) {
		rm.MarkHLS(trackID)
		p.serveHLS(w, r, rm, tr, upstream, headers)
		return
	}
	p.proxy(w, r, rm, trackID, upstream, headers, fromCache)
}

// isHLSURL reports whether an upstream URL is an HLS playlist.
func isHLSURL(raw string) bool {
	lower := strings.ToLower(raw)
	return strings.Contains(lower, ".m3u8") ||
		strings.Contains(lower, "manifest.googlevideo.com") ||
		strings.Contains(lower, "hls_playlist")
}

// warmAndCache stores a resolved URL only after it has passed the readiness
// probe. Serving an unprobed YouTube URL is what produced the 403 storm: the
// CDN accepts a freshly signed URL only after ~1–2 seconds.
func (p *streamProxy) warmAndCache(ctx context.Context, rm *room.Room, tr model.Track, upstream string, headers map[string]string) (string, map[string]string, bool, error) {
	if !isHLSURL(upstream) {
		if err := p.warmUp(ctx, upstream, headers); err != nil {
			p.noteDefinitiveFailure(rm, tr.ID, err)
			return "", nil, false, err
		}
	}
	rm.SetResolved(tr.ID, room.ResolvedStream{
		URL:       upstream,
		Headers:   headers,
		ExpiresAt: time.Now().Add(p.srv.mgr.StreamTTL()),
	})
	p.clearFailure(streamKey(rm, tr.ID))
	return upstream, headers, false, nil
}

// noteDefinitiveFailure negative-caches only failures that re-extraction cannot
// fix quickly (dead/forbidden source). "Not ready" verdicts stay retryable.
func (p *streamProxy) noteDefinitiveFailure(rm *room.Room, trackID string, err error) {
	var ue *upstreamError
	if errors.As(err, &ue) && ue.Status == http.StatusBadGateway {
		p.noteFailure(streamKey(rm, trackID), err)
	}
}

// resolveSource returns the effective upstream URL and headers for a track.
// Every URL is warmed before it becomes visible to clients.
func (p *streamProxy) resolveSource(ctx context.Context, rm *room.Room, tr model.Track) (url string, headers map[string]string, fromCache bool, err error) {
	if res, ok := rm.Resolved(tr.ID); ok {
		return res.URL, res.Headers, true, nil
	}
	key := streamKey(rm, tr.ID)
	// A track that just failed is not retried on every request: answer from the
	// negative cache instead of re-running yt-dlp (or refetching a dead URL).
	if msg, ok := p.failure(key); ok {
		return "", nil, false, errors.New(msg)
	}
	if tr.IsDirect && isHTTPURL(tr.SourceURL) {
		return p.warmAndCache(ctx, rm, tr, tr.SourceURL, nil)
	}
	if tr.StreamURL != nil && *tr.StreamURL != "" && isHTTPURL(*tr.StreamURL) {
		return p.warmAndCache(ctx, rm, tr, *tr.StreamURL, nil)
	}
	if !isHTTPURL(tr.SourceURL) {
		return "", nil, false, errors.New("track has no remote source")
	}
	// Serialize concurrent resolutions of the same track (AVPlayer is chatty).
	p.mu.Lock()
	if call, ok := p.pending[key]; ok {
		p.mu.Unlock()
		select {
		case <-call.done:
			return call.url, call.headers, false, call.err
		case <-ctx.Done():
			return "", nil, false, ctx.Err()
		}
	}
	call := &resolveCall{done: make(chan struct{})}
	p.pending[key] = call
	p.mu.Unlock()

	// The leader outlives the request that started it: if the first listener
	// hangs up, the others waiting on call.done must still get the result. The
	// hard timeout keeps a stuck extractor from running forever.
	rctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), resolveTimeout)
	defer cancel()

	var res *room.ResolvedStream
	var rerr error
	select {
	case p.resolveSem <- struct{}{}:
		res, rerr = p.srv.ex.ResolveStream(rctx, tr.SourceURL)
		<-p.resolveSem
	case <-ctx.Done():
		rerr = ctx.Err()
	case <-rctx.Done():
		rerr = errStreamBusy
	}
	if rerr == nil && !isHLSURL(res.URL) {
		// Probe before publishing: a fresh YouTube URL 403s for the first
		// seconds and must not be handed to AVPlayer in that state. HLS
		// manifests are fetched by serveHLS (and micro-cached there).
		rerr = p.warmUp(rctx, res.URL, res.Headers)
	}

	if rerr == nil {
		res.ExpiresAt = time.Now().Add(p.srv.mgr.StreamTTL())
		rm.SetResolved(tr.ID, *res)
		p.clearFailure(key)
		call.url, call.headers = res.URL, res.Headers
	} else {
		var ue *upstreamError
		if errors.As(rerr, &ue) && ue.Status == http.StatusBadGateway {
			// A dead source: don't re-run yt-dlp on every AVPlayer probe.
			p.noteFailure(key, rerr)
		} else if !errors.As(rerr, &ue) {
			// Only real extraction failures are negative-cached. A "not ready"
			// verdict must be retried freely, otherwise the 15 s cooldown hides
			// a URL that is about to start working.
			p.noteFailure(key, rerr)
		}
	}
	call.err = rerr
	close(call.done)
	p.mu.Lock()
	delete(p.pending, key)
	p.mu.Unlock()
	if rerr != nil {
		return "", nil, false, rerr
	}
	return call.url, call.headers, false, nil
}

// sameURLDelays retries the same signed URL before spending a new yt-dlp run:
// a young YouTube URL can 403 briefly even after warm-up, and a CDN hiccup is
// usually gone in under a second.
var sameURLDelays = []time.Duration{0, 300 * time.Millisecond, 800 * time.Millisecond, 1600 * time.Millisecond}

// Warm resolves and probes a track in the background. Called when playback is
// about to reach it, so the first client request does not pay the yt-dlp and
// readiness latency itself.
func (p *streamProxy) Warm(rm *room.Room, tr model.Track) {
	if tr.ID == "" || rm.ListenerCount() == 0 {
		return
	}
	if _, ok := rm.Resolved(tr.ID); ok {
		return
	}
	if rm.UploadFile(tr.ID) != "" || extract.IsLocalSource(tr.SourceURL) {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), resolveTimeout)
	defer cancel()
	if _, _, _, err := p.resolveSource(ctx, rm, tr); err != nil {
		log.Printf("stream prewarm %s/%s: %v", rm.ID(), tr.ID, err)
	}
}

// prewarmPlayback warms the current and the upcoming track of a room.
func (s *Server) prewarmPlayback(rm *room.Room) {
	pb := rm.Playback()
	if pb.TrackID == "" {
		return
	}
	if tr, ok := rm.TrackByID(pb.TrackID); ok {
		go s.sm.Warm(rm, tr)
	}
	if id := rm.UpcomingTrackID(); id != "" {
		if tr, ok := rm.TrackByID(id); ok {
			go s.sm.Warm(rm, tr)
		}
	}
}

// Seed validates a stream URL produced by an extraction pass and caches it.
// Extraction can resolve the stream for a single video before the track exists
// in the room; without this probe the very first play would still receive a
// not-yet-active URL.
func (p *streamProxy) Seed(ctx context.Context, rm *room.Room, trackID string, res room.ResolvedStream) {
	if res.URL == "" || !isHTTPURL(res.URL) {
		return
	}
	if !isHLSURL(res.URL) {
		if err := p.warmUp(ctx, res.URL, res.Headers); err != nil {
			log.Printf("stream seed %s/%s: %v", rm.ID(), trackID, err)
			p.noteDefinitiveFailure(rm, trackID, err)
			return
		}
	}
	res.ExpiresAt = time.Now().Add(p.srv.mgr.StreamTTL())
	rm.SetResolved(trackID, res)
	p.clearFailure(streamKey(rm, trackID))
}

// proxy pipes the upstream response through, forwarding Range requests so
// AVPlayer can seek freely.
func (p *streamProxy) proxy(w http.ResponseWriter, r *http.Request, rm *room.Room, trackID, upstream string, headers map[string]string, fromCache bool) {
	if !p.acquireStream() {
		writeBusy(w)
		return
	}
	defer p.releaseStream()

	resp, err := p.openUpstream(r, rm, trackID, upstream, headers, fromCache)
	if err != nil {
		log.Printf("stream %s/%s: %v", rm.ID(), trackID, err)
		writeStreamError(w, err)
		return
	}
	defer resp.Body.Close()
	p.clearFailure(streamKey(rm, trackID))

	copyStreamHeaders(w, resp)
	rc := http.NewResponseController(w)
	rc.Flush()
	if _, err := io.Copy(w, resp.Body); err != nil && !errors.Is(err, context.Canceled) {
		log.Printf("stream copy: %v", err)
	}
}

// openUpstream opens the media stream with the retry policy:
//  1. retry the same URL a few times with a short backoff;
//  2. only then, for a cached URL, resolve a fresh (already warmed) one;
//  3. fail with a classified error instead of forwarding upstream 403s.
func (p *streamProxy) openUpstream(r *http.Request, rm *room.Room, trackID, upstream string, headers map[string]string, fromCache bool) (*http.Response, error) {
	ctx := r.Context()
	resp, status, err := p.fetchTries(r, upstream, headers)
	if err == nil && resp != nil {
		return resp, nil
	}
	if ctx.Err() != nil {
		return nil, ctx.Err()
	}
	if fromCache {
		fresh, freshHeaders, _, rerr := p.freshResolution(ctx, rm, trackID)
		if rerr != nil {
			return nil, rerr
		}
		resp, status, err = p.fetchTries(r, fresh, freshHeaders)
		if err == nil && resp != nil {
			return resp, nil
		}
		if ctx.Err() != nil {
			return nil, ctx.Err()
		}
	}
	return nil, classifyUpstreamFailure(status, err)
}

// fetchTries makes up to len(sameURLDelays) requests to the same URL. It
// returns either a usable response, or the last HTTP status/network error.
func (p *streamProxy) fetchTries(r *http.Request, upstream string, headers map[string]string) (*http.Response, int, error) {
	var lastStatus int
	var lastErr error
	for attempt, delay := range sameURLDelays {
		if attempt > 0 {
			select {
			case <-time.After(delay):
			case <-r.Context().Done():
				return nil, 0, r.Context().Err()
			}
		}
		resp, err := p.fetch(r, upstream, headers)
		if err != nil {
			if r.Context().Err() != nil {
				return nil, 0, r.Context().Err()
			}
			lastErr = err
			lastStatus = 0
			continue
		}
		if isTransientUpstream(resp.StatusCode) {
			lastStatus = resp.StatusCode
			lastErr = nil
			_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 4096))
			resp.Body.Close()
			continue
		}
		if resp.StatusCode >= http.StatusBadRequest {
			// 404/410 and other definitive answers cannot be fixed by
			// repeating the same request.
			_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 4096))
			resp.Body.Close()
			return nil, resp.StatusCode, nil
		}
		return resp, resp.StatusCode, nil
	}
	return nil, lastStatus, lastErr
}

// freshResolution drops the cached URL and resolves a warmed replacement.
func (p *streamProxy) freshResolution(ctx context.Context, rm *room.Room, trackID string) (string, map[string]string, bool, error) {
	rm.DropResolved(trackID)
	p.clearFailure(streamKey(rm, trackID))
	tr, ok := rm.TrackByID(trackID)
	if !ok {
		return "", nil, false, newSourceError("трек удалён из комнаты")
	}
	return p.resolveSource(ctx, rm, tr)
}

// classifyUpstreamFailure maps the last attempt to the client-facing contract:
// 503 means "retry the same URL", 502 means "the source needs a fresh
// resolution or is unavailable". 403 is never used for upstream failures.
func classifyUpstreamFailure(status int, err error) error {
	switch {
	case status == http.StatusNotFound || status == http.StatusGone:
		return newSourceError(fmt.Sprintf("upstream HTTP %d", status))
	case status != 0 && isTransientUpstream(status):
		return newNotReadyError(fmt.Sprintf("upstream HTTP %d", status))
	case status >= http.StatusBadRequest:
		return newSourceError(fmt.Sprintf("upstream HTTP %d", status))
	case err != nil:
		return newNotReadyError(err.Error())
	default:
		return newNotReadyError("")
	}
}

func (p *streamProxy) fetch(r *http.Request, upstream string, headers map[string]string) (*http.Response, error) {
	return p.fetchWithRange(r.Context(), upstream, headers, r.Header.Get("Range"))
}

// fetchWithRange performs one upstream GET with the resolved headers and an
// explicit Range value ("" = full body). Range 0-0 is used by the warm-up probe.
func (p *streamProxy) fetchWithRange(ctx context.Context, upstream string, headers map[string]string, rng string) (*http.Response, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, upstream, nil)
	if err != nil {
		return nil, err
	}
	for k, v := range headers {
		if isHopByHop(k) {
			continue
		}
		req.Header.Set(k, v)
	}
	if req.Header.Get("User-Agent") == "" {
		req.Header.Set("User-Agent", browserUserAgent)
	}
	// Google CDNs answer 403 when the request advertises content encodings
	// (Go's transport adds `Accept-Encoding: gzip` unless set explicitly).
	if req.Header.Get("Accept-Encoding") == "" {
		req.Header.Set("Accept-Encoding", "identity")
	}
	if rng != "" {
		req.Header.Set("Range", rng)
	}
	return p.srv.httpc.Do(req)
}

func isHopByHop(header string) bool {
	switch strings.ToLower(header) {
	case "connection", "proxy-connection", "keep-alive", "transfer-encoding", "te", "trailer", "upgrade", "host", "content-length":
		return true
	}
	return false
}

func copyStreamHeaders(w http.ResponseWriter, resp *http.Response) {
	for _, h := range []string{"Content-Type", "Content-Length", "Content-Range", "Accept-Ranges", "Content-Disposition"} {
		if v := resp.Header.Get(h); v != "" {
			w.Header().Set(h, v)
		}
	}
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(resp.StatusCode)
}

func isHTTPURL(s string) bool {
	return strings.HasPrefix(s, "http://") || strings.HasPrefix(s, "https://")
}

const browserUserAgent = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
