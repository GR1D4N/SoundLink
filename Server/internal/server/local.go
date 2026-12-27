package server

import (
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"strings"

	"soundlink/server/internal/extract"
	"soundlink/server/internal/model"
	"soundlink/server/internal/netguard"
	"soundlink/server/internal/room"
)

// localFilesAllowed reports whether this caller may reference files on the
// server's own disk. The instance-wide SL_ALLOW_LOCAL_FILES switch is the only
// opt-in; local paths are accepted from the room host (guests cannot read the
// server filesystem anyway).
func (s *Server) localFilesAllowed(role room.Role) bool {
	return s.cfg.AllowLocalFiles && role == room.RoleHost
}

// prepareTracks normalizes client-submitted tracks before they enter a room.
// HTTP(S) sources must pass netguard validation (unless the instance opts into
// private sources); local sources are accepted only when allowLocal is set and
// the file exists on the server. Anything else is rejected explicitly instead
// of being stored as a permanently unplayable track.
func (s *Server) prepareTracks(tracks []model.Track, allowLocal bool) ([]model.Track, error) {
	out := make([]model.Track, 0, len(tracks))
	for _, t := range tracks {
		if isHTTPURL(t.SourceURL) {
			if err := netguard.ValidateSourceURL(t.SourceURL, s.cfg.AllowPrivateSources); err != nil {
				return nil, fmt.Errorf("%w: %v", room.ErrBadRequest, err)
			}
			out = append(out, t)
			continue
		}
		if !extract.IsLocalSource(t.SourceURL) {
			return nil, fmt.Errorf("%w: неподдерживаемый sourceURL %q", room.ErrBadRequest, t.SourceURL)
		}
		if !allowLocal {
			if s.cfg.AllowLocalFiles {
				return nil, extract.ErrLocalFilesHostOnly
			}
			return nil, extract.ErrLocalFilesDisabled
		}
		path, err := extract.ResolveLocalAudio(t.SourceURL)
		if err != nil {
			return nil, err
		}
		t.SourceURL = path
		t.IsDirect = true
		if t.Source == nil || strings.TrimSpace(*t.Source) == "" {
			source := "Local"
			t.Source = &source
		}
		out = append(out, t)
	}
	return out, nil
}

// validateLocalSource checks a local addURL input before it is queued for
// background extraction (so obvious mistakes answer 400/404 immediately).
func validateLocalSource(raw string) error {
	_, err := extract.ResolveLocalPath(raw)
	return err
}

// serveLocal streams a track that points at the server's filesystem, with the
// same Range/seek semantics as uploaded files.
func (p *streamProxy) serveLocal(w http.ResponseWriter, r *http.Request, tr model.Track) {
	path, err := extract.ResolveLocalAudio(tr.SourceURL)
	if err != nil {
		http.Error(w, "local file unavailable", http.StatusNotFound)
		return
	}
	f, err := os.Open(path)
	if err != nil {
		http.Error(w, "local file unavailable", http.StatusNotFound)
		return
	}
	defer f.Close()
	st, err := f.Stat()
	if err != nil || !st.Mode().IsRegular() {
		http.Error(w, "local file unavailable", http.StatusNotFound)
		return
	}
	if ct := localAudioContentType(path); ct != "" {
		w.Header().Set("Content-Type", ct)
	}
	w.Header().Set("Accept-Ranges", "bytes")
	w.Header().Set("Cache-Control", "no-store")
	http.ServeContent(w, r, st.Name(), st.ModTime(), f)
}

func localAudioContentType(path string) string {
	switch strings.TrimPrefix(strings.ToLower(filepath.Ext(path)), ".") {
	case "mp3", "m4b":
		return "audio/mpeg"
	case "m4a", "mp4":
		return "audio/mp4"
	case "aac":
		return "audio/aac"
	case "flac":
		return "audio/flac"
	case "wav":
		return "audio/wav"
	case "aiff", "aif", "aifc":
		return "audio/aiff"
	case "caf":
		return "audio/x-caf"
	case "opus", "ogg", "oga":
		return "audio/ogg"
	}
	return ""
}
