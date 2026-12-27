package server

import (
	"bytes"
	"io"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/gorilla/websocket"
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
