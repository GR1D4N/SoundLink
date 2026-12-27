package server

import (
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/gorilla/websocket"

	"soundlink/server/internal/config"
	"soundlink/server/internal/model"
)

func (e *testEnv) dialWS(roomID, token string) (*websocket.Conn, *http.Response, error) {
	url := strings.Replace(e.srv.URL, "http", "ws", 1) + "/api/v1/rooms/" + roomID + "/ws?token=" + token
	d := websocket.Dialer{HandshakeTimeout: 5 * time.Second}
	return d.Dial(url, nil)
}

func readMsg(t *testing.T, conn *websocket.Conn, wantType string, timeout time.Duration) map[string]any {
	return readMsgWhere(t, conn, wantType, timeout, nil)
}

func readMsgWhere(t *testing.T, conn *websocket.Conn, wantType string, timeout time.Duration, accept func(map[string]any) bool) map[string]any {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for {
		left := time.Until(deadline)
		if left <= 0 {
			t.Fatalf("timeout waiting for %q", wantType)
		}
		_ = conn.SetReadDeadline(time.Now().Add(left))
		_, data, err := conn.ReadMessage()
		if err != nil {
			t.Fatalf("read while waiting for %q: %v", wantType, err)
		}
		var msg map[string]any
		if err := json.Unmarshal(data, &msg); err != nil {
			continue
		}
		if msg["type"] == wantType && (accept == nil || accept(msg)) {
			return msg
		}
	}
}

func TestWebSocketSync(t *testing.T) {
	e := newTestEnv(t)
	id, host, guest, _ := e.createRoom("Sync", true)
	_, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{
			{Title: "One", SourceURL: e.upstream.URL + "/1.mp3", Duration: ptr(30), IsDirect: true},
			{Title: "Two", SourceURL: e.upstream.URL + "/2.mp3", Duration: ptr(30), IsDirect: true},
		},
	})
	added := body["added"].([]any)
	first := added[0].(map[string]any)["id"].(string)

	// Guest connects first (no listeners -> room "asleep" for ticks).
	guestConn, resp, err := e.dialWS(id, guest)
	if err != nil {
		t.Fatalf("guest dial: %v", err)
	}
	_ = resp
	welcome := readMsg(t, guestConn, "welcome", 3*time.Second)
	if welcome["role"] != "guest" {
		t.Fatalf("role: %+v", welcome)
	}
	// Presence: host connection arrives.
	hostConn, _, err := e.dialWS(id, host)
	if err != nil {
		t.Fatal(err)
	}
	readMsg(t, hostConn, "welcome", 3*time.Second)
	// Presence may lag behind joins: wait until both connections are counted.
	for {
		presence := readMsg(t, guestConn, "presence", 3*time.Second)
		if presence["listeners"].(float64) >= 2 {
			break
		}
	}

	// Clock sync round-trip.
	hostConn.WriteJSON(map[string]any{"type": "ping", "clientTime": 12345})
	pong := readMsg(t, hostConn, "pong", 3*time.Second)
	if pong["clientTime"].(float64) != 12345 {
		t.Fatalf("pong echo: %+v", pong)
	}

	// Host plays the first track, guest must observe the same state.
	hostConn.WriteJSON(map[string]any{"type": "cmd", "ref": "r1", "name": "play", "args": map[string]any{"trackID": first}})
	ack := readMsg(t, hostConn, "ack", 3*time.Second)
	if ack["ref"] != "r1" {
		t.Fatalf("ack ref: %+v", ack)
	}
	guestState := readMsg(t, guestConn, "state", 3*time.Second)
	pb := guestState["playback"].(map[string]any)
	if pb["trackID"] != first || pb["status"] != "playing" {
		t.Fatalf("guest got state: %+v", guestState)
	}

	// Guest seeks; host sees the update (collaborative room).
	guestConn.WriteJSON(map[string]any{"type": "cmd", "ref": "r2", "name": "seek", "args": map[string]any{"position": 12.5}})
	readMsg(t, guestConn, "ack", 3*time.Second)
	hostState := readMsgWhere(t, hostConn, "state", 3*time.Second, func(m map[string]any) bool {
		pos, _ := m["playback"].(map[string]any)["position"].(float64)
		return pos >= 12.4
	})
	if pos := hostState["playback"].(map[string]any)["position"].(float64); pos > 13.5 {
		t.Fatalf("host state position too far: %+v", hostState["playback"])
	}

	// Errors reach the sender with ref + code.
	guestConn.WriteJSON(map[string]any{"type": "cmd", "ref": "r3", "name": "seek", "args": map[string]any{}})
	errMsg := readMsg(t, guestConn, "error", 3*time.Second)
	if errMsg["ref"] != "r3" || errMsg["code"] != "bad_request" {
		t.Fatalf("error shape: %+v", errMsg)
	}
	guestConn.Close()
	hostConn.Close()
}

func TestWebSocketHostOnlyRoom(t *testing.T) {
	e := newTestEnv(t)
	id, host, guest, _ := e.createRoom("Hosted", false)
	_, body := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{Title: "Lock", SourceURL: e.upstream.URL + "/x.mp3", IsDirect: true}},
	})
	_ = body

	// Wrong token cannot even upgrade.
	if _, resp, err := e.dialWS(id, "bogus"); err == nil || resp == nil || resp.StatusCode != http.StatusNotFound {
		t.Fatalf("bogus dial should 404: err=%v", err)
	}

	guestConn, _, err := e.dialWS(id, guest)
	if err != nil {
		t.Fatal(err)
	}
	defer guestConn.Close()
	readMsg(t, guestConn, "welcome", 3*time.Second)
	guestConn.WriteJSON(map[string]any{"type": "cmd", "ref": "x", "name": "next", "args": map[string]any{}})
	msg := readMsg(t, guestConn, "error", 3*time.Second)
	if msg["code"] != "forbidden" {
		t.Fatalf("expected forbidden, got %+v", msg)
	}
}

func TestWebSocketQueueBroadcast(t *testing.T) {
	e := newTestEnv(t)
	id, host, guest, _ := e.createRoom("QueueCast", true)
	guestConn, _, err := e.dialWS(id, guest)
	if err != nil {
		t.Fatal(err)
	}
	defer guestConn.Close()
	readMsg(t, guestConn, "welcome", 3*time.Second)

	// REST mutation also broadcasts over WS.
	e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{Title: "From REST", SourceURL: e.upstream.URL + "/r.mp3", IsDirect: true}},
	})
	q := readMsg(t, guestConn, "queue", 3*time.Second)
	tracks := q["tracks"].([]any)
	if len(tracks) != 1 || tracks[0].(map[string]any)["title"] != "From REST" {
		t.Fatalf("queue broadcast: %+v", q)
	}
}

func ptr(f float64) *float64 { return &f }

// A client that stops reading must be disconnected once its send buffer
// overflows: silently dropping messages would desync it forever. After the
// reconnect the welcome snapshot must carry the real queue.
func TestWebSocketSlowClientIsDisconnected(t *testing.T) {
	e := newTestEnv(t)
	id, host, guest, _ := e.createRoom("Slow", true)

	// Seed the room so every queue broadcast is large.
	seed := make([]model.Track, 0, 40)
	for i := 0; i < 40; i++ {
		seed = append(seed, model.Track{
			Title:     fmt.Sprintf("seed-%03d-%s", i, strings.Repeat("s", 2048)),
			SourceURL: fmt.Sprintf("%s/seed-%d.mp3", e.upstream.URL, i),
			IsDirect:  true,
		})
	}
	if resp, _ := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{"tracks": seed}); resp.StatusCode != http.StatusOK {
		t.Fatalf("seed add: %d", resp.StatusCode)
	}

	conn, _, err := e.dialWS(id, guest)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	readMsg(t, conn, "welcome", 5*time.Second)

	// Shrink the receive window so the server's write pump blocks quickly.
	if tcp, ok := conn.UnderlyingConn().(*net.TCPConn); ok {
		_ = tcp.SetReadBuffer(4096)
	}

	// One large queue broadcast stalls the write pump...
	burst := make([]model.Track, 0, 100)
	for i := 0; i < 100; i++ {
		burst = append(burst, model.Track{
			Title:     fmt.Sprintf("burst-%03d-%s", i, strings.Repeat("b", 8192)),
			SourceURL: fmt.Sprintf("%s/burst-%d.mp3", e.upstream.URL, i),
			IsDirect:  true,
		})
	}
	if resp, _ := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{"tracks": burst}); resp.StatusCode != http.StatusOK {
		t.Fatalf("burst add: %d", resp.StatusCode)
	}
	// ...and the following 200 state broadcasts overflow the 128-message buffer.
	for i := 0; i < 200; i++ {
		e.do("POST", "/api/v1/rooms/"+id+"/seek", host, map[string]any{"position": float64(i % 30)})
	}

	// The server must close this socket instead of dropping messages.
	_ = conn.SetReadDeadline(time.Now().Add(15 * time.Second))
	var closedErr error
	for {
		if _, _, err := conn.ReadMessage(); err != nil {
			closedErr = err
			break
		}
	}
	if ne, ok := closedErr.(net.Error); ok && ne.Timeout() {
		t.Fatal("server never closed the slow client")
	}

	// Reconnect: the welcome snapshot matches the authoritative state.
	conn2, _, err := e.dialWS(id, host)
	if err != nil {
		t.Fatal(err)
	}
	defer conn2.Close()
	welcome := readMsg(t, conn2, "welcome", 5*time.Second)
	_, state := e.do("POST", "/api/v1/rooms/"+id+"/seek", host, map[string]any{"position": 0})
	roomInfo, _ := welcome["room"].(map[string]any)
	if !reflect.DeepEqual(roomInfo["queue"], state["queue"]) {
		t.Fatalf("reconnect queue mismatch: welcome=%v state=%v", roomInfo["queue"], state["queue"])
	}
	if welcome["queueRev"] != state["queueRev"] {
		t.Fatalf("reconnect queueRev mismatch: welcome=%v state=%v", welcome["queueRev"], state["queueRev"])
	}
}

// The WS addURL command must apply the same SSRF pre-flight as the REST route.
func TestWebSocketAddURLRejectsPrivateSources(t *testing.T) {
	blocked := newTestEnvWithConfig(t, func(cfg *config.Config) {
		cfg.AllowPrivateSources = false
	})
	id, host, _, _ := blocked.createRoom("WS-SSRF", true)
	conn, _, err := blocked.dialWS(id, host)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	readMsg(t, conn, "welcome", 3*time.Second)

	if err := conn.WriteJSON(map[string]any{
		"type": "cmd", "ref": "ssrf", "name": "addURL",
		"args": map[string]any{"url": blocked.upstream.URL + "/a.mp3"},
	}); err != nil {
		t.Fatal(err)
	}
	msg := readMsg(t, conn, "error", 3*time.Second)
	if msg["ref"] != "ssrf" || msg["code"] != "bad_request" {
		t.Fatalf("private addURL: %+v", msg)
	}

	// With private sources enabled the same URL is accepted.
	allowed := newTestEnv(t)
	id2, host2, _, _ := allowed.createRoom("WS-OK", true)
	conn2, _, err := allowed.dialWS(id2, host2)
	if err != nil {
		t.Fatal(err)
	}
	defer conn2.Close()
	readMsg(t, conn2, "welcome", 3*time.Second)
	if err := conn2.WriteJSON(map[string]any{
		"type": "cmd", "ref": "ok", "name": "addURL",
		"args": map[string]any{"url": allowed.upstream.URL + "/a.mp3"},
	}); err != nil {
		t.Fatal(err)
	}
	ack := readMsg(t, conn2, "ack", 3*time.Second)
	if ack["ref"] != "ok" {
		t.Fatalf("allowed addURL: %+v", ack)
	}
}
