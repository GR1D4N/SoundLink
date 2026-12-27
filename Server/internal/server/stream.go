package server

import (
	"context"
	"errors"
	"io"
	"log"
	"net"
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
	pending map[string]*resolveCall // singleflight per "room|track"
}

type resolveCall struct {
	done    chan struct{}
	url     string
	headers map[string]string
	err     error
}

func newStreamProxy(s *Server) *streamProxy {
	return &streamProxy{srv: s, pending: map[string]*resolveCall{}}
}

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

	// HLS playlists are rewritten so segments/keys also flow through the
	// proxy (live radio and VOD).
	if isHLSTrack(tr) {
		upstream, headers, _, rerr := p.resolveSource(r.Context(), rm, tr)
		if rerr != nil {
			http.Error(w, "source unavailable", http.StatusBadGateway)
			return
		}
		p.serveHLS(w, r, rm, tr, upstream, headers)
		return
	}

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

	// 2) Remote source: cached resolved URL or fresh yt-dlp resolution.
	upstream, headers, fromCache, err := p.resolveSource(r.Context(), rm, tr)
	if err != nil {
		log.Printf("stream %s/%s: resolve failed: %v", roomID, trackID, err)
		http.Error(w, "source unavailable", http.StatusBadGateway)
		return
	}
	p.proxy(w, r, rm, trackID, upstream, headers, fromCache)
}

// resolveSource returns the effective upstream URL and headers for a track.
func (p *streamProxy) resolveSource(ctx context.Context, rm *room.Room, tr model.Track) (url string, headers map[string]string, fromCache bool, err error) {
	if res, ok := rm.Resolved(tr.ID); ok {
		return res.URL, res.Headers, true, nil
	}
	if tr.IsDirect && isHTTPURL(tr.SourceURL) {
		return tr.SourceURL, nil, false, nil
	}
	if tr.StreamURL != nil && *tr.StreamURL != "" && isHTTPURL(*tr.StreamURL) {
		return *tr.StreamURL, nil, false, nil
	}
	if !isHTTPURL(tr.SourceURL) {
		return "", nil, false, errors.New("track has no remote source")
	}
	// Serialize concurrent resolutions of the same track (AVPlayer is chatty).
	key := rm.ID() + "|" + tr.ID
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

	rctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()
	res, rerr := p.srv.ex.ResolveStream(rctx, tr.SourceURL)
	if rerr == nil {
		res.ExpiresAt = time.Now().Add(p.srv.mgr.StreamTTL())
		rm.SetResolved(tr.ID, *res)
		call.url, call.headers = res.URL, res.Headers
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

// proxy pipes the upstream response through, forwarding Range requests so
// AVPlayer can seek freely.
func (p *streamProxy) proxy(w http.ResponseWriter, r *http.Request, rm *room.Room, trackID, upstream string, headers map[string]string, fromCache bool) {
	resp, err := p.fetch(r, upstream, headers)
	if err != nil {
		if errors.Is(err, context.Canceled) { // client hung up mid-seek
			return
		}
		http.Error(w, "upstream unreachable", http.StatusBadGateway)
		return
	}

	// Expired/forbidden CDN link: drop the cache once and retry with a fresh
	// resolution (yt-dlp returns a new signed URL).
	if fromCache && (resp.StatusCode == http.StatusForbidden || resp.StatusCode == http.StatusGone || resp.StatusCode == http.StatusUnauthorized) {
		resp.Body.Close()
		rm.DropResolved(trackID)
		fresh, freshHeaders, _, rerr := p.resolveSource(r.Context(), rm, mustTrack(rm, trackID))
		if rerr == nil && fresh != "" && fresh != upstream {
			if resp, err = p.fetch(r, fresh, freshHeaders); err != nil {
				http.Error(w, "upstream unreachable", http.StatusBadGateway)
				return
			}
		} else {
			http.Error(w, "source unavailable", http.StatusBadGateway)
			return
		}
	}
	defer resp.Body.Close()

	copyStreamHeaders(w, resp)
	rc := http.NewResponseController(w)
	rc.Flush()
	if _, err := io.Copy(w, resp.Body); err != nil && !errors.Is(err, context.Canceled) {
		log.Printf("stream copy: %v", err)
	}
}

func (p *streamProxy) fetch(r *http.Request, upstream string, headers map[string]string) (*http.Response, error) {
	req, err := http.NewRequestWithContext(r.Context(), http.MethodGet, upstream, nil)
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
	if rng := r.Header.Get("Range"); rng != "" {
		req.Header.Set("Range", rng)
	}
	return httpClient().Do(req)
}

func isHopByHop(header string) bool {
	switch strings.ToLower(header) {
	case "connection", "proxy-connection", "keep-alive", "transfer-encoding", "te", "trailer", "upgrade", "host", "content-length":
		return true
	}
	return false
}

func mustTrack(rm *room.Room, trackID string) model.Track {
	tr, _ := rm.TrackByID(trackID)
	return tr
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

var (
	httpClientOnce sync.Once
	httpClientInst *http.Client
)

func httpClient() *http.Client {
	httpClientOnce.Do(func() {
		httpClientInst = &http.Client{
			// No overall timeout: streams run as long as the client listens;
			// dial and response headers are bounded by the transport.
			Transport: &http.Transport{
				DialContext: (&net.Dialer{
					Timeout:   15 * time.Second,
					KeepAlive: 30 * time.Second,
				}).DialContext,
				MaxIdleConnsPerHost:   8,
				TLSHandshakeTimeout:   15 * time.Second,
				ResponseHeaderTimeout: 30 * time.Second,
			},
		}
	})
	return httpClientInst
}
