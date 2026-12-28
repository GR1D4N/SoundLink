package server

import (
	"bytes"
	"encoding/json"
	"fmt"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/gorilla/websocket"

	"soundlink/server/internal/config"
	"soundlink/server/internal/stream"
)

func loginStream(e *testEnv, id, guest, nick string) string {
	e.t.Helper()
	resp, body := e.do("POST", "/api/v1/streams/"+id+"/login", guest, map[string]any{"nick": nick})
	if resp.StatusCode != http.StatusOK {
		e.t.Fatalf("login %s: %d %+v", nick, resp.StatusCode, body)
	}
	token, _ := body["token"].(string)
	if token == "" {
		e.t.Fatalf("login returned no token: %+v", body)
	}
	return token
}

// dialStreamChatWS opens a stream chat socket and waits for the welcome.
func dialStreamChatWS(e *testEnv, id, token string) *websocket.Conn {
	e.t.Helper()
	url := strings.Replace(e.srv.URL, "http", "ws", 1) + "/api/v1/streams/" + id + "/ws?token=" + token
	d := websocket.Dialer{HandshakeTimeout: 5 * time.Second}
	conn, _, err := d.Dial(url, nil)
	if err != nil {
		e.t.Fatalf("chat dial: %v", err)
	}
	e.t.Cleanup(func() { conn.Close() })
	readMsg(e.t, conn, "welcome", 3*time.Second)
	return conn
}

func sendChatWS(conn *websocket.Conn, text string) error {
	return conn.WriteJSON(map[string]any{"type": "chat", "text": text})
}

// drainChatWS reads frames until the socket errors (a kick close), returning
// the WS error frames seen in order plus the terminating read error.
func drainChatWS(t *testing.T, conn *websocket.Conn, timeout time.Duration) ([]map[string]any, error) {
	t.Helper()
	var errs []map[string]any
	_ = conn.SetReadDeadline(time.Now().Add(timeout))
	for {
		_, data, err := conn.ReadMessage()
		if err != nil {
			return errs, err
		}
		var m map[string]any
		if json.Unmarshal(data, &m) == nil && m["type"] == "error" {
			errs = append(errs, m)
		}
	}
}

// Plan §2.1 REST side of the frequency rule: cfg.ChatBurst quick messages
// pass silently, the next one is a polite 429 with Retry-After (seconds), and
// the fifth rejection within 15 s starts the mute (403 chat_muted).
func TestStreamChatRateLimitREST(t *testing.T) {
	e := newTestEnvWithConfig(t, func(cfg *config.Config) {
		cfg.ChatBurst = 4
		cfg.ChatMute = time.Minute
	})
	id, host, guest, _ := createStream(e, "Бёрст")
	token := loginStream(e, id, guest, "Лимитчик")

	var codes []string
	for i := 0; i < 7; i++ {
		resp, body := e.do("POST", "/api/v1/streams/"+id+"/chat", token, map[string]any{"text": fmt.Sprintf("m%d", i)})
		switch {
		case resp.StatusCode == http.StatusCreated:
			codes = append(codes, "ok")
		case resp.StatusCode == http.StatusTooManyRequests:
			if body["error"] != "rate_limited" || resp.Header.Get("Retry-After") == "" {
				t.Fatalf("429 shape: %d %+v headers=%v", resp.StatusCode, body, resp.Header)
			}
			codes = append(codes, "rate")
		case resp.StatusCode == http.StatusForbidden:
			if body["error"] != "chat_muted" || resp.Header.Get("Retry-After") == "" {
				t.Fatalf("403 shape: %d %+v", resp.StatusCode, body)
			}
			codes = append(codes, "muted")
		default:
			t.Fatalf("unexpected %d %+v", resp.StatusCode, body)
		}
	}
	if want := []string{"ok", "ok", "ok", "ok", "rate", "rate", "rate"}; strings.Join(codes, ",") != strings.Join(want, ",") {
		t.Fatalf("verdict sequence = %v, want %v", codes, want)
	}
	// A different identity (the host) is unaffected.
	if resp, _ := e.do("POST", "/api/v1/streams/"+id+"/chat", host, map[string]any{"text": "из хоста"}); resp.StatusCode != http.StatusCreated {
		t.Fatalf("host unaffected identity: %d", resp.StatusCode)
	}
}

// WS flow: rate_limited strikes are polite errors, the fifth one delivers
// chat_kicked and closes with 1008 "chat_spam" — the socket is not silently
// dropped. Reconnecting during the mute is allowed but sends answer
// chat_muted; after cfg.ChatMute the identity writes again.
func TestStreamChatKickWS(t *testing.T) {
	mute := 1500 * time.Millisecond
	e := newTestEnvWithConfig(t, func(cfg *config.Config) {
		cfg.ChatBurst = 3
		cfg.ChatMute = mute
	})
	id, _, guest, _ := createStream(e, "Кик")
	token := loginStream(e, id, guest, "Спаметти")

	conn := dialStreamChatWS(e, id, token)
	for i := 0; i < 12; i++ {
		_ = sendChatWS(conn, fmt.Sprintf("спам %d", i))
	}
	errs, readErr := drainChatWS(t, conn, 5*time.Second)
	if ne, ok := readErr.(interface{ Timeout() bool }); ok && ne.Timeout() {
		t.Fatal("kicked socket was never closed")
	}
	closeErr, ok := readErr.(*websocket.CloseError)
	if !ok || closeErr.Code != websocket.ClosePolicyViolation || closeErr.Text != "chat_spam" {
		t.Fatalf("kick close: %+v (%v)", readErr, ok)
	}
	var codes []string
	for _, m := range errs {
		codes = append(codes, m["code"].(string))
	}
	// Three burst messages produced no error frames; then four rate_limited
	// strikes, then the kick notice.
	if got := strings.Join(codes, ","); got != "rate_limited,rate_limited,rate_limited,rate_limited,chat_kicked" {
		t.Fatalf("WS error sequence: %v", codes)
	}
	kick := errs[len(errs)-1]
	if kick["message"] != "Временный бан за спам" {
		t.Fatalf("kick message: %+v", kick)
	}

	// Reconnect during the mute: the socket works, sends answer chat_muted.
	conn2 := dialStreamChatWS(e, id, token)
	if err := sendChatWS(conn2, "ну ещё"); err != nil {
		t.Fatal(err)
	}
	msg := readMsgWhere(t, conn2, "error", 3*time.Second, func(m map[string]any) bool {
		return m["code"] == "chat_muted"
	})
	if ra, _ := msg["retryAfter"].(float64); ra <= 0 || ra > float64(mute.Milliseconds()) {
		t.Fatalf("chat_muted retryAfter: %+v", msg)
	}
	// REST shares the very same mute state.
	if resp, body := e.do("POST", "/api/v1/streams/"+id+"/chat", token, map[string]any{"text": "и по REST"}); resp.StatusCode != http.StatusForbidden || body["error"] != "chat_muted" {
		t.Fatalf("REST during mute: %d %+v", resp.StatusCode, body)
	}
	// The mute wears off and the refilled bucket accepts new messages.
	time.Sleep(mute + 1200*time.Millisecond)
	if err := sendChatWS(conn2, "снова можно"); err != nil {
		t.Fatal(err)
	}
	echo := readMsgWhere(t, conn2, "chat", 3*time.Second, func(m map[string]any) bool {
		msg, _ := m["message"].(map[string]any)
		return msg != nil && msg["text"] == "снова можно"
	})
	_ = echo
}

// Size rules (plan §2.1): > cfg.ChatMaxRunes runes or > 4 KiB raw text is
// chat_too_long and never truncates silently; empty stays bad_request.
func TestStreamChatTooLong(t *testing.T) {
	e := newTestEnvWithConfig(t, func(cfg *config.Config) {
		cfg.ChatMaxRunes = 20
	})
	id, host, guest, _ := createStream(e, "Длина")
	token := loginStream(e, id, guest, "Длинный")

	// 21 runes (42 bytes): over the rune cap, under the byte cap.
	resp, body := e.do("POST", "/api/v1/streams/"+id+"/chat", token, map[string]any{"text": strings.Repeat("а", 21)})
	if resp.StatusCode != http.StatusBadRequest || body["error"] != "chat_too_long" {
		t.Fatalf("rune cap: %d %+v", resp.StatusCode, body)
	}
	// 5 KiB of ASCII: raw byte cap fires even before the rune cap matters.
	resp, body = e.do("POST", "/api/v1/streams/"+id+"/chat", token, map[string]any{"text": strings.Repeat("x", 5000)})
	if resp.StatusCode != http.StatusBadRequest || body["error"] != "chat_too_long" {
		t.Fatalf("byte cap: %d %+v", resp.StatusCode, body)
	}
	// Empty text keeps its old answer.
	resp, body = e.do("POST", "/api/v1/streams/"+id+"/chat", token, map[string]any{"text": "   "})
	if resp.StatusCode != http.StatusBadRequest || body["error"] != "bad_request" {
		t.Fatalf("empty text: %d %+v", resp.StatusCode, body)
	}
	// Nothing reached the history.
	_, hist := e.do("GET", "/api/v1/streams/"+id+"/chat", guest, nil)
	if msgs, _ := hist["messages"].([]any); len(msgs) != 0 {
		t.Fatalf("rejected messages hit the history: %+v", msgs)
	}

	// WS: chat_too_long is an error frame, the socket stays usable.
	conn := dialStreamChatWS(e, id, host)
	if err := sendChatWS(conn, strings.Repeat("ё", 21)); err != nil {
		t.Fatal(err)
	}
	readMsgWhere(t, conn, "error", 3*time.Second, func(m map[string]any) bool {
		return m["code"] == "chat_too_long"
	})
	// >4 KiB inside the 64 KiB WS read limit must also answer chat_too_long.
	if err := sendChatWS(conn, strings.Repeat("q", 4097)); err != nil {
		t.Fatal(err)
	}
	readMsgWhere(t, conn, "error", 3*time.Second, func(m map[string]any) bool {
		return m["code"] == "chat_too_long"
	})
	if err := sendChatWS(conn, "влезет"); err != nil {
		t.Fatal(err)
	}
	readMsgWhere(t, conn, "chat", 3*time.Second, nil)
}

// With no rune limit configured, a 900-rune message must land intact — the
// old silent 500-rune truncation in sanitizeChat is gone.
func TestStreamChatNoSilentTruncation(t *testing.T) {
	e := newTestEnv(t) // ChatMaxRunes = 0 here: limit disabled
	id, _, guest, _ := createStream(e, "Без trunc")
	token := loginStream(e, id, guest, "Целый")
	text := strings.Repeat("а", 900)
	resp, body := e.do("POST", "/api/v1/streams/"+id+"/chat", token, map[string]any{"text": text})
	if resp.StatusCode != http.StatusCreated {
		t.Fatalf("900-rune message: %d %+v", resp.StatusCode, body)
	}
	msg, _ := body["message"].(map[string]any)
	if got, _ := msg["text"].(string); len([]rune(got)) != 900 {
		t.Fatalf("message truncated to %d runes", len([]rune(got)))
	}
}

// Login hardening: cfg.LoginPerMin per (stream, IP) and cfg.MaxStreamUsers.
func TestStreamLoginRateAndUsersCap(t *testing.T) {
	t.Run("login rate", func(t *testing.T) {
		e := newTestEnvWithConfig(t, func(cfg *config.Config) { cfg.LoginPerMin = 2 })
		id, _, guest, _ := createStream(e, "Логин-рейт")
		for i := 0; i < 2; i++ {
			if resp, _ := e.do("POST", "/api/v1/streams/"+id+"/login", guest, map[string]any{"nick": fmt.Sprintf("ник%d", i)}); resp.StatusCode != http.StatusOK {
				t.Fatalf("login %d inside the limit", i)
			}
		}
		resp, body := e.do("POST", "/api/v1/streams/"+id+"/login", guest, map[string]any{"nick": "третий"})
		if resp.StatusCode != http.StatusTooManyRequests || body["error"] != "rate_limited" {
			t.Fatalf("login over the per-minute cap: %d %+v", resp.StatusCode, body)
		}
	})
	t.Run("users cap", func(t *testing.T) {
		e := newTestEnvWithConfig(t, func(cfg *config.Config) { cfg.MaxStreamUsers = 2 })
		id, _, guest, _ := createStream(e, "Ёмкость")
		for i := 0; i < 2; i++ {
			if resp, _ := e.do("POST", "/api/v1/streams/"+id+"/login", guest, map[string]any{"nick": fmt.Sprintf("ни%d", i)}); resp.StatusCode != http.StatusOK {
				t.Fatalf("login %d inside the cap", i)
			}
		}
		resp, body := e.do("POST", "/api/v1/streams/"+id+"/login", guest, map[string]any{"nick": "лишний"})
		if resp.StatusCode != http.StatusInsufficientStorage || body["error"] != "stream_full" {
			t.Fatalf("users cap: %d %+v", resp.StatusCode, body)
		}
	})
}

// handleLive rejects new listeners with 503 listeners_full (+ Retry-After: 10)
// once cfg.MaxLiveListeners is reached; a freed slot lets the next GET in.
func TestLiveListenersCap(t *testing.T) {
	e := newTestEnvWithConfig(t, func(cfg *config.Config) { cfg.MaxLiveListeners = 1 })
	id, host, guest, _ := createStream(e, "Толпа")

	wsBase := "ws" + strings.TrimPrefix(e.srv.URL, "http")
	ingest, _, err := websocket.DefaultDialer.Dial(wsBase+"/api/v1/streams/"+id+"/ingest?token="+host, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer ingest.Close()
	frame := strings.Repeat("audi", 64)
	if err := ingest.WriteMessage(websocket.BinaryMessage, []byte(frame)); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(3 * time.Second)
	var livePath string
	for {
		_, body := e.do("GET", "/api/v1/streams/"+id+"/ticket", guest, nil)
		if audio, _ := body["audio"].(bool); audio {
			livePath, _ = body["url"].(string)
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("audio never became ready")
		}
		time.Sleep(20 * time.Millisecond)
	}

	first, err := http.Get(e.srv.URL + livePath)
	if err != nil {
		t.Fatal(err)
	}
	defer first.Body.Close()
	if first.StatusCode != http.StatusOK {
		t.Fatalf("first listener: %d", first.StatusCode)
	}

	second, body := e.do("GET", livePath, "", nil)
	if second.StatusCode != http.StatusServiceUnavailable || body["error"] != "listeners_full" {
		t.Fatalf("second listener: %d %+v", second.StatusCode, body)
	}
	if second.Header.Get("Retry-After") != "10" {
		t.Fatalf("listeners_full Retry-After: %q", second.Header.Get("Retry-After"))
	}

	// Free the slot: the cap follows live listeners, not the test. Each probe
	// opens the stream and closes it again immediately (e.do would block on
	// ReadAll of an endless live body).
	first.Body.Close()
	deadline = time.Now().Add(3 * time.Second)
	for {
		third, err := http.Get(e.srv.URL + livePath)
		if err != nil {
			t.Fatal(err)
		}
		got := third.StatusCode
		third.Body.Close()
		if got == http.StatusOK {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("slot never freed: %d", got)
		}
		time.Sleep(20 * time.Millisecond)
	}
}

// cfg.StreamGrace replaces the old flat 15 s: after an ingest drop the stream
// survives a quick reconnect and disappears once the grace elapses.
func TestStreamGraceReconnectAndCleanup(t *testing.T) {
	e := newTestEnvWithConfig(t, func(cfg *config.Config) { cfg.StreamGrace = 400 * time.Millisecond })
	wsBase := "ws" + strings.TrimPrefix(e.srv.URL, "http")

	// (a) Reconnect inside the grace keeps the room.
	id, host, guest, _ := createStream(e, "Грейс-keep")
	ingestURL := wsBase + "/api/v1/streams/" + id + "/ingest?token=" + host
	c1, _, err := websocket.DefaultDialer.Dial(ingestURL, nil)
	if err != nil {
		t.Fatal(err)
	}
	c1.Close()
	c2, _, err := websocket.DefaultDialer.Dial(ingestURL, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer c2.Close()
	time.Sleep(900 * time.Millisecond)
	if resp, _ := e.do("GET", "/api/v1/streams/"+id, guest, nil); resp.StatusCode != http.StatusOK {
		t.Fatalf("reconnected stream was cleaned up anyway: %d", resp.StatusCode)
	}

	// (b) No reconnect: gone shortly after the grace window.
	id2, host2, guest2, _ := createStream(e, "Грейс-уход")
	c3, _, err := websocket.DefaultDialer.Dial(wsBase+"/api/v1/streams/"+id2+"/ingest?token="+host2, nil)
	if err != nil {
		t.Fatal(err)
	}
	c3.Close()
	deadline := time.Now().Add(5 * time.Second)
	for {
		resp, _ := e.do("GET", "/api/v1/streams/"+id2, guest2, nil)
		if resp.StatusCode == http.StatusNotFound {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("stream survived past the grace period")
		}
		time.Sleep(50 * time.Millisecond)
	}
}

// A chat client that stops reading must be disconnected once its send buffer
// overflows (like the room hub's closeSlow), not silently desynced. Rate
// limiting is off in this env so the REST flood focuses on the hub.
func TestStreamChatHubSlowClient(t *testing.T) {
	e := newTestEnvWithConfig(t, func(cfg *config.Config) {
		cfg.ChatBurst = 0 // policy disabled: unlimited REST sends
	})
	id, host, guest, _ := createStream(e, "Тормоз")
	viewer := dialStreamChatWS(e, id, guest) // keeps receiving while the synthetic peer stalls
	defer viewer.Close()

	st, ok := e.app.stm.Get(id)
	if !ok {
		t.Fatal("stream not found")
	}
	wired := dialStreamChatWS(e, id, guest)
	defer wired.Close()
	// Synthetic chat client with a full, never-drained buffer: production
	// broadcast must disconnect it instead of dropping frames. Runner-safe
	// by construction — no kernel TCP tuning involved.
	stalled := &chatClient{
		hub:  e.app.chatHub,
		conn: wired,
		send: make(chan chatFrame, 2),
		quit: make(chan struct{}),
		st:   st,
		role: stream.RoleGuest,
		nick: "stalled",
	}
	stalled.send <- chatFrame{typ: websocket.TextMessage, data: []byte("{}")}
	stalled.send <- chatFrame{typ: websocket.TextMessage, data: []byte("{}")}
	e.app.chatHub.register(stalled)

	e.app.chatHub.broadcast(id, map[string]any{"type": "presence", "listeners": 42})
	if !stalled.closed.Load() {
		t.Fatal("broadcast did not disconnect the saturated chat client")
	}
	if resp, body := e.do("POST", "/api/v1/streams/"+id+"/chat", host, map[string]any{"text": "сервер жив"}); resp.StatusCode != http.StatusCreated {
		t.Fatalf("hub unhealthy after slow-client close: %d %+v", resp.StatusCode, body)
	}
	// The healthy viewer still receives chat frames.
	for i := 0; i < 30; i++ {
		viewer.SetReadDeadline(time.Now().Add(2 * time.Second))
		_, data, err := viewer.ReadMessage()
		if err != nil {
			t.Fatalf("viewer lost the stream: %v", err)
		}
		if bytes.Contains(data, []byte("сервер жив")) {
			return
		}
	}
	t.Fatal("healthy client never received the post-kick message")
}
