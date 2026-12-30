package server

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/gorilla/websocket"

	"soundlink/server/internal/config"
	"soundlink/server/internal/extract"
	"soundlink/server/internal/model"
	"soundlink/server/internal/room"
)

type testEnv struct {
	t        *testing.T
	srv      *httptest.Server
	app      *Server // direct access to hubs for white-box tests
	mgr      *room.Manager
	upstream *httptest.Server
	audio    []byte
}

func newTestEnv(t *testing.T) *testEnv {
	return newTestEnvWithLocalFiles(t, true)
}

func newTestEnvWithLocalFiles(t *testing.T, allowLocal bool) *testEnv {
	return newTestEnvWithConfig(t, func(cfg *config.Config) {
		cfg.AllowLocalFiles = allowLocal
	})
}

func newTestEnvWithConfig(t *testing.T, tune func(*config.Config)) *testEnv {
	t.Helper()
	audio := make([]byte, 100_000)
	for i := range audio {
		audio[i] = byte(i * 7 % 251)
	}
	up := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if ct := r.Header.Get("X-Fail-Once"); ct == "403" {
			http.Error(w, "gone", http.StatusForbidden)
			return
		}
		w.Header().Set("Content-Type", "audio/mpeg")
		w.Header().Set("Accept-Ranges", "bytes")
		http.ServeContent(w, r, "a.mp3", time.Time{}, bytes.NewReader(audio))
	}))
	dataDir, err := os.MkdirTemp("", "sl-server-test")
	if err != nil {
		t.Fatal(err)
	}
	secret := make([]byte, 32)
	for i := range secret {
		secret[i] = byte(i)
	}
	cfg := &config.Config{
		DataDir: dataDir, Secret: secret,
		IdleTTL: time.Hour, TicketTTL: 5 * time.Minute, StreamTTL: time.Minute,
		TLSMode: config.TLSOff, CORSOrigin: "*", MaxUploadMB: 5, MaxPlaylist: 50,
		MaxTracks: 1000, AllowLocalFiles: true,
		// The test upstream is httptest (127.0.0.1); the SSRF guard would
		// otherwise reject it. Tests that check the guard opt out explicitly.
		AllowPrivateSources: true,
	}
	if tune != nil {
		tune(cfg)
	}
	mgr := room.NewManager(room.ManagerOptions{
		DataDir: dataDir, IdleTTL: cfg.IdleTTL, StreamTTL: cfg.StreamTTL,
		Secret: secret, TicketTTL: cfg.TicketTTL,
		MaxTracks: cfg.MaxTracks, MaxRooms: cfg.MaxRooms,
		// Tests are deterministic: every mutation hits the disk before the
		// handler returns (no debounce timer outliving the test).
		SaveDebounce: -1,
	})
	ex := extract.New("", cfg.MaxPlaylist) // no yt-dlp in tests
	app := New(cfg, mgr, ex)
	srv := httptest.NewServer(app.Handler())
	t.Cleanup(func() {
		srv.Close()
		up.Close()
		app.Close() // frees the guard proxy listener when it was started
		mgr.Stop()
		os.RemoveAll(dataDir)
	})
	return &testEnv{t: t, srv: srv, app: app, mgr: mgr, upstream: up, audio: audio}
}

func (e *testEnv) do(method, path, token string, body any) (*http.Response, map[string]any) {
	e.t.Helper()
	var rdr io.Reader
	if body != nil {
		raw, _ := json.Marshal(body)
		rdr = bytes.NewReader(raw)
	}
	req, err := http.NewRequest(method, e.srv.URL+path, rdr)
	if err != nil {
		e.t.Fatal(err)
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		e.t.Fatal(err)
	}
	rawBody, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	var out map[string]any
	if len(rawBody) > 0 && rawBody[0] == '{' {
		_ = json.Unmarshal(rawBody, &out)
	}
	// Restore a body for callers that stream responses.
	resp.Body = io.NopCloser(bytes.NewReader(rawBody))
	return resp, out
}

func (e *testEnv) createRoom(name string, collab bool) (roomID, host, guest, share string) {
	e.t.Helper()
	resp, body := e.do("POST", "/api/v1/rooms", "", map[string]any{"name": name, "collaborative": collab})
	if resp.StatusCode != http.StatusCreated {
		e.t.Fatalf("create: %d %+v", resp.StatusCode, body)
	}
	roomMap, _ := body["room"].(map[string]any)
	roomID, _ = roomMap["id"].(string)
	host, _ = body["hostToken"].(string)
	share, _ = body["shareURL"].(string)
	if i := strings.LastIndex(share, "#"); i >= 0 {
		guest = share[i+1:]
	}
	if roomID == "" || host == "" || guest == "" {
		e.t.Fatalf("bad create payload: %+v", body)
	}
	return
}

// ------------------------------------------------------------------ tests --

func TestInfoAndHealth(t *testing.T) {
	e := newTestEnv(t)
	resp, body := e.do("GET", "/healthz", "", nil)
	if resp.StatusCode != 200 || body["ok"] != true {
		t.Fatalf("health: %d %+v", resp.StatusCode, body)
	}
	checks, _ := body["checks"].(map[string]any)
	if checks["dataDir"] != true {
		t.Fatalf("health checks missing dataDir: %+v", body)
	}
	if _, ok := checks["ytDlp"].(bool); !ok {
		t.Fatalf("health checks missing ytDlp: %+v", body)
	}
	resp, body = e.do("GET", "/api/v1/info", "", nil)
	if resp.StatusCode != 200 || body["product"] != "soundlink-server" {
		t.Fatalf("info: %+v", body)
	}
	limits, _ := body["limits"].(map[string]any)
	if limits["maxUploadMB"] != float64(5) || limits["maxTracks"] != float64(1000) {
		t.Fatalf("info limits: %+v", body)
	}
}

func TestAuthModel(t *testing.T) {
	e := newTestEnv(t)
	id, host, guest, _ := e.createRoom("A", false)

	// Unknown room and bad token must be indistinguishable (both 404).
	if resp, _ := e.do("GET", "/api/v1/rooms/zzzzzzzzzzzz", "whatever", nil); resp.StatusCode != 404 {
		t.Fatalf("unknown room: %d", resp.StatusCode)
	}
	if resp, _ := e.do("GET", "/api/v1/rooms/"+id, "wrong-token", nil); resp.StatusCode != 404 {
		t.Fatalf("bad token: %d", resp.StatusCode)
	}
	// Valid tokens: host and guest both read; only host controls.
	if resp, body := e.do("GET", "/api/v1/rooms/"+id, host, nil); resp.StatusCode != 200 || body["role"] != "host" {
		t.Fatalf("host read: %d %+v", resp.StatusCode, body)
	}
	if resp, body := e.do("GET", "/api/v1/rooms/"+id, guest, nil); resp.StatusCode != 200 || body["role"] != "guest" {
		t.Fatalf("guest read: %d %+v", resp.StatusCode, body)
	}
	if resp, _ := e.do("POST", "/api/v1/rooms/"+id+"/play", guest, map[string]any{}); resp.StatusCode != 403 {
		t.Fatalf("guest control in host-only room: %d", resp.StatusCode)
	}
	// Collaborative rooms let guests control.
	id2, _, guest2, _ := e.createRoom("B", true)
	if resp, _ := e.do("POST", "/api/v1/rooms/"+id2+"/pause", guest2, nil); resp.StatusCode != 200 {
		t.Fatalf("guest control in collaborative room: %d", resp.StatusCode)
	}
}

func TestAddURLIsAsync(t *testing.T) {
	e := newTestEnv(t)
	id, host, _, _ := e.createRoom("Async", true)

	// addURL returns immediately with 202; parsing + queue broadcast happen in
	// the background (extraction can take tens of seconds with yt-dlp).
	resp, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/addURL", host, map[string]any{
		"url": e.upstream.URL + "/async.mp3",
	})
	if resp.StatusCode != http.StatusAccepted || body["status"] != "accepted" {
		t.Fatalf("addURL: %d %+v", resp.StatusCode, body)
	}
	deadline := time.Now().Add(5 * time.Second)
	for {
		_, roomBody := e.do("GET", "/api/v1/rooms/"+id, host, nil)
		room := roomBody["room"].(map[string]any)
		q, _ := room["queue"].([]any)
		if len(q) > 0 {
			// The idle room auto-starts playing with the first tracks.
			pb := room["playback"].(map[string]any)
			if pb["status"] != "playing" {
				t.Fatalf("idle room did not autostart: %+v", pb)
			}
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("track never appeared after async addURL")
		}
		time.Sleep(20 * time.Millisecond)
	}
}

func ptrStr(s string) *string { return &s }

func TestHLSProxyRewritesAndServesSegments(t *testing.T) {
	e := newTestEnv(t)

	segmentBytes := bytes.Repeat([]byte("AAC-segment-"), 1024)
	keyBytes := []byte("0123456789abcdef")
	mux := http.NewServeMux()
	mux.HandleFunc("/master.m3u8", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/vnd.apple.mpegurl")
		io.WriteString(w, "#EXTM3U\n"+
			"#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",URI=\"alt.m3u8\"\n"+
			"#EXT-X-STREAM-INF:BANDWIDTH=128000\n"+
			"media.m3u8\n")
	})
	media := "#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:10,\nseg1.aac\n#EXT-X-ENDLIST\n"
	mux.HandleFunc("/media.m3u8", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/vnd.apple.mpegurl")
		io.WriteString(w, media)
	})
	mux.HandleFunc("/alt.m3u8", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/vnd.apple.mpegurl")
		io.WriteString(w, media)
	})
	mux.HandleFunc("/key.bin", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/octet-stream")
		w.Write(keyBytes)
	})
	mux.HandleFunc("/seg1.aac", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "audio/aac")
		w.Write(segmentBytes)
	})
	upstream := httptest.NewServer(mux)
	defer upstream.Close()

	id, host, _, _ := e.createRoom("HLS", true)
	_, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{
			Title: "Radio", SourceURL: upstream.URL + "/master.m3u8",
			Source: ptrStr("HLS"), IsDirect: true,
		}},
	})
	trackID := body["added"].([]any)[0].(map[string]any)["id"].(string)

	_, ticket := e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+trackID, host, nil)
	streamPath := ticket["url"].(string)
	resp, err := http.Get(e.srv.URL + streamPath)
	if err != nil {
		t.Fatal(err)
	}
	master, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if resp.StatusCode != 200 || !strings.Contains(resp.Header.Get("Content-Type"), "mpegurl") {
		t.Fatalf("master: %d %q", resp.StatusCode, resp.Header.Get("Content-Type"))
	}
	masterText := string(master)
	if !strings.Contains(masterText, "/uri?u=") {
		t.Fatalf("playlist not rewritten: %s", masterText)
	}
	if strings.Contains(masterText, `URI="alt.m3u8"`) || strings.Contains(masterText, "media.m3u8\n") {
		t.Fatalf("raw relative URIs leaked: %s", masterText)
	}

	// Fetch the rewritten media playlist (first bare URI line).
	var mediaURL string
	for _, line := range strings.Split(masterText, "\n") {
		if strings.Contains(line, "/uri?u=") && !strings.HasPrefix(line, "#") {
			mediaURL = strings.TrimSpace(line)
			break
		}
	}
	if mediaURL == "" {
		t.Fatalf("no media URI in master: %s", masterText)
	}
	mresp, err := http.Get(mediaURL)
	if err != nil {
		t.Fatal(err)
	}
	mediaBody, _ := io.ReadAll(mresp.Body)
	mresp.Body.Close()
	if mresp.StatusCode != 200 {
		t.Fatalf("media playlist: %d", mresp.StatusCode)
	}
	mediaText := string(mediaBody)
	if strings.Contains(mediaText, `URI="key.bin"`) || strings.Contains(mediaText, "seg1.aac\n") {
		t.Fatalf("media URIs not rewritten: %s", mediaText)
	}

	// Segment fetch through the signed URI route.
	var segURL string
	for _, line := range strings.Split(mediaText, "\n") {
		if strings.Contains(line, "/uri?u=") && !strings.HasPrefix(line, "#") {
			segURL = strings.TrimSpace(line)
			break
		}
	}
	if segURL == "" {
		t.Fatalf("no segment URI: %s", mediaText)
	}
	sresp, err := http.Get(segURL)
	if err != nil {
		t.Fatal(err)
	}
	segBody, _ := io.ReadAll(sresp.Body)
	sresp.Body.Close()
	if !bytes.Equal(segBody, segmentBytes) {
		t.Fatalf("segment mismatch: %d bytes", len(segBody))
	}

	// Forged sub-resource ticket is rejected.
	forged := strings.Replace(segURL, "t=", "t=x", 1)
	if r, _ := http.Get(forged); r.StatusCode != http.StatusForbidden {
		t.Fatalf("forged uri ticket: %d", r.StatusCode)
	}
}

func TestPlaybackFlowAndStreamProxy(t *testing.T) {
	e := newTestEnv(t)
	id, host, guest, _ := e.createRoom("Stream", true)

	// Add a client-resolved direct track (our upstream test server).
	resp, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{Title: "Song", SourceURL: e.upstream.URL + "/a.mp3", IsDirect: true}},
	})
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("add: %d %+v", resp.StatusCode, body)
	}
	added, _ := body["added"].([]any)
	if len(added) != 1 {
		t.Fatalf("added: %+v", body)
	}
	track := added[0].(map[string]any)
	trackID := track["id"].(string)
	// Public snapshot never exposes streamURL.
	if _, ok := track["streamURL"]; ok {
		t.Fatalf("streamURL leaked in response: %+v", track)
	}

	// Play + verify playback is reported.
	if resp, body := e.do("POST", "/api/v1/rooms/"+id+"/play", guest, map[string]any{"trackID": trackID}); resp.StatusCode != 200 {
		t.Fatalf("play: %d %+v", resp.StatusCode, body)
	}

	// Ticket -> range GET via the proxy (no Authorization header on /stream).
	resp, ticket := e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+trackID, guest, nil)
	urlPath, _ := ticket["url"].(string)
	if resp.StatusCode != 200 || urlPath == "" {
		t.Fatalf("ticket: %d %+v", resp.StatusCode, ticket)
	}
	req, _ := http.NewRequest("GET", e.srv.URL+urlPath, nil)
	req.Header.Set("Range", "bytes=1000-1999")
	hresp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer hresp.Body.Close()
	if hresp.StatusCode != http.StatusPartialContent {
		t.Fatalf("expected 206, got %d", hresp.StatusCode)
	}
	if cr := hresp.Header.Get("Content-Range"); cr != fmt.Sprintf("bytes 1000-1999/%d", len(e.audio)) {
		t.Fatalf("content-range: %q", cr)
	}
	part, _ := io.ReadAll(hresp.Body)
	if !bytes.Equal(part, e.audio[1000:2000]) {
		t.Fatalf("body mismatch (len %d)", len(part))
	}

	// Forged tickets are rejected.
	bad := strings.Replace(urlPath, "t=", "t=x", 1)
	if resp, _ := http.Get(e.srv.URL + bad); resp.StatusCode != http.StatusForbidden {
		t.Fatalf("forged ticket: %d", resp.StatusCode)
	}

	// Guest from *another* room cannot even get a ticket here (404).
	idOther, _, guestOther, _ := e.createRoom("Other", true)
	_ = idOther
	if resp, _ := e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+trackID, guestOther, nil); resp.StatusCode != 404 {
		t.Fatalf("cross-room ticket: %d", resp.StatusCode)
	}
}

func TestUploadServedFromDisk(t *testing.T) {
	e := newTestEnv(t)
	id, host, _, _ := e.createRoom("Uploads", false)

	payload := bytes.Repeat([]byte("ID3fake-audio"), 4096)
	req, _ := http.NewRequest("POST", e.srv.URL+"/api/v1/rooms/"+id+"/upload?title=Локальный&duration=12", bytes.NewReader(payload))
	req.Header.Set("Content-Type", "audio/mpeg")
	req.Header.Set("Authorization", "Bearer "+host)
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	var body map[string]any
	_ = json.NewDecoder(resp.Body).Decode(&body)
	resp.Body.Close()
	if resp.StatusCode != http.StatusCreated {
		t.Fatalf("upload: %d %+v", resp.StatusCode, body)
	}
	trackID := body["track"].(map[string]any)["id"].(string)

	// Guests cannot upload in host-only rooms.
	_, guestTok := e.tokens(id, host)
	reqBad, _ := http.NewRequest("POST", e.srv.URL+"/api/v1/rooms/"+id+"/upload", bytes.NewReader(payload))
	reqBad.Header.Set("Authorization", "Bearer "+guestTok)
	if resp, _ := http.DefaultClient.Do(reqBad); resp.StatusCode != http.StatusForbidden {
		t.Fatalf("guest upload should be 403: %d", resp.StatusCode)
	}

	// Ticket + full and ranged fetch.
	_, ticket := e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+trackID, host, nil)
	urlPath := ticket["url"].(string)
	hresp, err := http.Get(e.srv.URL + urlPath)
	if err != nil {
		t.Fatal(err)
	}
	got, _ := io.ReadAll(hresp.Body)
	hresp.Body.Close()
	if !bytes.Equal(got, payload) {
		t.Fatalf("uploaded bytes mismatch: %d vs %d", len(got), len(payload))
	}
	req2, _ := http.NewRequest("GET", e.srv.URL+urlPath, nil)
	req2.Header.Set("Range", "bytes=0-9")
	hresp2, _ := http.DefaultClient.Do(req2)
	part, _ := io.ReadAll(hresp2.Body)
	hresp2.Body.Close()
	if hresp2.StatusCode != 206 || !bytes.Equal(part, payload[:10]) {
		t.Fatalf("ranged upload fetch: %d %v", hresp2.StatusCode, part)
	}
}

// tokens returns the guest token for a room via a host-authorized read plus
// the room doc (test helper).
func (e *testEnv) tokens(id, host string) (string, string) {
	e.t.Helper()
	resp, body := e.do("GET", "/api/v1/rooms/"+id, host, nil)
	if resp.StatusCode != 200 {
		e.t.Fatalf("read room: %d", resp.StatusCode)
	}
	rm := body["room"].(map[string]any)
	guest := e.guestOf(rm["id"].(string))
	return rm["id"].(string), guest
}

// guestOf reads the guest token straight from the persisted room doc.
func (e *testEnv) guestOf(id string) string {
	e.t.Helper()
	rm, ok := e.mgr.Wake(id)
	if !ok {
		e.t.Fatal("room missing")
	}
	return rm.GuestToken()
}

func TestRoomLifecycleDelete(t *testing.T) {
	e := newTestEnv(t)
	id, host, guest, _ := e.createRoom("Bye", true)
	_ = guest
	if resp, _ := e.do("DELETE", "/api/v1/rooms/"+id, guest, nil); resp.StatusCode != 403 {
		t.Fatalf("guest delete should be 403: %d", resp.StatusCode)
	}
	if resp, _ := e.do("DELETE", "/api/v1/rooms/"+id, host, nil); resp.StatusCode != 200 {
		t.Fatalf("host delete: %d", resp.StatusCode)
	}
	if resp, _ := e.do("GET", "/api/v1/rooms/"+id, host, nil); resp.StatusCode != 404 {
		t.Fatalf("deleted room readable: %d", resp.StatusCode)
	}
}

func TestRemoveTrackAndReorder(t *testing.T) {
	e := newTestEnv(t)
	id, host, _, _ := e.createRoom("Queue", true)
	_, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{
			{Title: "1", SourceURL: e.upstream.URL + "/1.mp3", IsDirect: true},
			{Title: "2", SourceURL: e.upstream.URL + "/2.mp3", IsDirect: true},
			{Title: "3", SourceURL: e.upstream.URL + "/3.mp3", IsDirect: true},
		},
	})
	added := body["added"].([]any)
	ids := make([]string, 0, 3)
	for _, a := range added {
		ids = append(ids, a.(map[string]any)["id"].(string))
	}
	// Reorder 3,1,2.
	resp, _ := e.do("POST", "/api/v1/rooms/"+id+"/queue/reorder", host, map[string]any{"queue": []string{ids[2], ids[0], ids[1]}})
	if resp.StatusCode != 200 {
		t.Fatalf("reorder: %d", resp.StatusCode)
	}
	_, roomBody := e.do("GET", "/api/v1/rooms/"+id, host, nil)
	q := roomBody["room"].(map[string]any)["queue"].([]any)
	if len(q) != 3 || q[0].(string) != ids[2] {
		t.Fatalf("queue not reordered: %+v", q)
	}
	// Remove current -> advances.
	e.do("POST", "/api/v1/rooms/"+id+"/play", host, map[string]any{"trackID": ids[2]})
	if resp, _ := e.do("DELETE", "/api/v1/rooms/"+id+"/tracks/"+ids[2], host, nil); resp.StatusCode != 200 {
		t.Fatalf("remove: %d", resp.StatusCode)
	}
	_, roomBody = e.do("GET", "/api/v1/rooms/"+id, host, nil)
	pb := roomBody["room"].(map[string]any)["playback"].(map[string]any)
	if pb["trackID"] == ids[2] {
		t.Fatalf("removed track still current: %+v", pb)
	}
}

func TestBulkRemoveAndClearQueueActions(t *testing.T) {
	e := newTestEnv(t)
	id, host, _, _ := e.createRoom("Queue", true)
	_, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{
			{Title: "1", SourceURL: e.upstream.URL + "/1.mp3", IsDirect: true},
			{Title: "2", SourceURL: e.upstream.URL + "/2.mp3", IsDirect: true},
			{Title: "3", SourceURL: e.upstream.URL + "/3.mp3", IsDirect: true},
		},
	})
	added := body["added"].([]any)
	ids := make([]string, 0, 3)
	for _, a := range added {
		ids = append(ids, a.(map[string]any)["id"].(string))
	}
	e.do("POST", "/api/v1/rooms/"+id+"/play", host, map[string]any{"trackID": ids[0]})

	// Bulk removal of two tracks, one of them the current one.
	if resp, _ := e.do("POST", "/api/v1/rooms/"+id+"/removeTracks", host, map[string]any{"trackIDs": []string{ids[0], ids[2]}}); resp.StatusCode != 200 {
		t.Fatalf("removeTracks: %d", resp.StatusCode)
	}
	_, roomBody := e.do("GET", "/api/v1/rooms/"+id, host, nil)
	room := roomBody["room"].(map[string]any)
	if len(room["queue"].([]any)) != 1 {
		t.Fatalf("queue after bulk remove: %+v", room["queue"])
	}
	if pb := room["playback"].(map[string]any); pb["trackID"] == ids[0] || pb["trackID"] == ids[2] {
		t.Fatalf("playback left on a removed track: %+v", pb)
	}
	if resp, _ := e.do("POST", "/api/v1/rooms/"+id+"/removeTracks", host, map[string]any{}); resp.StatusCode != 400 {
		t.Fatalf("removeTracks without ids: %d", resp.StatusCode)
	}

	// clearQueue empties everything and stops the transport.
	if resp, _ := e.do("POST", "/api/v1/rooms/"+id+"/clearQueue", host, map[string]any{}); resp.StatusCode != 200 {
		t.Fatalf("clearQueue: %d", resp.StatusCode)
	}
	_, roomBody = e.do("GET", "/api/v1/rooms/"+id, host, nil)
	room = roomBody["room"].(map[string]any)
	if len(room["queue"].([]any)) != 0 || len(room["tracks"].([]any)) != 0 {
		t.Fatalf("room not cleared: %+v", room)
	}
	if pb := room["playback"].(map[string]any); pb["status"] != "stopped" || (pb["trackID"] != nil && pb["trackID"] != "") {
		t.Fatalf("playback after clear: %+v", pb)
	}
}

func TestLocalFilesImportsConfigAndServesAudio(t *testing.T) {
	e := newTestEnv(t)
	dir := t.TempDir()
	payload := bytes.Repeat([]byte("LOCAL-AUDIO-"), 2048)
	song := filepath.Join(dir, "song.mp3")
	if err := os.WriteFile(song, payload, 0o600); err != nil {
		t.Fatal(err)
	}
	cfgPath := filepath.Join(dir, "mix.link")
	cfg := `{"format":"soundlink","version":1,"tracks":[
	  {"id":"l1","title":"Local Song","sourceURL":"` + song + `","source":"Local","isDirect":true}
	]}`
	if err := os.WriteFile(cfgPath, []byte(cfg), 0o600); err != nil {
		t.Fatal(err)
	}

	// SL_ALLOW_LOCAL_FILES is the only opt-in; a regular room works.
	id, host, _, _ := e.createRoom("Local", true)

	// Importing a config whose tracks point at server-local paths must succeed.
	if resp, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/addURL", host, map[string]any{"url": cfgPath}); resp.StatusCode != http.StatusAccepted {
		t.Fatalf("local config addURL: %d %+v", resp.StatusCode, body)
	}
	var trackID string
	deadline := time.Now().Add(5 * time.Second)
	for trackID == "" {
		_, roomBody := e.do("GET", "/api/v1/rooms/"+id, host, nil)
		room := roomBody["room"].(map[string]any)
		q, _ := room["queue"].([]any)
		if len(q) > 0 {
			trackID = q[0].(string)
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("local config never landed in the queue")
		}
		time.Sleep(20 * time.Millisecond)
	}

	// The proxy serves the file with Range support, just like uploads.
	_, ticket := e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+trackID, host, nil)
	urlPath := ticket["url"].(string)
	hresp, err := http.Get(e.srv.URL + urlPath)
	if err != nil {
		t.Fatal(err)
	}
	got, _ := io.ReadAll(hresp.Body)
	hresp.Body.Close()
	if hresp.StatusCode != http.StatusOK || !bytes.Equal(got, payload) {
		t.Fatalf("local file fetch: %d (%d bytes)", hresp.StatusCode, len(got))
	}
	req, _ := http.NewRequest("GET", e.srv.URL+urlPath, nil)
	req.Header.Set("Range", "bytes=10-19")
	rresp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	part, _ := io.ReadAll(rresp.Body)
	rresp.Body.Close()
	if rresp.StatusCode != http.StatusPartialContent || !bytes.Equal(part, payload[10:20]) {
		t.Fatalf("local file range: %d %q", rresp.StatusCode, part)
	}

	// Guests cannot use local paths even in a collaborative room.
	guest := e.guestOf(id)
	if resp, _ := e.do("POST", "/api/v1/rooms/"+id+"/tracks/addURL", guest, map[string]any{"url": song}); resp.StatusCode != http.StatusForbidden {
		t.Fatalf("guest local path: %d", resp.StatusCode)
	}
}

func TestLocalFilesDisabledByDefaultFlag(t *testing.T) {
	e := newTestEnvWithLocalFiles(t, false)
	dir := t.TempDir()
	song := filepath.Join(dir, "song.mp3")
	if err := os.WriteFile(song, []byte("audio"), 0o600); err != nil {
		t.Fatal(err)
	}
	id, host, _, _ := e.createRoom("NoLocal", true)
	if resp, _ := e.do("POST", "/api/v1/rooms/"+id+"/tracks/addURL", host, map[string]any{"url": song}); resp.StatusCode != http.StatusForbidden {
		t.Fatalf("local path with SL_ALLOW_LOCAL_FILES off: %d", resp.StatusCode)
	}
}

// The upstream httptest server listens on 127.0.0.1: with the SSRF guard on
// (the production default) user-supplied sources must be rejected early.
func TestPrivateSourcesRejectedWhenGuardEnabled(t *testing.T) {
	e := newTestEnvWithConfig(t, func(cfg *config.Config) {
		cfg.AllowPrivateSources = false
	})
	id, host, _, _ := e.createRoom("SSRF", true)

	resp, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{Title: "Local target", SourceURL: e.upstream.URL + "/a.mp3", IsDirect: true}},
	})
	if resp.StatusCode != http.StatusBadRequest {
		t.Fatalf("private tracks/add: %d %+v", resp.StatusCode, body)
	}
	resp, body = e.do("POST", "/api/v1/rooms/"+id+"/tracks/addURL", host, map[string]any{
		"url": e.upstream.URL + "/a.mp3",
	})
	if resp.StatusCode != http.StatusBadRequest {
		t.Fatalf("private addURL: %d %+v", resp.StatusCode, body)
	}
	// A public-looking host is still accepted (extraction runs in background).
	resp, body = e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{Title: "OK", SourceURL: "https://example.com/a.mp3", IsDirect: true}},
	})
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("public tracks/add: %d %+v", resp.StatusCode, body)
	}
}

func TestUploadRejectsNonAudio(t *testing.T) {
	e := newTestEnv(t)
	id, host, _, _ := e.createRoom("Upload415", false)

	req, _ := http.NewRequest("POST", e.srv.URL+"/api/v1/rooms/"+id+"/upload", strings.NewReader("just some text"))
	req.Header.Set("Content-Type", "text/plain")
	req.Header.Set("X-Soundlink-Filename", "notes.txt")
	req.Header.Set("Authorization", "Bearer "+host)
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	var body map[string]any
	_ = json.NewDecoder(resp.Body).Decode(&body)
	resp.Body.Close()
	if resp.StatusCode != http.StatusUnsupportedMediaType || body["error"] != "unsupported_media" {
		t.Fatalf("non-audio upload: %d %+v", resp.StatusCode, body)
	}

	// An opaque binary body with a real audio file name is accepted.
	payload := bytes.Repeat([]byte("ID3audio"), 128)
	req2, _ := http.NewRequest("POST", e.srv.URL+"/api/v1/rooms/"+id+"/upload", bytes.NewReader(payload))
	req2.Header.Set("Content-Type", "application/octet-stream")
	req2.Header.Set("X-Soundlink-Filename", "song.mp3")
	req2.Header.Set("Authorization", "Bearer "+host)
	resp2, err := http.DefaultClient.Do(req2)
	if err != nil {
		t.Fatal(err)
	}
	var body2 map[string]any
	_ = json.NewDecoder(resp2.Body).Decode(&body2)
	resp2.Body.Close()
	if resp2.StatusCode != http.StatusCreated {
		t.Fatalf("octet-stream audio upload: %d %+v", resp2.StatusCode, body2)
	}
}

func TestUploadRoomQuota(t *testing.T) {
	e := newTestEnvWithConfig(t, func(cfg *config.Config) {
		cfg.MaxRoomMediaMB = 1
	})
	id, host, _, _ := e.createRoom("Quota", false)

	payload := bytes.Repeat([]byte("Q"), 1_500_000)
	req, _ := http.NewRequest("POST", e.srv.URL+"/api/v1/rooms/"+id+"/upload", bytes.NewReader(payload))
	req.Header.Set("Content-Type", "audio/mpeg")
	req.Header.Set("Authorization", "Bearer "+host)
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	var body map[string]any
	_ = json.NewDecoder(resp.Body).Decode(&body)
	resp.Body.Close()
	if resp.StatusCode != http.StatusRequestEntityTooLarge {
		t.Fatalf("quota upload: %d %+v", resp.StatusCode, body)
	}
	// No partial temp/final file may be left behind.
	dir, err := e.mgr.EnsureMediaDir(id)
	if err != nil {
		t.Fatal(err)
	}
	if size := dirUsage(dir); size != 0 {
		t.Fatalf("rejected upload left %d bytes in the media dir", size)
	}
}

// A reconnecting broadcaster replaces the old ingest socket; the evicted
// handler must not take the new broadcast down with it.
func TestStreamIngestTakeover(t *testing.T) {
	e := newTestEnv(t)
	id, host, guest, _ := createStream(e, "Takeover")
	ingestURL := "ws" + strings.TrimPrefix(e.srv.URL, "http") + "/api/v1/streams/" + id + "/ingest?token=" + host

	streamLive := func() bool {
		_, body := e.do("GET", "/api/v1/streams/"+id, guest, nil)
		obj, _ := body["stream"].(map[string]any)
		live, _ := obj["live"].(bool)
		return live
	}
	waitLive := func(want bool) {
		t.Helper()
		deadline := time.Now().Add(3 * time.Second)
		for streamLive() != want {
			if time.Now().After(deadline) {
				t.Fatalf("stream live state never became %v", want)
			}
			time.Sleep(20 * time.Millisecond)
		}
	}

	conn1, _, err := websocket.DefaultDialer.Dial(ingestURL, nil)
	if err != nil {
		t.Fatalf("first ingest: %v", err)
	}
	defer conn1.Close()
	waitLive(true)

	conn2, _, err := websocket.DefaultDialer.Dial(ingestURL, nil)
	if err != nil {
		t.Fatalf("second ingest: %v", err)
	}
	defer conn2.Close()

	// The server closes the superseded socket.
	_ = conn1.SetReadDeadline(time.Now().Add(3 * time.Second))
	if _, _, err := conn1.ReadMessage(); err == nil {
		t.Fatal("superseded ingest socket is still open")
	}
	time.Sleep(150 * time.Millisecond)
	if !streamLive() {
		t.Fatal("superseded handler switched the new broadcast off")
	}

	frame := bytes.Repeat([]byte{0xFF, 0xF1, 0x50, 0x80, 0x01, 0x3F, 0xFC}, 4)
	if err := conn2.WriteMessage(websocket.BinaryMessage, frame); err != nil {
		t.Fatalf("new ingest write: %v", err)
	}
	deadline := time.Now().Add(3 * time.Second)
	for {
		_, body := e.do("GET", "/api/v1/streams/"+id+"/ticket", guest, nil)
		if audio, _ := body["audio"].(bool); audio {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("new publisher's audio never reached the hub: %+v", body)
		}
		time.Sleep(20 * time.Millisecond)
	}

	conn2.Close()
	waitLive(false)
}

// TestRoomTrackLimitREST covers the SL_MAX_TRACKS contract at the API edge:
// over-limit batches answer 413 room_full, the room keeps its existing tracks,
// and room creation with too many seeded tracks leaves nothing behind.
func TestRoomTrackLimitREST(t *testing.T) {
	e := newTestEnvWithConfig(t, func(cfg *config.Config) {
		cfg.MaxTracks = 3
	})
	id, host, _, _ := e.createRoom("Limit", true)

	track := func(n int) model.Track {
		return model.Track{Title: fmt.Sprintf("T%d", n), SourceURL: fmt.Sprintf("https://example.com/%d.mp3", n), IsDirect: true}
	}
	tracks := func(n int) []model.Track {
		out := make([]model.Track, 0, n)
		for i := 0; i < n; i++ {
			out = append(out, track(i))
		}
		return out
	}

	// Adding exactly the limit works.
	resp, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{"tracks": tracks(3)})
	if resp.StatusCode != http.StatusOK || len(body["added"].([]any)) != 3 {
		t.Fatalf("add 3 tracks: %d %+v", resp.StatusCode, body)
	}
	// The next batch would overflow: 413 without touching the room.
	resp, body = e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{"tracks": tracks(5)[3:]})
	if resp.StatusCode != http.StatusRequestEntityTooLarge || body["error"] != "room_full" {
		t.Fatalf("over-limit add: %d %+v", resp.StatusCode, body)
	}
	_, roomBody := e.do("GET", "/api/v1/rooms/"+id, host, nil)
	room := roomBody["room"].(map[string]any)
	if got := len(room["tracks"].([]any)); got != 3 {
		t.Fatalf("room has %d tracks after rejected add, want 3", got)
	}

	// Creating a room already above the limit is refused (no orphan room).
	resp, body = e.do("POST", "/api/v1/rooms", "", map[string]any{
		"name": "TooMany", "tracks": tracks(5)[:4],
	})
	if resp.StatusCode != http.StatusRequestEntityTooLarge || body["error"] != "room_full" {
		t.Fatalf("over-limit create: %d %+v", resp.StatusCode, body)
	}
}

// TestTicketTTL covers the stream-ticket lifetime: long tracks get a grant that
// outlives the media (duration + 2 minutes, capped at 24h), short tracks keep
// the configured default.
func TestTicketTTL(t *testing.T) {
	e := newTestEnvWithConfig(t, func(cfg *config.Config) {
		cfg.TicketTTL = 15 * time.Minute
	})
	id, host, _, _ := e.createRoom("Tickets", true)

	long := 7200.0
	resp, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{
			Title: "Long", SourceURL: e.upstream.URL + "/long.mp3",
			IsDirect: true, Duration: &long,
		}},
	})
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("add long track: %d %+v", resp.StatusCode, body)
	}
	longID := body["added"].([]any)[0].(map[string]any)["id"].(string)

	_, ticket := e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+longID, host, nil)
	expiresIn, _ := ticket["expiresIn"].(float64)
	if expiresIn <= 7200 {
		t.Fatalf("ticket for a 2h track expires too early: %v", expiresIn)
	}
	if expiresIn > 24*3600 {
		t.Fatalf("ticket exceeds the 24h cap: %v", expiresIn)
	}
	// The minted ticket is actually accepted by the stream proxy.
	sresp, err := http.Get(e.srv.URL + ticket["url"].(string))
	if err != nil {
		t.Fatal(err)
	}
	sresp.Body.Close()
	if sresp.StatusCode != http.StatusOK {
		t.Fatalf("fresh ticket rejected: %d", sresp.StatusCode)
	}

	// A short track keeps the configured default TTL.
	short := 30.0
	_, body = e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{
			Title: "Short", SourceURL: e.upstream.URL + "/short.mp3",
			IsDirect: true, Duration: &short,
		}},
	})
	shortID := body["added"].([]any)[0].(map[string]any)["id"].(string)
	_, ticket = e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+shortID, host, nil)
	if got := ticket["expiresIn"].(float64); got != 900 {
		t.Fatalf("short-track expiresIn = %v, want 900", got)
	}
}

// TestStatePayloadRevision makes sure every state frame carries the monotonic
// revision clients use to drop out-of-order updates.
func TestStatePayloadRevision(t *testing.T) {
	e := newTestEnv(t)
	id, host, _, _ := e.createRoom("Revision", true)
	_, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{Title: "R", SourceURL: e.upstream.URL + "/r.mp3", IsDirect: true}},
	})
	first, ok := body["state"].(map[string]any)["revision"].(float64)
	if !ok {
		t.Fatalf("state payload lacks revision: %+v", body["state"])
	}
	_, body = e.do("POST", "/api/v1/rooms/"+id+"/pause", host, nil)
	second, _ := body["revision"].(float64)
	if second <= first {
		t.Fatalf("revision did not advance: %v -> %v", first, second)
	}
}
