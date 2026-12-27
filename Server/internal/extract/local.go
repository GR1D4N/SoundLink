package extract

import (
	"errors"
	"fmt"
	"net/url"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	"soundlink/server/internal/model"
	"soundlink/server/internal/room"
)

// Local-file errors surfaced to the API layer.
var (
	ErrLocalFilesDisabled = errors.New("local files are disabled on this server")
	ErrLocalFilesHostOnly = errors.New("local files can only be added by the room host")
	ErrLocalFileNotFound  = errors.New("local file not found")
)

// IsLocalSource reports whether raw points at the server's own filesystem:
// absolute POSIX paths, home-relative `~/...` paths and `file://` URLs. The
// check is intentionally syntactic; ResolveLocalPath confirms the file.
func IsLocalSource(raw string) bool {
	text := trimLocalPath(raw)
	if text == "" {
		return false
	}
	lower := strings.ToLower(text)
	if strings.HasPrefix(lower, "file:") {
		return true
	}
	return text == "~" || strings.HasPrefix(text, "~/") ||
		strings.HasPrefix(text, `~\`) || filepath.IsAbs(text)
}

// ResolveLocalPath converts a local source (path or file:// URL) into a clean
// absolute path and verifies that it is an existing regular file.
func ResolveLocalPath(raw string) (string, error) {
	text := trimLocalPath(raw)
	if text == "" {
		return "", ErrInvalidURL
	}
	if strings.HasPrefix(strings.ToLower(text), "file:") {
		u, err := url.Parse(text)
		if err != nil || !strings.EqualFold(u.Scheme, "file") {
			return "", ErrInvalidURL
		}
		// file://host/... is a remote SMB-style path; only the local host or
		// an empty authority is meaningful to the server.
		if u.Host != "" && !strings.EqualFold(u.Host, "localhost") {
			return "", fmt.Errorf("%w: file URL host %q", ErrInvalidURL, u.Host)
		}
		text = u.Path
		if text == "" {
			text = u.Opaque
		}
		if runtime.GOOS == "windows" && len(text) > 2 && text[0] == '/' && text[2] == ':' {
			text = text[1:]
		}
	}
	if text == "~" || strings.HasPrefix(text, "~/") || strings.HasPrefix(text, `~\`) {
		home, err := os.UserHomeDir()
		if err != nil {
			return "", fmt.Errorf("%w: no home directory", ErrInvalidURL)
		}
		text = filepath.Join(home, text[1:])
	}
	if !filepath.IsAbs(text) {
		return "", ErrInvalidURL
	}
	path := filepath.Clean(text)
	st, err := os.Stat(path)
	if err != nil {
		if os.IsNotExist(err) {
			return "", fmt.Errorf("%w: %s", ErrLocalFileNotFound, path)
		}
		return "", fmt.Errorf("%w: %v", ErrLocalFileNotFound, err)
	}
	if !st.Mode().IsRegular() {
		return "", fmt.Errorf("%w: %s", ErrLocalFileNotFound, path)
	}
	return path, nil
}

// ResolveLocalAudio resolves a local source and ensures the file type is one
// the stream proxy can serve (the same extensions accepted for remote links).
func ResolveLocalAudio(raw string) (string, error) {
	path, err := ResolveLocalPath(raw)
	if err != nil {
		return "", err
	}
	ext := strings.TrimPrefix(strings.ToLower(filepath.Ext(path)), ".")
	if !directExtensions[ext] {
		return "", fmt.Errorf("%w: локальные файлы .%s не поддерживаются", ErrUnsupported, ext)
	}
	return path, nil
}

func isAudioPath(path string) bool {
	ext := strings.TrimPrefix(strings.ToLower(filepath.Ext(path)), ".")
	return directExtensions[ext]
}

func isConfigPath(path string) bool {
	ext := strings.TrimPrefix(strings.ToLower(filepath.Ext(path)), ".")
	return configExtensions[ext]
}

func trimLocalPath(raw string) string {
	return strings.TrimSpace(strings.Trim(strings.TrimSpace(raw), `"'`))
}

// extractLocal turns a server-local path into a track, or reads a local
// `.link`/`.json` config (whose own local track paths are then accepted too).
func (e *Extractor) extractLocal(raw string) (*Result, error) {
	path, err := ResolveLocalPath(raw)
	if err != nil {
		return nil, err
	}
	switch {
	case isConfigPath(path):
		body, err := os.ReadFile(path)
		if err != nil {
			return nil, fmt.Errorf("%w: %v", ErrLocalFileNotFound, err)
		}
		if len(body) > maxConfigBytes {
			return nil, ErrTooLarge
		}
		return e.ParseConfigWithOptions(body, ParseOptions{AllowLocalFiles: true})
	case isAudioPath(path):
		return localTrack(path), nil
	default:
		ext := strings.TrimPrefix(strings.ToLower(filepath.Ext(path)), ".")
		return nil, fmt.Errorf("%w: локальные файлы .%s не поддерживаются", ErrUnsupported, ext)
	}
}

func localTrack(path string) *Result {
	title := strings.TrimSuffix(filepath.Base(path), filepath.Ext(path))
	title = strings.NewReplacer("_", " ").Replace(title)
	if strings.TrimSpace(title) == "" {
		title = filepath.Base(path)
	}
	source := "Local"
	now := time.Now().UTC().Truncate(time.Millisecond)
	tr := model.Track{
		ID:        room.NewTrackID(),
		Title:     title,
		SourceURL: path,
		Source:    &source,
		IsDirect:  true,
		AddedAt:   &now,
	}
	return &Result{Tracks: []model.Track{tr}}
}
