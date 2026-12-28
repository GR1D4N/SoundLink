package server

import (
	"encoding/json"
	"net/http"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/gorilla/websocket"

	"soundlink/server/internal/config"
	"soundlink/server/internal/model"
	"soundlink/server/internal/room"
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
// Overflow contract: a client whose send buffer is full must be disconnected,
// never silently message-dropped (that would desync it forever). White-box so
// it does not depend on kernel TCP window tuning (the previous socket-shrinking
// variant was flaky on hosted runners): a registered client with an undrained
// buffer is pushed through the production hub.push path; healthy clients must
// still receive the frame, and after any disconnect+reconnect the welcome
// carries the authoritative snapshot.
func TestWebSocketSlowClientIsDisconnected(t *testing.T) {
	e := newTestEnv(t)
	id, host, guest, _ := e.createRoom("Slow", true)
	rm, ok := e.mgr.Wake(id)
	if !ok {
		t.Fatal("room not awake")
	}

	live, _, err := e.dialWS(id, guest)
	if err != nil {
		t.Fatal(err)
	}
	defer live.Close()
	readMsg(t, live, "welcome", 5*time.Second)

	// Synthetic client on a real socket, write pump deliberately not running:
	// its 2-slot buffer is filled and never drained, mimicking a peer the
	// kernel can no longer absorb.
	wired, _, err := e.dialWS(id, guest)
	if err != nil {
		t.Fatal(err)
	}
	defer wired.Close()
	stalled := &client{
		hub:      e.app.hub,
		conn:     wired,
		send:     make(chan []byte, 2),
		quit:     make(chan struct{}),
		room:     rm,
		listener: &room.Listener{ID: -1},
	}
	stalled.send <- []byte("{}")
	stalled.send <- []byte("{}")
	e.app.hub.register(stalled)

	e.app.hub.push(id, map[string]any{"type": "presence", "listeners": 2})
	if !stalled.closed.Load() {
		t.Fatal("hub.push did not disconnect the saturated client")
	}
	// The healthy client still receives broadcasts afterwards.
	e.app.hub.push(id, map[string]any{"type": "presence", "listeners": 1})
	msg := readMsg(t, live, "presence", 5*time.Second)
	if msg["listeners"].(float64) != 1 {
		t.Fatalf("healthy client missed the push: %v", msg)
	}

	// Reconnect after real mutations: the welcome snapshot matches the
	// authoritative state (queueRev monotonicity survives collapsing).
	if resp, _ := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{Title: "After", SourceURL: e.upstream.URL + "/after.mp3", IsDirect: true}},
	}); resp.StatusCode != http.StatusOK {
		t.Fatalf("add: %d", resp.StatusCode)
	}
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

// ------------------------------------------------------ broadcast coalescing --

// wsFrame is a captured state/queue broadcast in receive order.
type wsFrame struct {
	kind string
	msg  map[string]any
}

func kinds(frames []wsFrame) []string {
	out := make([]string, 0, len(frames))
	for _, f := range frames {
		out = append(out, f.kind)
	}
	return out
}

// readBroadcasts collects `state`/`queue` frames until one carries revision >=
// wantRev — the coalescing timer guarantees that frame arrives. Frames at or
// below the revision floors are leftovers of pre-burst collapse windows (the
// stale snapshots clients discard anyway) and are ignored. Deliberately no
// read deadline may expire: gorilla treats a timeout as terminal for the
// connection, so tests terminate on content, never on silence.
func readBroadcasts(t *testing.T, conn *websocket.Conn, floorRev, floorQRev, wantRev float64, limit time.Duration) []wsFrame {
	t.Helper()
	deadline := time.Now().Add(limit)
	var out []wsFrame
	for {
		left := time.Until(deadline)
		if left <= 0 {
			t.Fatalf("timeout waiting for state revision >= %v, got frames %v", wantRev, kinds(out))
		}
		_ = conn.SetReadDeadline(time.Now().Add(left))
		_, data, err := conn.ReadMessage()
		if err != nil {
			t.Fatalf("reading broadcasts: %v", err)
		}
		var m map[string]any
		if json.Unmarshal(data, &m) != nil {
			continue
		}
		switch m["type"] {
		case "state":
			if rev, _ := m["revision"].(float64); rev > floorRev {
				out = append(out, wsFrame{kind: "state", msg: m})
				if rev >= wantRev {
					return out
				}
			}
		case "queue":
			if q, _ := m["queueRev"].(float64); q > floorQRev {
				out = append(out, wsFrame{kind: "queue", msg: m})
			}
		}
	}
}

// setupCoalescedRoom creates a collaborative room with BroadcastCoalesce=
// window, adds one track and pauses it (the pre-burst mutations), then joins
// as guest. With a positive window it also waits for that pre-burst window to
// close, so the burst starts on an idle hub and the returned revision floors
// only mask pre-burst frames.
func setupCoalescedRoom(t *testing.T, window time.Duration) (*testEnv, string, string, *websocket.Conn, float64, float64) {
	t.Helper()
	e := newTestEnvWithConfig(t, func(cfg *config.Config) {
		cfg.BroadcastCoalesce = window
	})
	id, host, guest, _ := e.createRoom("Coalesce", true)
	_, added := e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
		"tracks": []model.Track{{Title: "C", SourceURL: e.upstream.URL + "/c.mp3", Duration: ptr(60), IsDirect: true}},
	})
	baseQ := added["queue"].(map[string]any)["queueRev"].(float64)
	_, paused := e.do("POST", "/api/v1/rooms/"+id+"/pause", host, nil)
	baseRev := paused["revision"].(float64)

	conn, _, err := e.dialWS(id, guest)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	readMsg(t, conn, "welcome", 3*time.Second)
	if window > 0 {
		// The pre-burst window flushes while we wait; its trailing frames carry
		// exactly the floor revisions and are filtered by readBroadcasts.
		time.Sleep(window + 200*time.Millisecond)
	}
	return e, id, host, conn, baseRev, baseQ
}

// Two rapid mutations inside the collapse window must yield at most one
// immediate + one collapsed `state` frame, and the collapsed frame must carry
// the freshest snapshot: final revision, a fire-time serverTime (never older
// than the last mutation) and the last position — collapsing never drops it.
func TestWebSocketBroadcastCoalescing(t *testing.T) {
	e, id, host, conn, baseRev, baseQ := setupCoalescedRoom(t, 1500*time.Millisecond)

	e.do("POST", "/api/v1/rooms/"+id+"/seek", host, map[string]any{"position": 20.0})
	_, second := e.do("POST", "/api/v1/rooms/"+id+"/seek", host, map[string]any{"position": 21.0})
	wantRev := second["revision"].(float64)
	wantTime := second["serverTime"].(float64)

	frames := readBroadcasts(t, conn, baseRev, baseQ, wantRev, 10*time.Second)
	var states []map[string]any
	for _, f := range frames {
		if f.kind == "state" {
			states = append(states, f.msg)
		}
	}
	if len(states) < 1 || len(states) > 2 {
		t.Fatalf("two rapid mutations must collapse to <=2 state frames, got %d", len(states))
	}
	last := states[len(states)-1]
	if got := last["revision"].(float64); got != wantRev {
		t.Fatalf("coalesced state is stale: revision %v, want %v", got, wantRev)
	}
	if got := last["serverTime"].(float64); got < wantTime {
		t.Fatalf("fire-time snapshot older than the final mutation: %v < %v", got, wantTime)
	}
	if pos := last["playback"].(map[string]any)["position"].(float64); pos != 21 {
		t.Fatalf("final mutation dropped: position = %v, want 21", pos)
	}
}

// The flush must push `queue` before `state` (clients apply the new track list
// before the playhead pointing into it), and a collapsed window must carry
// every mutation that piled up.
func TestWebSocketCoalescingQueueBeforeState(t *testing.T) {
	e, id, host, conn, baseRev, baseQ := setupCoalescedRoom(t, 1500*time.Millisecond)

	add := func(title string) {
		e.do("POST", "/api/v1/rooms/"+id+"/tracks/add", host, map[string]any{
			"tracks": []model.Track{{Title: title, SourceURL: e.upstream.URL + "/" + title + ".mp3", Duration: ptr(60), IsDirect: true}},
		})
	}
	add("A") // leading edge: queue #1 goes out immediately, window opens
	add("B") // collapses into the window
	_, seek := e.do("POST", "/api/v1/rooms/"+id+"/seek", host, map[string]any{"position": 5.0})
	wantRev := seek["revision"].(float64)

	frames := readBroadcasts(t, conn, baseRev, baseQ, wantRev, 10*time.Second)
	var queues, states int
	lastQueueAt, lastStateAt := -1, -1
	for i, f := range frames {
		if f.kind == "queue" {
			queues++
			lastQueueAt = i
		} else {
			states++
			lastStateAt = i
		}
	}
	if queues < 1 || queues > 2 || states < 1 || states > 2 {
		t.Fatalf("three mutations in one window must collapse, got queues=%d states=%d order=%v", queues, states, kinds(frames))
	}
	if lastQueueAt > lastStateAt {
		t.Fatalf("collapsed queue must precede state, order=%v", kinds(frames))
	}
	// The final queue snapshot carries the whole burst (C+A+B).
	finalQueue := frames[lastQueueAt].msg
	if got := len(finalQueue["tracks"].([]any)); got != 3 {
		t.Fatalf("collapsed queue lost mutations: %d tracks, want 3", got)
	}
}

// SL_BROADCAST_COALESCE=0 disables collapsing: every mutation is delivered.
func TestWebSocketCoalesceDisabledDeliversEveryMutation(t *testing.T) {
	e, id, host, conn, baseRev, baseQ := setupCoalescedRoom(t, 0)

	_, first := e.do("POST", "/api/v1/rooms/"+id+"/seek", host, map[string]any{"position": 20.0})
	_, second := e.do("POST", "/api/v1/rooms/"+id+"/seek", host, map[string]any{"position": 21.0})
	wantRev := second["revision"].(float64)

	frames := readBroadcasts(t, conn, baseRev, baseQ, wantRev, 5*time.Second)
	var states []map[string]any
	for _, f := range frames {
		if f.kind == "state" {
			states = append(states, f.msg)
		}
	}
	if len(states) != 2 {
		t.Fatalf("coalescing off must deliver every mutation, got %d state frames", len(states))
	}
	if got := states[0]["revision"].(float64); got != first["revision"].(float64) {
		t.Fatalf("first frame revision = %v, want %v", got, first["revision"])
	}
	if p0 := states[0]["playback"].(map[string]any)["position"].(float64); p0 != 20 {
		t.Fatalf("first frame position = %v, want 20", p0)
	}
	if p1 := states[1]["playback"].(map[string]any)["position"].(float64); p1 != 21 {
		t.Fatalf("second frame position = %v, want 21", p1)
	}
}
