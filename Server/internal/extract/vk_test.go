package extract

import (
	"context"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"
)

func TestParseVKLink(t *testing.T) {
	trackCases := map[string]struct {
		owner, audio int64
		key          string
	}{
		"https://vk.com/audio-2001_456239017":            {-2001, 456239017, ""},
		"https://vk.com/audio2001_456239017_abcDEF":      {2001, 456239017, "abcDEF"},
		"https://m.vk.com/audio-2001_456239017_ab12":     {-2001, 456239017, "ab12"},
		"https://vk.ru/audio-2001_456239017?z=audio-1_2": {-2001, 456239017, ""},
		"https://vk.com/audio?z=audio_3_4":               {3, 4, ""},
		"https://vk.com/audio?z=audio-3_4_XYZ":           {-3, 4, "XYZ"},
	}
	for raw, want := range trackCases {
		u, err := url.Parse(raw)
		if err != nil {
			t.Fatal(err)
		}
		link, ok := parseVKLink(u)
		if !ok || link.isPlaylist || link.track == nil {
			t.Fatalf("%s: not parsed as track: %+v", raw, link)
		}
		if link.track.ownerID != want.owner || link.track.audioID != want.audio || link.track.accessKey != want.key {
			t.Fatalf("%s: got %+v, want %+v", raw, link.track, want)
		}
	}

	playlistCases := map[string]struct {
		owner, playlist int64
		key             string
	}{
		"https://vk.com/music/playlist/-2001_42":         {-2001, 42, ""},
		"https://vk.com/music/album/-2001_42_key12":      {-2001, 42, "key12"},
		"https://vk.com/playlist/5_6?access_key=SECRET":  {5, 6, "SECRET"},
		"https://vk.com/audio?z=audio_playlist-7_8_abcd": {-7, 8, "abcd"},
	}
	for raw, want := range playlistCases {
		u, err := url.Parse(raw)
		if err != nil {
			t.Fatal(err)
		}
		link, ok := parseVKLink(u)
		if !ok || !link.isPlaylist {
			t.Fatalf("%s: not parsed as playlist: %+v", raw, link)
		}
		if link.ownerID != want.owner || link.playlistID != want.playlist || link.playlistKey != want.key {
			t.Fatalf("%s: got %+v, want %+v", raw, link, want)
		}
	}

	for _, raw := range []string{
		"https://example.com/audio1_2",
		"https://vk.com/video-1_2",
		"https://vk.com/feed",
	} {
		u, _ := url.Parse(raw)
		if _, ok := parseVKLink(u); ok {
			t.Fatalf("%s must not be a VK music link", raw)
		}
	}
}

// vkStub redirects the native VK client at local httptest servers.
func vkStub(t *testing.T, api http.HandlerFunc) *Extractor {
	t.Helper()
	apiSrv := httptest.NewServer(api)
	t.Cleanup(apiSrv.Close)
	loginSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Query().Get("act") != "get_anonym_token" {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"type":"okay","data":{"access_token":"stub-token","expires":4102444800}}`))
	}))
	t.Cleanup(loginSrv.Close)

	e := New("", 10)
	e.VK = &vkClient{
		http:       apiSrv.Client(),
		loginSeeds: []vkLoginSeed{{loginSrv.URL, loginSrv.URL}},
		apiBases:   []string{apiSrv.URL + "/method"},
	}
	return e
}

func TestExtractVKTrack(t *testing.T) {
	e := vkStub(t, func(w http.ResponseWriter, r *http.Request) {
		if !strings.HasSuffix(r.URL.Path, "/audio.getById") {
			t.Errorf("unexpected method %s", r.URL.Path)
		}
		if got := r.URL.Query().Get("audios"); got != "-2001_456239017_key" {
			t.Errorf("audios=%q", got)
		}
		if got := r.URL.Query().Get("access_token"); got != "stub-token" {
			t.Errorf("token=%q", got)
		}
		_, _ = w.Write([]byte(`{"response":[{
			"id":456239017,"owner_id":-2001,"artist":"Исполнитель","title":"Трек",
			"duration":215,"access_key":"key",
			"url":"https://cdn.example/aa/audios/bb/index.m3u8?extra=1",
			"album":{"thumb":{"photo_300":"https://img/cover.jpg"}}
		}]}`))
	})

	res, err := e.Extract(context.Background(), "https://vk.com/audio-2001_456239017_key")
	if err != nil {
		t.Fatal(err)
	}
	if len(res.Tracks) != 1 {
		t.Fatalf("tracks: %+v", res.Tracks)
	}
	tr := res.Tracks[0]
	if tr.Title != "Трек" || tr.Artist != "Исполнитель" || tr.Source == nil || *tr.Source != "VK" {
		t.Fatalf("track: %+v", tr)
	}
	if tr.SourceURL != "https://vk.com/audio-2001_456239017_key" {
		t.Fatalf("sourceURL: %q", tr.SourceURL)
	}
	if tr.Duration == nil || *tr.Duration != 215 {
		t.Fatalf("duration: %+v", tr.Duration)
	}
	if tr.ThumbnailURL == nil || *tr.ThumbnailURL != "https://img/cover.jpg" {
		t.Fatalf("thumbnail: %+v", tr.ThumbnailURL)
	}
	stream, ok := res.Streams[tr.ID]
	if !ok || stream.URL != "https://cdn.example/audios/bb.mp3?extra=1" {
		t.Fatalf("resolved stream: %+v", res.Streams)
	}
}

func TestExtractVKPlaylist(t *testing.T) {
	e := vkStub(t, func(w http.ResponseWriter, r *http.Request) {
		if !strings.HasSuffix(r.URL.Path, "/audio.getPlaylistById") {
			t.Errorf("unexpected method %s", r.URL.Path)
		}
		q := r.URL.Query()
		if q.Get("owner_id") != "-2001" || q.Get("playlist_id") != "42" || q.Get("access_key") != "key" {
			t.Errorf("playlist params: %s", r.URL.RawQuery)
		}
		_, _ = w.Write([]byte(`{"response":{"playlist":{"title":"Мой микс","list":[
			{"id":1,"owner_id":-2001,"artist":"A","title":"One","duration":100},
			{"id":2,"owner_id":-2001,"artist":"B","title":"Two","duration":200}
		]}}}`))
	})

	res, err := e.Extract(context.Background(), "https://vk.com/music/playlist/-2001_42_key")
	if err != nil {
		t.Fatal(err)
	}
	if res.PlaylistName != "Мой микс" || len(res.Tracks) != 2 {
		t.Fatalf("playlist: %+v", res)
	}
	if res.Tracks[1].SourceURL != "https://vk.com/audio-2001_2" {
		t.Fatalf("canonical url: %q", res.Tracks[1].SourceURL)
	}
}

// Playlists may return only `audio_ids`; the access key carried there must end
// up in the canonical track link even when audio.getById omits it.
func TestExtractVKPlaylistAudioIDs(t *testing.T) {
	e := vkStub(t, func(w http.ResponseWriter, r *http.Request) {
		switch {
		case strings.HasSuffix(r.URL.Path, "/audio.getPlaylistById"):
			_, _ = w.Write([]byte(`{"response":{"playlist":{"title":"IDs","audio_ids":[{"audio_id":"-1_2_key"}]}}}`))
		case strings.HasSuffix(r.URL.Path, "/audio.getById"):
			if got := r.URL.Query().Get("audios"); got != "-1_2_key" {
				t.Errorf("audios=%q", got)
			}
			_, _ = w.Write([]byte(`{"response":[{"id":2,"owner_id":-1,"title":"Two","artist":"X","duration":10}]}`))
		default:
			t.Errorf("unexpected method %s", r.URL.Path)
		}
	})

	res, err := e.Extract(context.Background(), "https://vk.com/music/playlist/-1_2")
	if err != nil {
		t.Fatal(err)
	}
	if len(res.Tracks) != 1 || res.Tracks[0].SourceURL != "https://vk.com/audio-1_2_key" {
		t.Fatalf("audio_ids fallback key: %+v", res.Tracks)
	}
}

func TestResolveVKStream(t *testing.T) {
	e := vkStub(t, func(w http.ResponseWriter, r *http.Request) {
		_, _ = w.Write([]byte(`{"response":[{"id":7,"owner_id":11,"url":"https://cdn.example/cc/audios/dd/index.m3u8?extra=2"}]}`))
	})
	stream, err := e.ResolveStream(context.Background(), "https://vk.com/audio11_7")
	if err != nil {
		t.Fatal(err)
	}
	if stream.URL != "https://cdn.example/audios/dd.mp3?extra=2" {
		t.Fatalf("stream url: %q", stream.URL)
	}
	if stream.Headers["User-Agent"] == "" {
		t.Fatalf("missing UA header: %+v", stream.Headers)
	}
}
