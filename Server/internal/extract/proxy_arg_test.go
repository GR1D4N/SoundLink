package extract

import (
	"context"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

// writeYtdlpStub drops a fake "yt-dlp" that records its argv into argsFile and
// prints a single-video document (the stub pattern from TestExtractYtdlpFake,
// with argument capture added so --proxy can be asserted).
func writeYtdlpStub(t *testing.T, argsFile string) string {
	t.Helper()
	stub := filepath.Join(t.TempDir(), "yt-dlp")
	doc := `{"title":"T","webpage_url":"https://site/1","url":"https://cdn.example/1.m4a","extractor_key":"Site"}`
	script := "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$YTDLP_ARGS_FILE\"\ncat <<'EOF'\n" + doc + "\nEOF\n"
	if err := os.WriteFile(stub, []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	return stub
}

func readYtdlpArgs(t *testing.T, argsFile string) []string {
	t.Helper()
	raw, err := os.ReadFile(argsFile)
	if err != nil {
		t.Fatalf("read recorded args: %v", err)
	}
	return strings.Split(strings.TrimSpace(string(raw)), "\n")
}

// With Proxy set, every yt-dlp run must carry --proxy <url> before the
// source URL; the existing flags stay untouched.
func TestRunYtdlpProxyArg(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("shell stub")
	}
	argsFile := filepath.Join(t.TempDir(), "args")
	e := New(writeYtdlpStub(t, argsFile), 10)
	t.Setenv("YTDLP_ARGS_FILE", argsFile)
	e.SetProxy("http://127.0.0.1:34567")

	res, err := e.extractYtdlp(context.Background(), "https://site/1")
	if err != nil {
		t.Fatal(err)
	}
	if len(res.Tracks) != 1 || res.Tracks[0].Title != "T" {
		t.Fatalf("mapping: %+v", res.Tracks)
	}
	args := readYtdlpArgs(t, argsFile)
	idx := -1
	for i, a := range args {
		if a == "--proxy" {
			idx = i
			break
		}
	}
	if idx < 0 || idx+1 >= len(args) || args[idx+1] != "http://127.0.0.1:34567" {
		t.Fatalf("--proxy <url> pair missing from args: %v", args)
	}
	if args[len(args)-1] != "https://site/1" {
		t.Fatalf("source URL must stay last: %v", args)
	}
	for _, flag := range []string{"-J", "--no-warnings", "--flat-playlist", "--playlist-items"} {
		found := false
		for _, a := range args {
			if a == flag {
				found = true
				break
			}
		}
		if !found {
			t.Errorf("existing flag %q lost: %v", flag, args)
		}
	}
}

// Without Proxy (or after clearing it) no --proxy argument is passed, so
// dev installs behave exactly as before.
func TestRunYtdlpNoProxyArgWhenUnset(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("shell stub")
	}
	argsFile := filepath.Join(t.TempDir(), "args")
	e := New(writeYtdlpStub(t, argsFile), 10)
	t.Setenv("YTDLP_ARGS_FILE", argsFile)

	if _, err := e.extractYtdlp(context.Background(), "https://site/1"); err != nil {
		t.Fatal(err)
	}
	for _, a := range readYtdlpArgs(t, argsFile) {
		if strings.HasPrefix(a, "--proxy") {
			t.Fatalf("unexpected proxy arg: %v", a)
		}
	}
	// SetProxy("") clears a previously configured proxy.
	e.SetProxy("http://127.0.0.1:1")
	e.SetProxy("")
	if _, err := e.extractYtdlp(context.Background(), "https://site/1"); err != nil {
		t.Fatal(err)
	}
	for _, a := range readYtdlpArgs(t, argsFile) {
		if strings.HasPrefix(a, "--proxy") {
			t.Fatalf("proxy arg survived SetProxy(\"\"): %v", a)
		}
	}
}
