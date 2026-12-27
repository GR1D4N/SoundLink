package server

import (
	"encoding/json"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/gorilla/websocket"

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
