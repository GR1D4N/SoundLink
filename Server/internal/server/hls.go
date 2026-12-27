package server

import (
	"bytes"
	"context"
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"regexp"
	"strconv"
	"strings"
	"time"

	"soundlink/server/internal/model"
	"soundlink/server/internal/room"
)

// HLS support: live radio and VOD playlists are proxied through the server.
// The upstream playlist is rewritten so that every segment, encryption key and
// nested playlist points back at a signed /stream/.../uri URL — clients never
// see the origin CDN, and the room ticket stays the single capability.

var uriAttrRe = regexp.MustCompile(`URI="([^"]*)"`)

const (
	maxPlaylistBytes = 8 << 20
	// maxSealedURIBytes bounds both the plaintext and the sealed `u=` payload.
	maxSealedURIBytes = 8 << 10
	// playlistCacheTTL is deliberately tiny: playlists are live documents, but
	// AVPlayer asks for the same master/media several times per second.
	playlistCacheTTL   = 3 * time.Second
	maxCachedPlaylists = 64
)

// errBadSealedURI marks an undecryptable or oversized `u=` capability.
var errBadSealedURI = errors.New("bad sealed uri")

// playlistEntry is one rewritten HLS playlist held in the micro-cache.
type playlistEntry struct {
	body  []byte
	until time.Time
}

// uriCipher derives the AES-GCM key for `u=` tokens: sha256 of a domain
// separator plus the hex-encoded server secret.
func (p *streamProxy) uriCipher() (cipher.AEAD, error) {
	sum := sha256.Sum256([]byte("soundlink-hls-uri\x00" + hex.EncodeToString(p.srv.cfg.Secret)))
	block, err := aes.NewCipher(sum[:])
	if err != nil {
		return nil, err
	}
	return cipher.NewGCM(block)
}

// sealURI encrypts one upstream URI into an opaque, tamper-proof token
// (base64url(nonce||ciphertext)). The origin URL never reaches the client.
func (p *streamProxy) sealURI(abs string) (string, error) {
	if abs == "" || len(abs) > maxSealedURIBytes {
		return "", errBadSealedURI
	}
	gcm, err := p.uriCipher()
	if err != nil {
		return "", err
	}
	nonce := make([]byte, gcm.NonceSize())
	if _, err := rand.Read(nonce); err != nil {
		return "", err
	}
	sealed := gcm.Seal(nonce, nonce, []byte(abs), nil)
	return base64.RawURLEncoding.EncodeToString(sealed), nil
}

// openURI authenticates and decrypts a `u=` token. The old plain-base64 format
// is intentionally not accepted: such links expire within minutes, so a client
// holding one simply re-fetches the playlist and gets fresh sealed URIs.
func (p *streamProxy) openURI(encoded string) (string, error) {
	if encoded == "" {
		return "", errBadSealedURI
	}
	raw, err := base64.RawURLEncoding.DecodeString(encoded)
	if err != nil {
		return "", errBadSealedURI
	}
	gcm, err := p.uriCipher()
	if err != nil {
		return "", err
	}
	ns := gcm.NonceSize()
	if len(raw) <= ns || len(raw) > maxSealedURIBytes+ns+gcm.Overhead() {
		return "", errBadSealedURI
	}
	plain, err := gcm.Open(nil, raw[:ns], raw[ns:], nil)
	if err != nil || len(plain) == 0 {
		return "", errBadSealedURI
	}
	return string(plain), nil
}

// cachedPlaylist returns a rewritten playlist if it is still fresh.
func (p *streamProxy) cachedPlaylist(key string) ([]byte, bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	entry, ok := p.playlists[key]
	if !ok {
		return nil, false
	}
	if time.Now().After(entry.until) {
		delete(p.playlists, key)
		return nil, false
	}
	return entry.body, true
}

// storePlaylist caches only successfully rewritten playlists, evicting expired
// (then arbitrary) entries to keep the map bounded.
func (p *streamProxy) storePlaylist(key string, body []byte) {
	p.mu.Lock()
	defer p.mu.Unlock()
	now := time.Now()
	if len(p.playlists) >= maxCachedPlaylists {
		for k, entry := range p.playlists {
			if now.After(entry.until) {
				delete(p.playlists, k)
			}
		}
		for k := range p.playlists {
			if len(p.playlists) < maxCachedPlaylists {
				break
			}
			delete(p.playlists, k)
		}
	}
	p.playlists[key] = playlistEntry{body: body, until: now.Add(playlistCacheTTL)}
}

func writePlaylist(w http.ResponseWriter, body []byte) {
	w.Header().Set("Content-Type", "application/vnd.apple.mpegurl")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write(body)
}

// isHLSTrack marks tracks extracted as HLS playlists.
func isHLSTrack(track model.Track) bool {
	return track.Source != nil && strings.EqualFold(strings.TrimSpace(*track.Source), "HLS")
}

// serveHLS returns the rewritten playlist for a track.
func (p *streamProxy) serveHLS(w http.ResponseWriter, r *http.Request, rm *room.Room, tr model.Track, upstream string, headers map[string]string) {
	if !p.acquireStream() {
		writeBusy(w)
		return
	}
	defer p.releaseStream()

	// Rewritten playlists are cached for a moment so AVPlayer's probing does
	// not hammer the source on every master/media request.
	cacheKey := rm.ID() + "|" + tr.ID + "|" + upstream
	if body, ok := p.cachedPlaylist(cacheKey); ok {
		writePlaylist(w, body)
		return
	}

	body, ctype, err := p.fetchBytes(r.Context(), upstream, headers)
	if err != nil {
		p.noteFailure(streamKey(rm, tr.ID), err)
		writeStreamError(w, newSourceError("hls playlist unavailable"))
		return
	}
	if !looksLikePlaylist(ctype, body) {
		writeStreamError(w, newSourceError("not an HLS playlist"))
		return
	}
	rewritten := []byte(p.rewritePlaylist(r, rm, tr, upstream, string(body)))
	p.storePlaylist(cacheKey, rewritten)
	p.clearFailure(streamKey(rm, tr.ID))
	writePlaylist(w, rewritten)
}

// handleHLSURI proxies one signed sub-resource: a segment, a key, or a nested
// playlist (which is rewritten recursively).
func (p *streamProxy) handleHLSURI(w http.ResponseWriter, r *http.Request) {
	roomID, trackID := r.PathValue("id"), strings.ToLower(r.PathValue("trackID"))
	exp, _ := strconv.ParseInt(r.URL.Query().Get("exp"), 10, 64)
	token := r.URL.Query().Get("t")
	abs, err := p.openURI(r.URL.Query().Get("u"))
	if err != nil || abs == "" {
		http.Error(w, "bad uri", http.StatusBadRequest)
		return
	}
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
	if !found || (!isHLSTrack(tr) && !rm.IsHLS(trackID)) {
		http.NotFound(w, r)
		return
	}
	var headers map[string]string
	if res, ok := rm.Resolved(trackID); ok {
		headers = res.Headers
	}

	// Nested playlists (master → media) are detected by the URL *ending* in
	// .m3u8; live YouTube segment URLs contain "/playlist/index.m3u8/…/seg.ts"
	// and must be proxied as media, not parsed as playlists.
	if strings.HasSuffix(strings.ToLower(parsed.Path), ".m3u8") {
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
		if !p.acquireStream() {
			writeBusy(w)
			return
		}
		rewritten := []byte(p.rewritePlaylist(r, rm, tr, abs, string(body)))
		writePlaylist(w, rewritten)
		p.releaseStream()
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

// uriURL mints a signed proxy URL for one sub-resource. The upstream URI is
// sealed with AES-GCM and is only ever recovered server-side.
func (p *streamProxy) uriURL(r *http.Request, rm *room.Room, tr model.Track, abs string) string {
	sealed, err := p.sealURI(abs)
	if err != nil {
		// Dropping the URI is safer than leaking the origin CDN: sealing only
		// fails on a broken crypto source, and the client re-fetches anyway.
		return ""
	}
	token, exp := p.srv.mgr.URITicket(rm.ID(), tr.ID, abs)
	return fmt.Sprintf("%s/stream/%s/%s/uri?u=%s&exp=%d&t=%s",
		p.srv.baseURL(r), rm.ID(), tr.ID, sealed, exp, token)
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
	resp, err := p.srv.httpc.Do(req)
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
