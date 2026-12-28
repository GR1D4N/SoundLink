// Package extract turns user-supplied links into tracks the room can stream:
// direct audio URLs (probe), `.link`/library configs (JSON), native VK Music
// (tracks/playlists via an anonymous token) and anything yt-dlp understands
// (YouTube, SoundCloud, Bandcamp, …). Resolved CDN URLs never leave the
// server — clients only ever see the proxy URL.
package extract

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os/exec"
	"path"
	"strconv"
	"strings"
	"sync"
	"time"

	"soundlink/server/internal/model"
	"soundlink/server/internal/room"
)

// Errors surfaced to the API layer.
var (
	ErrInvalidURL   = errors.New("not a valid URL or path")
	ErrNothingFound = errors.New("no playable audio found")
	ErrTooLarge     = errors.New("response too large")
	ErrToolMissing  = errors.New("yt-dlp is not installed on the server")
	ErrToolFailed   = errors.New("extraction failed")
	ErrUnsupported  = errors.New("unsupported media format")
)

// Direct audio extensions (mirrors LinkExtractor.directExtensions in the client).
var directExtensions = map[string]bool{
	"mp3": true, "m4a": true, "m4b": true, "aac": true, "flac": true, "wav": true,
	"aiff": true, "aif": true, "aifc": true, "mp4": true, "caf": true,
	"opus": true, "ogg": true, "oga": true,
}

var configExtensions = map[string]bool{"link": true, "lp": true, "json": true}

// Extractor is safe for concurrent use.
type Extractor struct {
	YtdlpPath   string
	MaxPlaylist int
	HTTP        *http.Client
	// Proxy, when set, is passed to yt-dlp as --proxy so the tool's own
	// connections and DNS lookups go through the in-process netguard proxy
	// instead of bypassing the SSRF guard. Empty means yt-dlp connects
	// directly. Set once at startup via SetProxy, before any extraction runs.
	Proxy string
	// VK is the native VK Music client (yt-dlp has no VK audio extractor).
	VK *vkClient

	versionOnce sync.Once
	version     string
}

func New(ytdlpPath string, maxPlaylist int) *Extractor {
	if ytdlpPath == "" {
		if p, err := exec.LookPath("yt-dlp"); err == nil {
			ytdlpPath = p
		}
	}
	return &Extractor{
		YtdlpPath:   ytdlpPath,
		MaxPlaylist: maxPlaylist,
		HTTP:        &http.Client{Timeout: 30 * time.Second},
		VK:          newVKClient(),
	}
}

// HasTool reports whether yt-dlp is available (for /api/v1/info).
func (e *Extractor) HasTool() bool { return e.YtdlpPath != "" }

// Version returns the yt-dlp version ("" when unavailable), cached after the
// first call. YouTube breakages are usually fixed by updating yt-dlp, so the
// version belongs in diagnostics.
func (e *Extractor) Version() string {
	e.versionOnce.Do(func() {
		if !e.HasTool() {
			return
		}
		ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		defer cancel()
		out, err := exec.CommandContext(ctx, e.YtdlpPath, "--version").Output()
		if err == nil {
			e.version = strings.TrimSpace(string(out))
		}
	})
	return e.version
}

// SetHTTPClient routes every outbound request of the extractor through c:
// direct-link probes and config downloads use e.HTTP, VK Music uses its own
// lazily-created client. Pass the SSRF-guarded netguard client in production.
func (e *Extractor) SetHTTPClient(c *http.Client) {
	if c == nil {
		return
	}
	e.HTTP = c
	e.vkClient().http = c
}

// SetProxy points every yt-dlp invocation at proxyURL (the loopback netguard
// guard proxy, e.g. "http://127.0.0.1:34567"). Call it once at startup, before
// the first extraction: runYtdlp reads e.Proxy without locking.
func (e *Extractor) SetProxy(proxyURL string) {
	e.Proxy = proxyURL
}

// Result of extracting one link.
type Result struct {
	PlaylistName string
	Tracks       []model.Track
	// Streams maps trackID -> resolved upstream URL for yt-dlp results so the
	// room can start proxying without a second extraction pass.
	Streams map[string]room.ResolvedStream
}

// browserUA imitates the web client many CDNs expect.
const browserUA = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"

// ExtractOptions controls optional source kinds for one extraction call.
type ExtractOptions struct {
	// AllowLocalFiles permits server-local paths / file:// URLs. Callers only
	// set it for hosts when SL_ALLOW_LOCAL_FILES is enabled on the instance.
	AllowLocalFiles bool
}

// Extract parses a single source link into tracks.
func (e *Extractor) Extract(ctx context.Context, raw string) (*Result, error) {
	return e.ExtractWithOptions(ctx, raw, ExtractOptions{})
}

// ExtractWithOptions parses a single source link, optionally accepting local
// files on the server (audio paths or `.link`/`.json` configs).
func (e *Extractor) ExtractWithOptions(ctx context.Context, raw string, opts ExtractOptions) (*Result, error) {
	if opts.AllowLocalFiles && IsLocalSource(raw) {
		return e.extractLocal(raw)
	}
	normalized, err := NormalizeURL(raw)
	if err != nil {
		return nil, err
	}
	// VK audio links are not supported by yt-dlp; parse them natively first.
	if link, ok := parseVKLink(normalized); ok {
		return e.extractVK(ctx, link)
	}
	// Extension maps are keyed without the dot ("mp3", "link"), matching
	// client-side `pathExtension`; path.Ext keeps it, so strip it once here.
	ext := strings.ToLower(strings.TrimPrefix(path.Ext(normalized.Path), "."))
	switch ext {
	case "m3u", "pls":
		return nil, fmt.Errorf("%w: файлы плейлистов .m3u/.pls не поддерживаются — используйте прямую аудиоссылку", ErrUnsupported)
	}
	switch {
	case ext == "m3u8":
		return hlsResult(normalized), nil
	case configExtensions[ext]:
		return e.extractConfig(ctx, normalized.String(), opts)
	case directExtensions[ext]:
		return e.extractDirect(ctx, normalized, opts)
	}
	// Unknown/extensionless: sniff, then fall back to yt-dlp.
	kind, ctype, err := e.probe(ctx, normalized)
	if err == nil {
		switch kind {
		case probeAudio:
			return e.directTrack(normalized, ctype), nil
		case probeJSON:
			return e.extractConfig(ctx, normalized.String(), opts)
		case probeHLS:
			return hlsResult(normalized), nil
		}
	}
	return e.extractYtdlp(ctx, normalized.String())
}

// hlsResult wraps an HLS playlist URL as a streamable track. The stream proxy
// rewrites the playlist so segments/keys also flow through the server.
func hlsResult(u *url.URL) *Result {
	title := path.Base(u.Path)
	if title == "." || title == "" || title == "/" {
		title = "HLS-поток"
	}
	if v, err := url.QueryUnescape(title); err == nil {
		title = v
	}
	source := "HLS"
	tr := model.Track{
		ID:        room.NewTrackID(),
		Title:     title,
		Artist:    u.Host,
		SourceURL: u.String(),
		Source:    &source,
		IsDirect:  true,
	}
	return &Result{Tracks: []model.Track{tr}}
}

// NormalizeURL accepts "youtube.com/watch?v=…"/"vk.ru/audio…" and https:// URLs.
func NormalizeURL(raw string) (*url.URL, error) {
	text := strings.TrimSpace(raw)
	if text == "" {
		return nil, ErrInvalidURL
	}
	if !strings.Contains(text, "://") {
		if strings.HasPrefix(text, "/") || strings.ContainsAny(text, " \n") {
			return nil, ErrInvalidURL // local paths are handled client-side (uploads)
		}
		text = "https://" + text
	}
	u, err := url.Parse(text)
	if err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Host == "" {
		return nil, ErrInvalidURL
	}
	return u, nil
}

// ------------------------------------------------------------- direct ------

type probeKind int

const (
	probeOther probeKind = iota
	probeAudio
	probeJSON
	probeHLS
)

func (e *Extractor) probe(ctx context.Context, u *url.URL) (probeKind, string, error) {
	// Radio/Icecast endpoints routinely ignore HEAD (or hold it open until the
	// client disconnects), so the ranged GET goes first; a failed attempt falls
	// through to HEAD and finally to yt-dlp.
	probeCtx, cancel := context.WithTimeout(ctx, 14*time.Second)
	defer cancel()
	ctype, prefix, err := e.probeOnce(probeCtx, u, http.MethodGet)
	if err != nil {
		ctype, prefix, err = e.probeOnce(probeCtx, u, http.MethodHead)
	} else if ctype == "" {
		// Keep the GET body prefix for JSON sniffing even if HEAD is unavailable.
		if headType, _, headErr := e.probeOnce(probeCtx, u, http.MethodHead); headErr == nil && headType != "" {
			ctype = headType
		}
	}
	if err != nil {
		return probeOther, "", err
	}
	lower := strings.ToLower(ctype)
	switch {
	case strings.Contains(lower, "mpegurl"):
		return probeHLS, lower, nil
	case strings.HasPrefix(lower, "audio/") || strings.Contains(lower, "video/mp4") || strings.Contains(lower, "application/ogg"):
		return probeAudio, lower, nil
	case strings.Contains(lower, "json"):
		return probeJSON, lower, nil
	}
	// Configs are often served as text/plain or without a useful Content-Type
	// (like the desktop client's import, sniff the first bytes).
	if body := bytes.TrimSpace(prefix); len(body) > 0 && (body[0] == '{' || body[0] == '[') {
		return probeJSON, lower, nil
	}
	return probeOther, lower, nil
}

func (e *Extractor) probeOnce(ctx context.Context, u *url.URL, method string) (string, []byte, error) {
	attemptCtx, cancel := context.WithTimeout(ctx, 6*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(attemptCtx, method, u.String(), nil)
	if err != nil {
		return "", nil, err
	}
	req.Header.Set("User-Agent", browserUA)
	req.Header.Set("Accept", "*/*")
	if method == http.MethodGet {
		req.Header.Set("Range", "bytes=0-4095")
	}
	resp, err := e.HTTP.Do(req)
	if err != nil {
		return "", nil, err
	}
	// Headers are all we need for audio/HLS; closing the body stops endless
	// radio streams. Unknown sources keep a small prefix for JSON sniffing.
	defer resp.Body.Close()
	if resp.StatusCode >= 400 && resp.StatusCode != http.StatusPartialContent {
		return "", nil, fmt.Errorf("probe HTTP %d", resp.StatusCode)
	}
	ctype := resp.Header.Get("Content-Type")
	var prefix []byte
	if method == http.MethodGet {
		prefix, _ = io.ReadAll(io.LimitReader(resp.Body, 4096))
	}
	return ctype, prefix, nil
}

func (e *Extractor) extractDirect(ctx context.Context, u *url.URL, opts ExtractOptions) (*Result, error) {
	kind, ctype, err := e.probe(ctx, u)
	if err != nil || kind == probeOther {
		// Extension alone is a strong hint; still accept it as direct.
		return e.directTrack(u, "audio/mpeg"), nil
	}
	if kind == probeJSON {
		return e.extractConfig(ctx, u.String(), opts)
	}
	return e.directTrack(u, ctype), nil
}

func (e *Extractor) directTrack(u *url.URL, ctype string) *Result {
	title := path.Base(u.Path)
	if title == "." || title == "/" || title == "" {
		title = u.Host
	}
	if dot := strings.LastIndexByte(title, '.'); dot > 0 {
		title = title[:dot]
	}
	title = strings.NewReplacer("_", " ", "-", " ").Replace(title)
	if v, err := url.QueryUnescape(title); err == nil {
		title = v
	}
	source := "Direct"
	if h := strings.ToLower(u.Host); strings.Contains(h, "vk") {
		source = "VK"
	}
	tr := model.Track{
		ID:        room.NewTrackID(),
		Title:     title,
		Artist:    "",
		SourceURL: u.String(),
		Source:    &source,
		IsDirect:  true,
	}
	return &Result{Tracks: []model.Track{tr}}
}

// ------------------------------------------------------------- configs -----

const maxConfigBytes = 32 << 20

func (e *Extractor) extractConfig(ctx context.Context, rawURL string, opts ExtractOptions) (*Result, error) {
	reqCtx, cancel := context.WithTimeout(ctx, 20*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(reqCtx, http.MethodGet, rawURL, nil)
	if err != nil {
		return nil, err
	}
	req.Header.Set("User-Agent", browserUA)
	resp, err := e.HTTP.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 400 {
		return nil, fmt.Errorf("%w: HTTP %d", ErrToolFailed, resp.StatusCode)
	}
	body, err := io.ReadAll(io.LimitReader(resp.Body, maxConfigBytes+1))
	if err != nil {
		return nil, err
	}
	if len(body) > maxConfigBytes {
		return nil, ErrTooLarge
	}
	return e.ParseConfigWithOptions(body, ParseOptions{AllowLocalFiles: opts.AllowLocalFiles})
}

// ParseOptions controls config decoding for one import.
type ParseOptions struct {
	// AllowLocalFiles keeps tracks whose sourceURL points at a file that exists
	// on the server (instead of dropping them).
	AllowLocalFiles bool
}

// ParseConfig decodes `.link` envelopes, raw library JSON and bare track
// arrays — the same leniency as the desktop client. Local paths are dropped
// (a room normally cannot read the importer's disk).
func (e *Extractor) ParseConfig(body []byte) (*Result, error) {
	return e.ParseConfigWithOptions(body, ParseOptions{})
}

// ParseConfigWithOptions is ParseConfig with explicit local-file handling.
// Every playlist of a config is merged into one ordered list (a track listed in
// several playlists appears once). When AllowLocalFiles is set, local audio
// paths that exist on the server are kept; missing/unsupported ones are
// skipped, so one stale path never fails an otherwise playable config.
func (e *Extractor) ParseConfigWithOptions(body []byte, opts ParseOptions) (*Result, error) {
	trimmed := bytes.TrimSpace(body)
	if len(trimmed) == 0 {
		return nil, ErrNothingFound
	}
	var tracks []model.Track
	name := ""
	if trimmed[0] == '[' {
		if err := json.Unmarshal(trimmed, &tracks); err != nil {
			return nil, fmt.Errorf("%w: config array: %v", ErrToolFailed, err)
		}
	} else {
		var env model.ConfigEnvelope
		if err := json.Unmarshal(trimmed, &env); err != nil {
			return nil, fmt.Errorf("%w: config JSON: %v", ErrToolFailed, err)
		}
		byID := map[string]model.Track{}
		for _, t := range env.Tracks {
			byID[t.ID] = t
		}
		// Merge every playlist in file order; duplicates are skipped.
		seen := map[string]bool{}
		for _, pl := range env.Playlists {
			if name == "" {
				name = pl.Name
			}
			for _, id := range pl.TrackIDs {
				t, ok := byID[id]
				if !ok || seen[id] {
					continue
				}
				seen[id] = true
				tracks = append(tracks, t)
			}
		}
		// Tracks outside playlists (plain library exports) follow behind.
		for _, t := range env.Tracks {
			if seen[t.ID] {
				continue
			}
			seen[t.ID] = true
			tracks = append(tracks, t)
		}
	}

	playable := make([]model.Track, 0, len(tracks))
	localDropped, localMissing := 0, 0
	for _, t := range tracks {
		if isHTTPURL(t.SourceURL) {
			playable = append(playable, t)
			continue
		}
		if !opts.AllowLocalFiles {
			localDropped++
			continue
		}
		path, err := ResolveLocalAudio(t.SourceURL)
		if err != nil {
			localMissing++
			continue
		}
		t.SourceURL = path
		t.IsDirect = true
		if t.Source == nil || strings.TrimSpace(*t.Source) == "" {
			source := "Local"
			t.Source = &source
		}
		playable = append(playable, t)
	}
	tracks = playable
	if len(tracks) == 0 {
		switch {
		case localMissing > 0:
			return nil, fmt.Errorf("%w: локальные файлы из конфига не найдены на сервере или не являются аудио", ErrNothingFound)
		case localDropped > 0:
			return nil, fmt.Errorf("%w: в конфиге только локальные треки — включите локальные файлы при создании комнаты", ErrNothingFound)
		}
		return nil, ErrNothingFound
	}
	for i := range tracks {
		if tracks[i].ID == "" {
			tracks[i].ID = room.NewTrackID()
		}
	}
	return &Result{PlaylistName: strings.TrimSpace(name), Tracks: tracks}, nil
}

func isHTTPURL(s string) bool {
	return strings.HasPrefix(s, "http://") || strings.HasPrefix(s, "https://")
}

// ------------------------------------------------------------- yt-dlp ------

func (e *Extractor) extractYtdlp(ctx context.Context, rawURL string) (*Result, error) {
	// Playlists are listed *flat* (no per-track stream resolution): resolving
	// dozens/hundreds of entries takes minutes, while the stream proxy resolves
	// each track lazily when it is actually played. Single videos keep the full
	// extraction so their stream can start without a second pass.
	data, err := e.runYtdlp(ctx, rawURL, e.MaxPlaylist, 75*time.Second, true)
	if err != nil {
		return nil, err
	}
	doc, err := decodeYtdlp(data)
	if err != nil {
		return nil, err
	}
	res := &Result{Streams: map[string]room.ResolvedStream{}}
	if entries, isList := doc["entries"].([]any); isList && len(entries) > 0 {
		if t, ok := doc["title"].(string); ok {
			res.PlaylistName = t
		}
		for _, item := range entries {
			entry, ok := item.(map[string]any)
			if !ok {
				continue
			}
			tr, ok := flatEntryToTrack(entry)
			if !ok {
				continue
			}
			res.Tracks = append(res.Tracks, tr)
			if len(res.Tracks) >= e.MaxPlaylist {
				break
			}
		}
	} else {
		tr, stream, ok := entryToTrack(doc)
		if ok {
			res.Tracks = []model.Track{tr}
			if stream.URL != "" {
				res.Streams[tr.ID] = stream
			}
		}
	}
	if len(res.Tracks) == 0 {
		return nil, ErrNothingFound
	}
	return res, nil
}

// ResolveStream returns a fresh playable upstream URL for a track source
// (CDN links expire quickly on YouTube/VK).
func (e *Extractor) ResolveStream(ctx context.Context, sourceURL string) (*room.ResolvedStream, error) {
	if page, err := url.Parse(sourceURL); err == nil {
		if link, ok := parseVKLink(page); ok && !link.isPlaylist && link.track != nil {
			return e.vkClient().resolveVKStream(ctx, *link.track)
		}
	}
	data, err := e.runYtdlp(ctx, sourceURL, 1, 45*time.Second, false)
	if err != nil {
		return nil, err
	}
	doc, err := decodeYtdlp(data)
	if err != nil {
		return nil, err
	}
	if entries, isList := doc["entries"].([]any); isList && len(entries) > 0 {
		if first, ok := entries[0].(map[string]any); ok {
			doc = first
		}
	}
	_, stream, ok := entryToTrack(doc)
	if !ok || stream.URL == "" {
		return nil, ErrNothingFound
	}
	return &stream, nil
}

func (e *Extractor) runYtdlp(ctx context.Context, rawURL string, playlistLimit int, timeout time.Duration, flat bool) ([]byte, error) {
	if !e.HasTool() {
		return nil, ErrToolMissing
	}
	runCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	args := []string{
		"-J",
		// Prefer containers AVFoundation can decode (AAC in m4a, MP3, AAC).
		// Plain `bestaudio` picks WebM/Opus on YouTube, which macOS cannot play.
		"-f", "bestaudio[ext=m4a]/bestaudio[ext=mp3]/bestaudio[protocol^=http]/bestaudio/best",
		"--no-warnings",
		"--playlist-items", "1-" + strconv.Itoa(max1(playlistLimit)),
		"--socket-timeout", "15",
		"--no-progress",
	}
	if flat {
		args = append(args, "--flat-playlist")
	}
	if playlistLimit == 1 {
		args = append(args, "--no-playlist")
	}
	// yt-dlp resolves DNS in its own process and would otherwise bypass the
	// SSRF-guarded Go dialer entirely; --proxy sends it through the loopback
	// netguard proxy, which re-validates every connection.
	if e.Proxy != "" {
		args = append(args, "--proxy", e.Proxy)
	}
	args = append(args, rawURL)
	cmd := exec.CommandContext(runCtx, e.YtdlpPath, args...)
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	err := cmd.Run()
	if err != nil {
		msg := strings.TrimSpace(stderr.String())
		if runCtx.Err() != nil {
			return nil, fmt.Errorf("%w: timeout", ErrToolFailed)
		}
		if strings.Contains(msg, "Requested format is not available") ||
			strings.Contains(msg, "No video formats") || strings.Contains(msg, "not supported") {
			return nil, fmt.Errorf("%w: %s", ErrNothingFound, firstLine(msg))
		}
		return nil, fmt.Errorf("%w: %s", ErrToolFailed, firstLine(msg))
	}
	return stdout.Bytes(), nil
}

func decodeYtdlp(data []byte) (map[string]any, error) {
	var doc map[string]any
	if err := json.Unmarshal(bytes.TrimSpace(data), &doc); err != nil {
		return nil, fmt.Errorf("%w: yt-dlp output: %v", ErrToolFailed, err)
	}
	return doc, nil
}

// flatEntryToTrack maps a `--flat-playlist` entry: metadata only, the stream
// URL is resolved lazily by the proxy when the track is actually played.
func flatEntryToTrack(entry map[string]any) (model.Track, bool) {
	page := firstHTTP(firstNonEmpty(entry["webpage_url"], entry["url"]))
	if page == "" {
		if id, ok := entry["id"].(string); ok && id != "" {
			ie := strings.ToLower(firstNonEmpty(entry["ie_key"], entry["extractor_key"], entry["extractor"]))
			if strings.Contains(ie, "youtube") {
				page = "https://www.youtube.com/watch?v=" + id
			}
		}
	}
	if page == "" {
		return model.Track{}, false
	}
	title, _ := entry["title"].(string)
	artist := firstNonEmpty(entry["uploader"], entry["channel"], entry["artist"], entry["creator"])
	thumb := firstNonEmpty(entry["thumbnail"])
	if list, ok := entry["thumbnails"].([]any); ok && len(list) > 0 {
		if best := pickBestThumb(list); best != "" {
			thumb = best
		}
	}
	source := firstNonEmpty(entry["extractor_key"], entry["extractor"], entry["ie_key"])
	var duration *float64
	if v, ok := toFloat(entry["duration"]); ok && v > 0 {
		duration = &v
	}
	now := time.Now().UTC().Truncate(time.Millisecond)
	tr := model.Track{
		ID:        room.NewTrackID(),
		Title:     title,
		Artist:    artist,
		Duration:  duration,
		SourceURL: page,
		IsDirect:  false,
		AddedAt:   &now,
	}
	if title == "" {
		tr.Title = page
	}
	if source != "" {
		// Flat entries often carry an IE key ("Youtube"); show the familiar tag.
		src := strings.TrimPrefix(source, "YoutubeTab")
		tr.Source = &src
	}
	if thumb != "" {
		tr.ThumbnailURL = &thumb
	}
	return tr, true
}

func firstHTTP(s string) string {
	if strings.HasPrefix(s, "http://") || strings.HasPrefix(s, "https://") {
		return s
	}
	return ""
}

// entryToTrack maps a full yt-dlp info dict to our shared Track schema.
func entryToTrack(entry map[string]any) (model.Track, room.ResolvedStream, bool) {
	webpage, _ := entry["webpage_url"].(string)
	if webpage == "" {
		webpage, _ = entry["webpage_url_basename"].(string)
	}
	title, _ := entry["title"].(string)
	streamURL, _ := entry["url"].(string)
	sourceURL := webpage
	if sourceURL == "" {
		sourceURL = streamURL // keep only the direct URL when no page exists
	}
	if (title == "" || sourceURL == "") && streamURL == "" {
		return model.Track{}, room.ResolvedStream{}, false
	}
	artist := firstNonEmpty(entry["uploader"], entry["channel"], entry["artist"])
	thumb := firstNonEmpty(entry["thumbnail"], entry["thumbnails"] /* fallback handled below */)
	if _, ok := entry["thumbnails"].([]any); ok {
		thumb = pickBestThumb(entry["thumbnails"])
	}
	source := firstNonEmpty(entry["extractor_key"], entry["extractor"])
	var duration *float64
	if v, ok := toFloat(entry["duration"]); ok && v > 0 {
		duration = &v
	}
	now := time.Now().UTC().Truncate(time.Millisecond)
	tr := model.Track{
		ID:        room.NewTrackID(),
		Title:     title,
		Artist:    artist,
		Duration:  duration,
		SourceURL: sourceURL,
		IsDirect:  false,
		AddedAt:   &now,
	}
	if source != "" {
		tr.Source = &source
	}
	if thumb != "" {
		tr.ThumbnailURL = &thumb
	}
	res := room.ResolvedStream{
		URL:     streamURL,
		Headers: requestHeaders(entry),
	}
	if streamURL != "" {
		res.ExpiresAt = time.Now().Add(20 * time.Minute)
	}
	return tr, res, sourceURL != "" || streamURL != ""
}

func requestHeaders(entry map[string]any) map[string]string {
	out := map[string]string{"User-Agent": browserUA}
	for _, key := range []string{"http_headers", "request_headers"} {
		if m, ok := entry[key].(map[string]any); ok {
			for k, v := range m {
				if s, ok := v.(string); ok && !strings.EqualFold(k, "cookie") {
					out[k] = s
				}
			}
		}
	}
	return out
}

func pickBestThumb(v any) string {
	list, _ := v.([]any)
	var best string
	var bestRes float64 = -1
	for _, item := range list {
		m, ok := item.(map[string]any)
		if !ok {
			continue
		}
		u, _ := m["url"].(string)
		res, _ := toFloat(m["resolution"])
		if u != "" && res >= bestRes {
			best, bestRes = u, res
		}
	}
	return best
}

func firstNonEmpty(vals ...any) string {
	for _, v := range vals {
		if s, ok := v.(string); ok && s != "" {
			return s
		}
		if list, ok := v.([]any); ok && len(list) > 0 {
			if m, ok := list[0].(map[string]any); ok {
				if u, ok := m["url"].(string); ok && u != "" {
					return u
				}
			}
		}
	}
	return ""
}

func toFloat(v any) (float64, bool) {
	switch n := v.(type) {
	case float64:
		return n, true
	case int:
		return float64(n), true
	case json.Number:
		f, err := n.Float64()
		return f, err == nil
	}
	return 0, false
}

func firstLine(s string) string {
	if i := strings.IndexByte(s, '\n'); i >= 0 {
		return s[:i]
	}
	return s
}

func max1(v int) int {
	if v < 1 {
		return 1
	}
	return v
}
