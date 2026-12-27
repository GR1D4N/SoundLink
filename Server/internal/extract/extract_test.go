package extract

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"testing"
	"time"
)

func TestNormalizeURL(t *testing.T) {
	for _, in := range []string{"youtube.com/watch?v=x", "https://vk.com/audio1_2"} {
		u, err := NormalizeURL(in)
		if err != nil || u.Host == "" {
			t.Fatalf("normalize %q: %v", in, err)
		}
	}
	for _, bad := range []string{"", "/local/path.mp3", "не ссылка"} {
		if _, err := NormalizeURL(bad); err == nil {
			t.Fatalf("expected reject: %q", bad)
		}
	}
}

// A known audio extension must be recognised from the URL alone: when the
// probe fails (404, no HEAD/Range support) the link is still accepted as a
// direct source instead of falling through to yt-dlp.
func TestDirectExtensionAcceptedWhenProbeFails(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.NotFound(w, r)
	}))
	defer srv.Close()

	e := New("", 10) // no yt-dlp: reaching it would fail with ErrToolMissing
	res, err := e.Extract(context.Background(), srv.URL+"/missing.mp3")
	if err != nil {
		t.Fatalf("expected direct fallback for .mp3, got %v", err)
	}
	if len(res.Tracks) != 1 || !res.Tracks[0].IsDirect {
		t.Fatalf("direct fallback: %+v", res.Tracks)
	}
}

// .m3u/.pls files are rejected with a clear message, not by probing/yt-dlp.
func TestPlaylistFileRejectedBeforeProbe(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		t.Errorf("unexpected request to %s", r.URL.Path)
	}))
	defer srv.Close()

	if _, err := New("", 10).Extract(context.Background(), srv.URL+"/radio.m3u"); !errors.Is(err, ErrUnsupported) {
		t.Fatalf("want ErrUnsupported, got %v", err)
	}
}

func TestParseConfigVariants(t *testing.T) {
	e := New("", 10)
	// .link envelope with a playlist defining order.
	env := `{"format":"soundlink","version":1,"exportKind":"playlist",
	  "tracks":[{"id":"t2","title":"B","sourceURL":"https://x/b.mp3","isDirect":true},
	           {"id":"t1","title":"A","sourceURL":"https://x/a.mp3","isDirect":true}],
	  "playlists":[{"id":"p1","name":"Микст","trackIDs":["t2","t1"],"createdAt":"2026-12-26T07:08:21.352Z"}]}`
	res, err := e.ParseConfig([]byte(env))
	if err != nil {
		t.Fatal(err)
	}
	if res.PlaylistName != "Микст" || len(res.Tracks) != 2 || res.Tracks[0].Title != "B" {
		t.Fatalf("playlist ordering not honored: %+v", res)
	}
	// Bare array of tracks.
	raw := `[{"title":"Solo","sourceURL":"https://y/s.mp3"}]`
	res2, err := e.ParseConfig([]byte(raw))
	if err != nil || len(res2.Tracks) != 1 || res2.Tracks[0].ID == "" {
		t.Fatalf("bare array: %+v err=%v", res2, err)
	}
	// Track without sourceURL must be rejected like the client does.
	if _, err := e.ParseConfig([]byte(`{"tracks":[{"title":"x"}]}`)); err == nil {
		t.Fatal("expected rejection of track without sourceURL")
	}
}

func TestExtractDirectAndConfig(t *testing.T) {
	audioBody := make([]byte, 4096)
	for i := range audioBody {
		audioBody[i] = byte(i % 251)
	}
	mux := http.NewServeMux()
	mux.HandleFunc("GET /song.mp3", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "audio/mpeg")
		http.ServeContent(w, r, "song.mp3", time.Time{}, newReadSeeker(audioBody))
	})
	mux.HandleFunc("GET /playlist.link", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"format":"soundlink","version":1,"exportKind":"library","tracks":[{"title":"Из конфига","sourceURL":"https://z/1.mp3"}]}`))
	})
	srv := httptest.NewServer(mux)
	defer srv.Close()

	e := New("", 10)
	res, err := e.Extract(context.Background(), srv.URL+"/song.mp3")
	if err != nil {
		t.Fatal(err)
	}
	if len(res.Tracks) != 1 || !res.Tracks[0].IsDirect || res.Tracks[0].Title != "song" {
		t.Fatalf("direct extract: %+v", res.Tracks)
	}
	res2, err := e.Extract(context.Background(), srv.URL+"/playlist.link")
	if err != nil {
		t.Fatal(err)
	}
	if len(res2.Tracks) != 1 || res2.Tracks[0].Title != "Из конфига" {
		t.Fatalf("config extract: %+v", res2.Tracks)
	}
}

// TestExtractYtdlpFake points the extractor at a stub "yt-dlp" that returns a
// fixed playlist document, exercising the entry -> Track mapping without network.
func TestExtractYtdlpFake(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("shell stub")
	}
	dir := t.TempDir()
	stub := filepath.Join(dir, "yt-dlp")
	doc := map[string]any{
		"title": "Мой плейлист",
		"entries": []any{
			map[string]any{
				"title":         "First",
				"uploader":      "Artist A",
				"duration":      123.4,
				"webpage_url":   "https://site/track/1",
				"url":           "https://cdn.example/1.mp3?token=abc",
				"thumbnail":     "https://img/1.jpg",
				"extractor_key": "Site",
				"http_headers":  map[string]string{"User-Agent": "x", "Referer": "https://site/"},
			},
			map[string]any{
				"title":       "Second",
				"duration":    float64(5),
				"webpage_url": "https://site/track/2",
				"url":         "https://cdn.example/2.mp3",
			},
			// Flat YouTube-style entry: "url" is the watch page, no media URL.
			map[string]any{
				"title":    "YT",
				"url":      "https://www.youtube.com/watch?v=abc123",
				"id":       "abc123",
				"ie_key":   "Youtube",
				"duration": 60,
			},
			map[string]any{"title": "Broken"}, // no source at all -> skipped
		},
	}
	raw, _ := json.Marshal(doc)
	script := "#!/bin/sh\ncat <<'EOF'\n" + string(raw) + "\nEOF\n"
	if err := os.WriteFile(stub, []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	e := New(stub, 10)
	// Extensionless, HTML-ish target -> probe says "other" -> yt-dlp path.
	e.HTTP = &http.Client{Transport: roundTripperFunc(func(r *http.Request) (*http.Response, error) {
		rec := httptest.NewRecorder()
		rec.Header().Set("Content-Type", "text/html")
		rec.WriteHeader(200)
		_, _ = rec.Write([]byte("<html>"))
		return rec.Result(), nil
	})}
	res, err := e.Extract(context.Background(), "https://site/playlist/42")
	if err != nil {
		t.Fatal(err)
	}
	if res.PlaylistName != "Мой плейлист" || len(res.Tracks) != 3 {
		t.Fatalf("playlist mapping: %+v", res)
	}
	first := res.Tracks[0]
	if first.Title != "First" || first.Artist != "Artist A" || first.IsDirect {
		t.Fatalf("track mapping: %+v", first)
	}
	if first.Duration == nil || *first.Duration != 123.4 {
		t.Fatalf("duration: %+v", first.Duration)
	}
	if first.SourceURL != "https://site/track/1" {
		t.Fatalf("sourceURL: %+v", first.SourceURL)
	}
	if first.StreamURL != nil {
		t.Fatalf("stream URL must not leak into the track: %+v", first.StreamURL)
	}
	// Playlists are listed flat: no CDN URLs are resolved at listing time.
	if len(res.Streams) != 0 {
		t.Fatalf("flat playlist must not resolve streams: %+v", res.Streams)
	}
	yt := res.Tracks[2]
	if yt.SourceURL != "https://www.youtube.com/watch?v=abc123" {
		t.Fatalf("flat youtube page url: %+v", yt.SourceURL)
	}
	if yt.Source == nil || *yt.Source != "Youtube" {
		t.Fatalf("flat youtube source tag: %+v", yt.Source)
	}
}

type roundTripperFunc func(*http.Request) (*http.Response, error)

func (f roundTripperFunc) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

type readSeeker struct {
	data []byte
	pos  int64
}

func newReadSeeker(b []byte) *readSeeker { return &readSeeker{data: b} }

func (r *readSeeker) Read(p []byte) (int, error) {
	if r.pos >= int64(len(r.data)) {
		return 0, io.EOF
	}
	n := copy(p, r.data[r.pos:])
	r.pos += int64(n)
	return n, nil
}

func (r *readSeeker) Seek(off int64, whence int) (int64, error) {
	var np int64
	switch whence {
	case 0:
		np = off
	case 1:
		np = r.pos + off
	case 2:
		np = int64(len(r.data)) + off
	}
	r.pos = np
	return np, nil
}
