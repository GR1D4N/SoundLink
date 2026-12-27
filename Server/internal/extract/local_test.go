package extract

import (
	"context"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func writeTestFile(t *testing.T, dir, name string, body []byte) string {
	t.Helper()
	path := filepath.Join(dir, name)
	if err := os.WriteFile(path, body, 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestResolveLocalPath(t *testing.T) {
	dir := t.TempDir()
	path := writeTestFile(t, dir, "song.mp3", []byte("audio"))

	got, err := ResolveLocalPath(path)
	if err != nil || got != path {
		t.Fatalf("plain path: %q %v", got, err)
	}
	got, err = ResolveLocalPath("file://" + path)
	if err != nil || got != path {
		t.Fatalf("file URL: %q %v", got, err)
	}
	spaced := writeTestFile(t, dir, "With Space.mp3", []byte("audio"))
	fileURL := (&url.URL{Scheme: "file", Path: spaced}).String()
	if got, err := ResolveLocalPath(fileURL); err != nil || got != spaced {
		t.Fatalf("escaped file URL: %q %v", got, err)
	}
	if _, err := ResolveLocalPath(filepath.Join(dir, "missing.mp3")); err == nil {
		t.Fatal("missing file must fail")
	}
	if _, err := ResolveLocalPath("relative/song.mp3"); err == nil {
		t.Fatal("relative path must fail")
	}

	if !IsLocalSource(path) || !IsLocalSource("file://"+path) {
		t.Fatal("local sources not recognized")
	}
	if IsLocalSource("https://example.com/a.mp3") {
		t.Fatal("remote URL classified as local")
	}
}

func TestExtractLocalFileAndConfig(t *testing.T) {
	dir := t.TempDir()
	song := writeTestFile(t, dir, "My Song.mp3", []byte("audio"))
	localOnly := writeTestFile(t, dir, "mix.link",
		[]byte(`{"format":"soundlink","version":1,"tracks":[{"id":"l1","title":"My Song","sourceURL":"`+song+`","source":"Local","isDirect":true}]}`))

	e := New("", 10)
	// Without the opt-in local files stay rejected as before.
	if _, err := e.Extract(context.Background(), song); err == nil {
		t.Fatal("local path accepted without AllowLocalFiles")
	}

	res, err := e.ExtractWithOptions(context.Background(), song, ExtractOptions{AllowLocalFiles: true})
	if err != nil {
		t.Fatal(err)
	}
	if len(res.Tracks) != 1 || res.Tracks[0].SourceURL != song || !res.Tracks[0].IsDirect {
		t.Fatalf("local track: %+v", res.Tracks)
	}

	res, err = e.ExtractWithOptions(context.Background(), localOnly, ExtractOptions{AllowLocalFiles: true})
	if err != nil {
		t.Fatal(err)
	}
	if len(res.Tracks) != 1 || res.Tracks[0].SourceURL != song {
		t.Fatalf("local config: %+v", res.Tracks)
	}
}

func TestParseConfigLocalFilesOption(t *testing.T) {
	dir := t.TempDir()
	song := writeTestFile(t, dir, "song.flac", []byte("audio"))
	missing := filepath.Join(dir, "gone.mp3")
	body := `{"format":"soundlink","version":1,"tracks":[
	  {"id":"a","title":"Remote","sourceURL":"https://x/a.mp3","isDirect":true},
	  {"id":"b","title":"Local","sourceURL":"` + song + `","isDirect":true},
	  {"id":"c","title":"Missing","sourceURL":"` + missing + `","isDirect":true}
	]}`
	e := New("", 10)

	res, err := e.ParseConfigWithOptions([]byte(body), ParseOptions{AllowLocalFiles: true})
	if err != nil {
		t.Fatal(err)
	}
	if len(res.Tracks) != 2 || res.Tracks[1].SourceURL != song || !res.Tracks[1].IsDirect {
		t.Fatalf("local track handling: %+v", res.Tracks)
	}
	if res.Tracks[1].Source == nil || !strings.EqualFold(*res.Tracks[1].Source, "Local") {
		t.Fatalf("local source tag: %+v", res.Tracks[1].Source)
	}

	// An existing local-only config becomes playable; a missing-only one still
	// reports a clear "nothing found" error.
	if _, err := e.ParseConfigWithOptions([]byte(`[{"id":"l","title":"Local","sourceURL":"`+song+`"}]`), ParseOptions{AllowLocalFiles: true}); err != nil {
		t.Fatalf("local-only config rejected: %v", err)
	}
	if _, err := e.ParseConfigWithOptions([]byte(`[{"id":"l","title":"Missing","sourceURL":"`+missing+`"}]`), ParseOptions{AllowLocalFiles: true}); err == nil {
		t.Fatal("missing local-only config must fail")
	}
}
