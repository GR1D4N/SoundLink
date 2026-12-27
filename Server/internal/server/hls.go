package server

import (
	"bytes"
	"context"
	"encoding/base64"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"regexp"
	"strconv"
	"strings"

	"soundlink/server/internal/model"
	"soundlink/server/internal/room"
)

// HLS support: live radio and VOD playlists are proxied through the server.
// The upstream playlist is rewritten so that every segment, encryption key and
// nested playlist points back at a signed /stream/.../uri URL — clients never
// see the origin CDN, and the room ticket stays the single capability.

var uriAttrRe = regexp.MustCompile(`URI="([^"]*)"`)

const maxPlaylistBytes = 8 << 20

// isHLSTrack marks tracks extracted as HLS playlists.
func isHLSTrack(track model.Track) bool {
	return track.Source != nil && strings.EqualFold(strings.TrimSpace(*track.Source), "HLS")
}

// serveHLS returns the rewritten playlist for a track.
func (p *streamProxy) serveHLS(w http.ResponseWriter, r *http.Request, rm *room.Room, tr model.Track, upstream string, headers map[string]string) {
	body, ctype, err := p.fetchBytes(r.Context(), upstream, headers)
	if err != nil {
		http.Error(w, "hls playlist unavailable", http.StatusBadGateway)
		return
	}
	if !looksLikePlaylist(ctype, body) {
		http.Error(w, "not an HLS playlist", http.StatusBadGateway)
		return
	}
	rewritten := p.rewritePlaylist(r, rm, tr, upstream, string(body))
	w.Header().Set("Content-Type", "application/vnd.apple.mpegurl")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusOK)
	_, _ = io.WriteString(w, rewritten)
}

// handleHLSURI proxies one signed sub-resource: a segment, a key, or a nested
// playlist (which is rewritten recursively).
func (p *streamProxy) handleHLSURI(w http.ResponseWriter, r *http.Request) {
	roomID, trackID := r.PathValue("id"), strings.ToLower(r.PathValue("trackID"))
	exp, _ := strconv.ParseInt(r.URL.Query().Get("exp"), 10, 64)
	token := r.URL.Query().Get("t")
	rawURI, err := base64.RawURLEncoding.DecodeString(r.URL.Query().Get("u"))
	if err != nil || len(rawURI) == 0 {
		http.Error(w, "bad uri", http.StatusBadRequest)
		return
	}
	abs := string(rawURI)
	if !p.srv.mgr.VerifyURITicket(roomID, trackID, abs, token, exp) {
		http.Error(w, "forbidden", http.StatusForbidden)
		return
	}
	parsed, err := url.Parse(abs)
	if err != nil || (parsed.Scheme != "http" && parsed.Scheme != "https") {
		http.Error(w, "bad uri", http.StatusBadRequest)
		return
	}
	rm, ok := p.srv.mgr.Wake(roomID)
	if !ok {
		http.NotFound(w, r)
		return
	}
	tr, found := rm.TrackByID(trackID)
	if !found || !isHLSTrack(tr) {
		http.NotFound(w, r)
		return
	}
	var headers map[string]string
	if res, ok := rm.Resolved(trackID); ok {
		headers = res.Headers
	}

	// Nested playlists (master → media) are detected by type or extension and
	// rewritten; everything else streams through as opaque bytes.
	if strings.Contains(strings.ToLower(parsed.Path), ".m3u8") {
		p.serveHLS(w, r, rm, tr, abs, headers)
		return
	}
	resp, err := p.fetch(r, abs, headers)
	if err != nil {
		http.Error(w, "upstream unavailable", http.StatusBadGateway)
		return
	}
	defer resp.Body.Close()
	if strings.Contains(strings.ToLower(resp.Header.Get("Content-Type")), "mpegurl") {
		body, readErr := io.ReadAll(io.LimitReader(resp.Body, maxPlaylistBytes))
		if readErr != nil {
			http.Error(w, "hls playlist unavailable", http.StatusBadGateway)
			return
		}
		rewritten := p.rewritePlaylist(r, rm, tr, abs, string(body))
		w.Header().Set("Content-Type", "application/vnd.apple.mpegurl")
		w.Header().Set("Cache-Control", "no-store")
		w.WriteHeader(http.StatusOK)
		_, _ = io.WriteString(w, rewritten)
		return
	}
	copyStreamHeaders(w, resp)
	_, _ = io.Copy(w, resp.Body)
}

// rewritePlaylist rewrites every URI reference in an HLS playlist.
func (p *streamProxy) rewritePlaylist(r *http.Request, rm *room.Room, tr model.Track, playlistURL, text string) string {
	base, err := url.Parse(playlistURL)
	if err != nil {
		return text
	}
	rewrite := func(raw string) string {
		raw = strings.TrimSpace(raw)
		if raw == "" {
			return raw
		}
		abs, err := base.Parse(raw)
		if err != nil || (abs.Scheme != "http" && abs.Scheme != "https") {
			return raw
		}
		return p.uriURL(r, rm, tr, abs.String())
	}
	var out strings.Builder
	out.Grow(len(text))
	for _, line := range strings.Split(text, "\n") {
		trimmed := strings.TrimSpace(strings.TrimSuffix(line, "\r"))
		switch {
		case trimmed == "":
			out.WriteString("\n")
		case strings.HasPrefix(trimmed, "#"):
			replaced := uriAttrRe.ReplaceAllStringFunc(trimmed, func(m string) string {
				parts := uriAttrRe.FindStringSubmatch(m)
				if len(parts) != 2 {
					return m
				}
				return `URI="` + rewrite(parts[1]) + `"`
			})
			out.WriteString(replaced)
			out.WriteString("\n")
		default:
			out.WriteString(rewrite(trimmed))
			out.WriteString("\n")
		}
	}
	return out.String()
}

// uriURL mints a signed proxy URL for one sub-resource.
func (p *streamProxy) uriURL(r *http.Request, rm *room.Room, tr model.Track, abs string) string {
	token, exp := p.srv.mgr.URITicket(rm.ID(), tr.ID, abs)
	return fmt.Sprintf("%s/stream/%s/%s/uri?u=%s&exp=%d&t=%s",
		p.srv.baseURL(r), rm.ID(), tr.ID,
		base64.RawURLEncoding.EncodeToString([]byte(abs)), exp, token)
}

func looksLikePlaylist(contentType string, body []byte) bool {
	if strings.Contains(strings.ToLower(contentType), "mpegurl") {
		return true
	}
	trimmed := bytes.TrimSpace(body)
	return bytes.HasPrefix(trimmed, []byte("#EXTM3U"))
}

// fetchBytes GETs a small resource (playlist) with the room's upstream headers.
func (p *streamProxy) fetchBytes(ctx context.Context, upstream string, headers map[string]string) ([]byte, string, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, upstream, nil)
	if err != nil {
		return nil, "", err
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
	if req.Header.Get("Accept-Encoding") == "" {
		req.Header.Set("Accept-Encoding", "identity")
	}
	resp, err := httpClient().Do(req)
	if err != nil {
		return nil, "", err
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 400 {
		return nil, "", fmt.Errorf("upstream HTTP %d", resp.StatusCode)
	}
	body, err := io.ReadAll(io.LimitReader(resp.Body, maxPlaylistBytes))
	return body, resp.Header.Get("Content-Type"), err
}
