package server

import (
	"bytes"
	"encoding/base64"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/gorilla/websocket"

	"soundlink/server/internal/config"
	"soundlink/server/internal/model"
	"soundlink/server/internal/stream"
)

func createStream(e *testEnv, name string) (id, host, guest, share string) {
	e.t.Helper()
	resp, body := e.do("POST", "/api/v1/streams", "", map[string]any{"name": name})
	if resp.StatusCode != http.StatusCreated {
		e.t.Fatalf("create stream: %d %+v", resp.StatusCode, body)
	}
	obj, _ := body["stream"].(map[string]any)
	id, _ = obj["id"].(string)
	host, _ = body["hostToken"].(string)
	share, _ = body["shareURL"].(string)
	if i := strings.LastIndex(share, "#"); i >= 0 {
		guest = share[i+1:]
	}
	if id == "" || host == "" || guest == "" {
		e.t.Fatalf("bad stream create payload: %+v", body)
	}
	return
}

func TestStreamChatAuthAndCleanup(t *testing.T) {
	e := newTestEnv(t)
	id, host, guest, _ := createStream(e, "Ночной эфир")

	// Unknown id and bad token are indistinguishable.
	resp, _ := e.do("GET", "/api/v1/streams/aaaaaaaaaaaa", guest, nil)
	if resp.StatusCode != http.StatusNotFound {
		t.Fatalf("unknown stream: %d", resp.StatusCode)
	}

	resp, body := e.do("GET", "/api/v1/streams/"+id, guest, nil)
	if resp.StatusCode != http.StatusOK || body["role"] != "guest" || body["nick"] != "" {
		t.Fatalf("guest view: %d %+v", resp.StatusCode, body)
	}

	// Login, duplicate rejection and the broadcaster's reserved nick.
	resp, body = e.do("POST", "/api/v1/streams/"+id+"/login", guest, map[string]any{"nick": "Аня"})
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("login: %d %+v", resp.StatusCode, body)
	}
	userToken, _ := body["token"].(string)
	if userToken == "" || body["nick"] != "Аня" {
		t.Fatalf("bad login payload: %+v", body)
	}
	resp, _ = e.do("POST", "/api/v1/streams/"+id+"/login", guest, map[string]any{"nick": "аня"})
	if resp.StatusCode != http.StatusConflict {
		t.Fatalf("duplicate nick: %d", resp.StatusCode)
	}
	resp, _ = e.do("POST", "/api/v1/streams/"+id+"/login", guest, map[string]any{"nick": "Ночной эфир"})
	if resp.StatusCode != http.StatusConflict {
		t.Fatalf("streamer nick: %d", resp.StatusCode)
	}

	// A guest cannot chat; a logged-in user and the host can.
	resp, _ = e.do("POST", "/api/v1/streams/"+id+"/chat", guest, map[string]any{"text": "привет"})
	if resp.StatusCode != http.StatusForbidden {
		t.Fatalf("guest chat: %d", resp.StatusCode)
	}
	resp, body = e.do("POST", "/api/v1/streams/"+id+"/chat", userToken, map[string]any{"text": "привет"})
	if resp.StatusCode != http.StatusCreated {
		t.Fatalf("user chat: %d %+v", resp.StatusCode, body)
	}
	if msg, _ := body["message"].(map[string]any); msg["nick"] != "Аня" || msg["host"] != false {
		t.Fatalf("user message: %+v", msg)
	}
	resp, body = e.do("POST", "/api/v1/streams/"+id+"/chat", host, map[string]any{"text": "в эфире"})
	if resp.StatusCode != http.StatusCreated {
		t.Fatalf("host chat: %d %+v", resp.StatusCode, body)
	}
	hostMsg, _ := body["message"].(map[string]any)
	if hostMsg["nick"] != "Ночной эфир" || hostMsg["host"] != true {
		t.Fatalf("host message: %+v", hostMsg)
	}
	hostMsgID, _ := hostMsg["id"].(string)

	resp, body = e.do("GET", "/api/v1/streams/"+id+"/chat", guest, nil)
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("history: %d", resp.StatusCode)
	}
	if msgs, _ := body["messages"].([]any); len(msgs) != 2 {
		t.Fatalf("history size: %+v", body)
	}

	// Only the broadcaster may delete chat messages.
	resp, _ = e.do("DELETE", "/api/v1/streams/"+id+"/chat/"+hostMsgID, userToken, nil)
	if resp.StatusCode != http.StatusForbidden {
		t.Fatalf("user delete: %d", resp.StatusCode)
	}
	resp, _ = e.do("DELETE", "/api/v1/streams/"+id+"/chat/"+hostMsgID, host, nil)
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("host delete: %d", resp.StatusCode)
	}
	_, body = e.do("GET", "/api/v1/streams/"+id+"/chat", guest, nil)
	if msgs, _ := body["messages"].([]any); len(msgs) != 1 {
		t.Fatalf("history after delete: %+v", body)
	}

	// Only the host may end the stream.
	resp, _ = e.do("DELETE", "/api/v1/streams/"+id, userToken, nil)
	if resp.StatusCode != http.StatusForbidden {
		t.Fatalf("user stop: %d", resp.StatusCode)
	}
	resp, _ = e.do("DELETE", "/api/v1/streams/"+id, host, nil)
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("host stop: %d", resp.StatusCode)
	}
	resp, _ = e.do("GET", "/api/v1/streams/"+id, guest, nil)
	if resp.StatusCode != http.StatusNotFound {
		t.Fatalf("stream survived stop: %d", resp.StatusCode)
	}
}

func TestStreamLinkAndUniversalLanding(t *testing.T) {
	e := newTestEnv(t)
	id, _, _, _ := createStream(e, "Universal")
	roomID, _, _, _ := e.createRoom("Room", true)

	resp, body := e.do("GET", "/api/v1/link", "", nil)
	if resp.StatusCode != http.StatusOK || body["joinURL"] == "" {
		t.Fatalf("link: %d %+v", resp.StatusCode, body)
	}

	// A bad token on an existing stream is indistinguishable from an unknown id.
	if resp, _ := e.do("GET", "/api/v1/streams/"+id, "wrong", nil); resp.StatusCode != http.StatusNotFound {
		t.Fatalf("bad stream token: %d", resp.StatusCode)
	}

	client := &http.Client{
		CheckRedirect: func(req *http.Request, via []*http.Request) error {
			return http.ErrUseLastResponse
		},
	}
	defer client.CloseIdleConnections()
	for _, tc := range []struct{ id, want string }{
		{id, "/s/" + id},
		{roomID, "/r/" + roomID},
	} {
		resp, err := client.Get(e.srv.URL + "/j/" + tc.id)
		if err != nil {
			t.Fatal(err)
		}
		resp.Body.Close()
		if resp.StatusCode != http.StatusFound || resp.Header.Get("Location") != tc.want {
			t.Fatalf("universal %s: %d %q", tc.id, resp.StatusCode, resp.Header.Get("Location"))
		}
	}
}

func TestStreamStaleAudioIsNotReplayed(t *testing.T) {
	e := newTestEnv(t)
	id, host, guest, _ := createStream(e, "Stale")

	wsBase := "ws" + strings.TrimPrefix(e.srv.URL, "http")
	ingest, _, err := websocket.DefaultDialer.Dial(wsBase+"/api/v1/streams/"+id+"/ingest?token="+host, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer ingest.Close()

	frameA := bytes.Repeat([]byte{0xFF, 0xF1, 0x50, 0x80, 0x01, 0x3F, 0xFC, 0xAA}, 4)
	frameB := bytes.Repeat([]byte{0xFF, 0xF1, 0x50, 0x80, 0x01, 0x3F, 0xFC, 0xBB}, 4)
	if err := ingest.WriteMessage(websocket.BinaryMessage, frameA); err != nil {
		t.Fatal(err)
	}
	time.Sleep(50 * time.Millisecond)

	// While audio is flowing the listener endpoint serves the short tail.
	_, body := e.do("GET", "/api/v1/streams/"+id+"/ticket", guest, nil)
	path, _ := body["url"].(string)
	resp, err := http.Get(e.srv.URL + path)
	if err != nil {
		t.Fatal(err)
	}
	got := make([]byte, len(frameA))
	if _, err := io.ReadFull(resp.Body, got); err != nil {
		t.Fatalf("first tail: %v", err)
	}
	resp.Body.Close()
	if !bytes.Equal(got, frameA) {
		t.Fatalf("first tail mismatch: %x", got)
	}

	// No frames for a while: the endpoint must refuse to start (so the client
	// does not loop the old buffered audio) and the ticket reports no audio.
	time.Sleep(3500 * time.Millisecond)
	_, body = e.do("GET", "/api/v1/streams/"+id+"/ticket", guest, nil)
	if audio, _ := body["audio"].(bool); audio {
		t.Fatalf("ticket still reports audio after a long gap: %+v", body)
	}
	path, _ = body["url"].(string)
	resp, err = http.Get(e.srv.URL + path)
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.StatusCode != http.StatusConflict {
		t.Fatalf("stalled live status: %d", resp.StatusCode)
	}

	// New audio after the gap starts a fresh tail: the old frame must be gone.
	if err := ingest.WriteMessage(websocket.BinaryMessage, frameB); err != nil {
		t.Fatal(err)
	}
	time.Sleep(50 * time.Millisecond)
	_, body = e.do("GET", "/api/v1/streams/"+id+"/ticket", guest, nil)
	path, _ = body["url"].(string)
	resp, err = http.Get(e.srv.URL + path)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("resumed live status: %d", resp.StatusCode)
	}
	got = make([]byte, len(frameB))
	if _, err := io.ReadFull(resp.Body, got); err != nil {
		t.Fatalf("second tail: %v", err)
	}
	if !bytes.Equal(got, frameB) {
		t.Fatalf("stale audio replay: %x", got)
	}
}

func TestStreamIngestRelayAndTicket(t *testing.T) {
	e := newTestEnv(t)
	id, host, guest, _ := createStream(e, "Relay")

	// No listeners before ingest.
	resp, _ := e.do("GET", "/api/v1/streams/"+id+"/ticket", guest, nil)
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("ticket: %d", resp.StatusCode)
	}

	wsBase := "ws" + strings.TrimPrefix(e.srv.URL, "http")
	ingest, _, err := websocket.DefaultDialer.Dial(wsBase+"/api/v1/streams/"+id+"/ingest?token="+host, nil)
	if err != nil {
		t.Fatalf("ingest dial: %v", err)
	}
	defer ingest.Close()

	// The stream flips live on ingest connect.
	deadline := time.Now().Add(3 * time.Second)
	for {
		_, body := e.do("GET", "/api/v1/streams/"+id, guest, nil)
		obj, _ := body["stream"].(map[string]any)
		if live, _ := obj["live"].(bool); live {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("stream never went live: %+v", body)
		}
		time.Sleep(20 * time.Millisecond)
	}

	frame := bytes.Repeat([]byte{0xFF, 0xF1, 0x50, 0x80, 0x01, 0x3F, 0xFC}, 4)
	if err := ingest.WriteMessage(websocket.BinaryMessage, frame); err != nil {
		t.Fatalf("ingest write: %v", err)
	}
	// The listener endpoint refuses to start without recent audio.
	time.Sleep(50 * time.Millisecond)

	_, body := e.do("GET", "/api/v1/streams/"+id+"/ticket", guest, nil)
	if audio, _ := body["audio"].(bool); !audio {
		t.Fatalf("ticket reports no audio: %+v", body)
	}
	livePath, _ := body["url"].(string)
	if livePath == "" {
		t.Fatalf("bad ticket: %+v", body)
	}

	resp, err = http.Get(e.srv.URL + livePath)
	if err != nil {
		t.Fatalf("live get: %v", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("live status: %d", resp.StatusCode)
	}
	if ct := resp.Header.Get("Content-Type"); !strings.Contains(ct, "audio/aac") {
		t.Fatalf("content type: %q", ct)
	}

	got := make([]byte, len(frame))
	done := make(chan error, 1)
	go func() {
		_, err := io.ReadFull(resp.Body, got)
		done <- err
	}()
	select {
	case err := <-done:
		if err != nil {
			t.Fatalf("live read: %v", err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("listener received no audio")
	}
	if !bytes.Equal(got, frame) {
		t.Fatalf("relayed bytes differ: %x", got)
	}
}

// The `u=` capability must round-trip through AES-GCM and reject any tampering
// as well as the old plain-base64 format.
func TestHLSURISealRoundTrip(t *testing.T) {
	p := newStreamProxy(&Server{cfg: &config.Config{Secret: []byte("0123456789abcdef0123456789abcdef")}})
	uri := "https://cdn.example.com/live/seg-1.aac?token=secret"

	sealed, err := p.sealURI(uri)
	if err != nil {
		t.Fatalf("seal: %v", err)
	}
	if strings.Contains(sealed, "cdn.example.com") || strings.Contains(sealed, "seg-1") {
		t.Fatalf("sealed token leaks the upstream URI: %s", sealed)
	}
	got, err := p.openURI(sealed)
	if err != nil || got != uri {
		t.Fatalf("open: %q, %v", got, err)
	}

	// Every seal uses a fresh nonce.
	sealed2, err := p.sealURI(uri)
	if err != nil {
		t.Fatalf("seal #2: %v", err)
	}
	if sealed == sealed2 {
		t.Fatal("nonce reused between seals")
	}

	// Flipping one bit must fail authentication.
	raw, err := base64.RawURLEncoding.DecodeString(sealed)
	if err != nil {
		t.Fatal(err)
	}
	raw[len(raw)-1] ^= 0x01
	if _, err := p.openURI(base64.RawURLEncoding.EncodeToString(raw)); err == nil {
		t.Fatal("tampered token accepted")
	}

	// The legacy unauthenticated base64 format is intentionally unsupported.
	if _, err := p.openURI(base64.RawURLEncoding.EncodeToString([]byte(uri))); err == nil {
		t.Fatal("legacy base64 uri accepted")
	}
}

// A dead source is remembered briefly: the second /stream request within the
// negative-cache window must answer 502 without touching the upstream again.
func TestStreamResolveNegativeCache(t *testing.T) {
	e := newTestEnv(t)

	var hits atomic.Int64
	broken := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits.Add(1)
		http.Error(w, "gone", http.StatusNotFound)
	}))
	defer broken.Close()

	id, host, _, _ := e.createRoom("Broken", true)
	_, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{
			Title: "Dead", SourceURL: broken.URL + "/dead.mp3", IsDirect: true,
		}},
	})
	trackID := body["added"].([]any)[0].(map[string]any)["id"].(string)
	_, ticket := e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+trackID, host, nil)
	streamURL := e.srv.URL + ticket["url"].(string)

	resp, err := http.Get(streamURL)
	if err != nil {
		t.Fatal(err)
	}
	io.Copy(io.Discard, resp.Body)
	resp.Body.Close()
	// Upstream 404 is *not* forwarded: 404 is reserved for room/track lookups.
	// The client gets a classified 502 and must not treat it as a dead ticket.
	if resp.StatusCode != http.StatusBadGateway {
		t.Fatalf("dead source: got %d, want 502", resp.StatusCode)
	}
	if got := hits.Load(); got != 1 {
		t.Fatalf("upstream hits after first request: %d", got)
	}

	resp2, err := http.Get(streamURL)
	if err != nil {
		t.Fatal(err)
	}
	io.Copy(io.Discard, resp2.Body)
	resp2.Body.Close()
	if resp2.StatusCode != http.StatusBadGateway {
		t.Fatalf("negative-cache response: %d", resp2.StatusCode)
	}
	if got := hits.Load(); got != 1 {
		t.Fatalf("upstream re-fetched within the negative cache: %d hits", got)
	}
}

// AVPlayer probes the same playlist repeatedly: the micro-cache must serve the
// second request without another upstream fetch, and the body must not leak the
// origin CDN.
func TestHLSPlaylistMicroCache(t *testing.T) {
	e := newTestEnv(t)

	var fetches atomic.Int64
	mux := http.NewServeMux()
	mux.HandleFunc("/live.m3u8", func(w http.ResponseWriter, r *http.Request) {
		fetches.Add(1)
		w.Header().Set("Content-Type", "application/vnd.apple.mpegurl")
		io.WriteString(w, "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\nseg.aac\n#EXT-X-ENDLIST\n")
	})
	mux.HandleFunc("/seg.aac", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "audio/aac")
		_, _ = w.Write([]byte("audio"))
	})
	upstream := httptest.NewServer(mux)
	defer upstream.Close()

	id, host, _, _ := e.createRoom("HLSCache", true)
	_, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{
			Title: "Radio", SourceURL: upstream.URL + "/live.m3u8",
			Source: ptrStr("HLS"), IsDirect: true,
		}},
	})
	trackID := body["added"].([]any)[0].(map[string]any)["id"].(string)
	_, ticket := e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+trackID, host, nil)
	streamURL := e.srv.URL + ticket["url"].(string)

	for i := 0; i < 2; i++ {
		resp, err := http.Get(streamURL)
		if err != nil {
			t.Fatal(err)
		}
		raw, _ := io.ReadAll(resp.Body)
		resp.Body.Close()
		if resp.StatusCode != http.StatusOK {
			t.Fatalf("playlist #%d: %d", i, resp.StatusCode)
		}
		text := string(raw)
		if !strings.Contains(text, "/uri?u=") {
			t.Fatalf("playlist #%d not rewritten: %s", i, text)
		}
		if strings.Contains(text, upstream.URL) || strings.Contains(text, "seg.aac") {
			t.Fatalf("playlist #%d leaks upstream: %s", i, text)
		}
	}
	if got := fetches.Load(); got != 1 {
		t.Fatalf("playlist fetched %d times, want 1 (micro-cache)", got)
	}
}

// A freshly extracted URL can 403 for ~1–2 s (measured against YouTube). The
// proxy must probe it and only publish it once the origin serves it.
func TestStreamWaitsForYoungUpstream(t *testing.T) {
	e := newTestEnv(t)
	audio := bytes.Repeat([]byte("warm-audio-"), 64)
	var hits atomic.Int64
	up := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if hits.Add(1) <= 2 {
			http.Error(w, "young url", http.StatusForbidden)
			return
		}
		w.Header().Set("Content-Type", "audio/mpeg")
		w.Header().Set("Accept-Ranges", "bytes")
		http.ServeContent(w, r, "a.mp3", time.Time{}, bytes.NewReader(audio))
	}))
	defer up.Close()

	id, host, _, _ := e.createRoom("Young", true)
	_, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{Title: "Y", SourceURL: up.URL + "/a.mp3", IsDirect: true}},
	})
	trackID := body["added"].([]any)[0].(map[string]any)["id"].(string)
	_, ticket := e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+trackID, host, nil)

	start := time.Now()
	resp, err := http.Get(e.srv.URL + ticket["url"].(string))
	if err != nil {
		t.Fatal(err)
	}
	got, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("young URL: %d, want 200", resp.StatusCode)
	}
	if !bytes.Equal(got, audio) {
		t.Fatalf("body mismatch: %d bytes", len(got))
	}
	if elapsed := time.Since(start); elapsed < 500*time.Millisecond {
		t.Fatalf("warm-up did not wait: %s", elapsed)
	}
	if hits.Load() < 3 {
		t.Fatalf("upstream hits = %d, want at least 3", hits.Load())
	}
}

// A source that never becomes ready must yield a *classified* 503, never a
// forwarded 403 (which the client would mistake for an expired ticket).
func TestStreamClassifiesNotReady(t *testing.T) {
	e := newTestEnv(t)
	var hits atomic.Int64
	up := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits.Add(1)
		http.Error(w, "always forbidden", http.StatusForbidden)
	}))
	defer up.Close()

	id, host, _, _ := e.createRoom("NotReady", true)
	_, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{Title: "N", SourceURL: up.URL + "/a.mp3", IsDirect: true}},
	})
	trackID := body["added"].([]any)[0].(map[string]any)["id"].(string)
	_, ticket := e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+trackID, host, nil)

	resp, err := http.Get(e.srv.URL + ticket["url"].(string))
	if err != nil {
		t.Fatal(err)
	}
	raw, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if resp.StatusCode != http.StatusServiceUnavailable {
		t.Fatalf("not-ready source: %d, want 503 (body %s)", resp.StatusCode, raw)
	}
	if resp.Header.Get("Retry-After") == "" {
		t.Fatal("503 without Retry-After")
	}
	if !strings.Contains(string(raw), "upstream_not_ready") {
		t.Fatalf("body does not carry the error code: %s", raw)
	}
	if hits.Load() < int64(len(warmDelays)) {
		t.Fatalf("warm-up attempts = %d, want %d", hits.Load(), len(warmDelays))
	}
}

// A transient rejection of the warmed URL is retried on the same URL before a
// new resolution is attempted.
func TestStreamRetriesSameURL(t *testing.T) {
	e := newTestEnv(t)
	audio := bytes.Repeat([]byte("same-url-"), 64)
	var hits atomic.Int64
	up := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		// 1 = warm-up, 2 = first stream attempt (fails once), 3 = retry.
		if hits.Add(1) == 2 {
			http.Error(w, "transient", http.StatusForbidden)
			return
		}
		w.Header().Set("Content-Type", "audio/mpeg")
		w.Header().Set("Accept-Ranges", "bytes")
		http.ServeContent(w, r, "a.mp3", time.Time{}, bytes.NewReader(audio))
	}))
	defer up.Close()

	id, host, _, _ := e.createRoom("Retry", true)
	_, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{Title: "R", SourceURL: up.URL + "/a.mp3", IsDirect: true}},
	})
	trackID := body["added"].([]any)[0].(map[string]any)["id"].(string)
	_, ticket := e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+trackID, host, nil)

	start := time.Now()
	resp, err := http.Get(e.srv.URL + ticket["url"].(string))
	if err != nil {
		t.Fatal(err)
	}
	io.Copy(io.Discard, resp.Body)
	resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("retry: %d, want 200", resp.StatusCode)
	}
	if time.Since(start) < 250*time.Millisecond {
		t.Fatal("transient failure was not retried after a backoff")
	}
	if hits.Load() != 3 {
		t.Fatalf("upstream hits = %d, want 3", hits.Load())
	}
}

// yt-dlp returns HLS manifests for YouTube Live without setting Source="HLS".
// The URL itself must select the HLS rewrite path, including /uri segments.
func TestHLSDetectedByResolvedURL(t *testing.T) {
	e := newTestEnv(t)
	segment := bytes.Repeat([]byte("hls-seg-"), 32)
	mux := http.NewServeMux()
	mux.HandleFunc("/master.m3u8", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/vnd.apple.mpegurl")
		io.WriteString(w, "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\nseg.aac\n#EXT-X-ENDLIST\n")
	})
	mux.HandleFunc("/seg.aac", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "audio/aac")
		w.Write(segment)
	})
	up := httptest.NewServer(mux)
	defer up.Close()

	id, host, _, _ := e.createRoom("Live", true)
	_, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{
			Title: "Live", SourceURL: up.URL + "/master.m3u8",
			Source: ptrStr("Youtube"), IsDirect: true,
		}},
	})
	trackID := body["added"].([]any)[0].(map[string]any)["id"].(string)
	_, ticket := e.do("GET", "/api/v1/rooms/"+id+"/ticket?trackID="+trackID, host, nil)

	resp, err := http.Get(e.srv.URL + ticket["url"].(string))
	if err != nil {
		t.Fatal(err)
	}
	raw, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if resp.StatusCode != 200 || !strings.Contains(resp.Header.Get("Content-Type"), "mpegurl") {
		t.Fatalf("manifest: %d %q", resp.StatusCode, resp.Header.Get("Content-Type"))
	}
	text := string(raw)
	if !strings.Contains(text, "/uri?u=") || strings.Contains(text, "seg.aac\n") {
		t.Fatalf("playlist not rewritten: %s", text)
	}
	var segURL string
	for _, line := range strings.Split(text, "\n") {
		if strings.Contains(line, "/uri?u=") && !strings.HasPrefix(line, "#") {
			segURL = strings.TrimSpace(line)
			break
		}
	}
	if segURL == "" {
		t.Fatalf("no segment URI: %s", text)
	}
	sresp, err := http.Get(segURL)
	if err != nil {
		t.Fatal(err)
	}
	got, _ := io.ReadAll(sresp.Body)
	sresp.Body.Close()
	if !bytes.Equal(got, segment) {
		t.Fatalf("segment mismatch: %d bytes", len(got))
	}
}

func TestStreamLoginNickIsCapped(t *testing.T) {
	e := newTestEnv(t)
	id, _, guest, _ := createStream(e, "Длинный ник")
	long := strings.Repeat("ю", 25)
	resp, body := e.do("POST", "/api/v1/streams/"+id+"/login", guest, map[string]any{"nick": long})
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("login: %d %+v", resp.StatusCode, body)
	}
	claimed, _ := body["nick"].(string)
	if n := len([]rune(claimed)); n != stream.MaxNickRunes {
		t.Fatalf("nick not capped to %d runes: %q (%d)", stream.MaxNickRunes, claimed, n)
	}
	if !strings.HasPrefix(long, claimed) {
		t.Fatalf("capped nick is not a prefix of the input: %q vs %q", claimed, long)
	}
}
