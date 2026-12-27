package room

import (
	"slices"
	"testing"
	"time"

	"soundlink/server/internal/model"
)

func floatPtr(v float64) *float64 { return &v }

func testRoom(t *testing.T) *Room {
	t.Helper()
	r := New("тест", true, Options{StreamTTL: time.Minute, DataDir: t.TempDir()})
	r.AddTracks([]model.Track{
		{Title: "A", SourceURL: "https://example.com/a.mp3", Duration: floatPtr(10), IsDirect: true},
		{Title: "B", SourceURL: "https://example.com/b.mp3", Duration: floatPtr(20), IsDirect: true},
	}, true)
	return r
}

func TestTransportBasics(t *testing.T) {
	r := testRoom(t)
	snap := r.Snapshot()
	if len(snap.Tracks) != 2 || len(snap.Queue) != 2 {
		t.Fatalf("queue not populated: %+v", snap)
	}
	if err := r.Play(snap.Queue[0], 0); err != nil {
		t.Fatal(err)
	}
	time.Sleep(20 * time.Millisecond)
	pb := r.Playback()
	if pb.Status != model.StatusPlaying || pb.Position <= 0 {
		t.Fatalf("expected advancing position, got %+v", pb)
	}
	r.Pause()
	p1 := r.Playback().Position
	time.Sleep(15 * time.Millisecond)
	if p2 := r.Playback().Position; p2 != p1 {
		t.Fatalf("paused clock advanced: %v -> %v", p1, p2)
	}
	if err := r.Seek(5); err != nil {
		t.Fatal(err)
	}
	if pb := r.Playback(); pb.Position != 5 {
		t.Fatalf("seek failed: %+v", pb)
	}
	// Clamping: seek beyond duration snaps to the end.
	if err := r.Seek(999); err != nil {
		t.Fatal(err)
	}
	if pb := r.Playback(); pb.Position != 10 {
		t.Fatalf("seek clamp failed: %+v", pb)
	}
}

func TestNextPrevAndEndOfQueue(t *testing.T) {
	r := testRoom(t)
	snap := r.Snapshot()
	_ = r.Play(snap.Queue[0], 0)
	if err := r.Next(); err != nil {
		t.Fatal(err)
	}
	if id := r.Playback().TrackID; id != snap.Queue[1] {
		t.Fatalf("next did not advance: %s", id)
	}
	// Next at the end of the queue without repeat stops (fromEnd path via tick).
	// Manual Next wraps to start (host-initiated "skip" keeps playing).
	if err := r.Next(); err != nil {
		t.Fatal(err)
	}
	if id := r.Playback().TrackID; id != snap.Queue[0] {
		t.Fatalf("manual next should wrap: %s", id)
	}
	// Previous on a fresh track goes to previous entry (wraps to restart here).
	if err := r.Previous(); err != nil {
		t.Fatal(err)
	}
}

func TestShuffleStartsRandomTrackAndKeepsQueueOrder(t *testing.T) {
	r := testRoom(t)
	r.AddTracks([]model.Track{
		{Title: "C", SourceURL: "https://example.com/c.mp3", Duration: floatPtr(30), IsDirect: true},
		{Title: "D", SourceURL: "https://example.com/d.mp3", Duration: floatPtr(40), IsDirect: true},
	}, true)
	snap := r.Snapshot()
	_ = r.Play(snap.Queue[1], 0)
	if err := r.Shuffle(""); err != nil {
		t.Fatal(err)
	}
	after := r.Snapshot()
	if !slices.Equal(after.Queue, snap.Queue) {
		t.Fatalf("shuffle changed the visible queue order: %v -> %v", snap.Queue, after.Queue)
	}
	pb := r.Playback()
	if pb.Status != model.StatusPlaying {
		t.Fatalf("shuffle did not start playback: %+v", pb)
	}
	if pb.TrackID == snap.Queue[1] {
		t.Fatalf("shuffle kept the current track instead of picking another: %s", pb.TrackID)
	}
	if !slices.Contains(snap.Queue, pb.TrackID) {
		t.Fatalf("shuffle picked a track outside the queue: %s", pb.TrackID)
	}
	// An explicit pick (the client's optimistic choice) is honoured.
	if err := r.Shuffle(snap.Queue[3]); err != nil {
		t.Fatal(err)
	}
	if id := r.Playback().TrackID; id != snap.Queue[3] {
		t.Fatalf("explicit shuffle pick ignored: got %s, want %s", id, snap.Queue[3])
	}
	if err := New("пусто", false, Options{StreamTTL: time.Minute, DataDir: t.TempDir()}).Shuffle(""); err != ErrQueueEmpty {
		t.Fatalf("empty queue shuffle: %v", err)
	}
}

func TestTickAdvancesAndRepeatLoops(t *testing.T) {
	r := testRoom(t)
	r.AddListener(&Listener{ID: 1}) // ticks only run for rooms with listeners
	snap := r.Snapshot()
	if err := r.Play(snap.Queue[0], 0); err != nil {
		t.Fatal(err)
	}
	if err := r.Seek(9.9); err != nil {
		t.Fatal(err)
	}
	r.Tick(time.Now().Add(time.Second))
	if id := r.Playback().TrackID; id != snap.Queue[1] {
		t.Fatalf("tick did not advance at end: %s", id)
	}
	// Repeat loops the current track instead of advancing.
	r.SetRepeat(true)
	if err := r.Seek(19.9); err != nil {
		t.Fatal(err)
	}
	r.Tick(time.Now().Add(time.Second))
	pb := r.Playback()
	if pb.TrackID != snap.Queue[1] || pb.Position > 1 {
		t.Fatalf("repeat did not loop: %+v", pb)
	}
	// End of queue stops.
	r.SetRepeat(false)
	if err := r.Seek(19.9); err != nil {
		t.Fatal(err)
	}
	r.Tick(time.Now().Add(time.Second))
	if pb := r.Playback(); pb.Status != model.StatusStopped {
		t.Fatalf("expected stop at end of queue: %+v", pb)
	}
}

func TestFreezeAndSleep(t *testing.T) {
	r := testRoom(t)
	_ = r.Play("", 0)
	l := &Listener{ID: 1}
	r.AddListener(l)
	r.Seek(4)
	time.Sleep(20 * time.Millisecond)
	r.RemoveListener(l)
	p1 := r.Playback().Position
	time.Sleep(30 * time.Millisecond)
	if p2 := r.Playback().Position; p2 != p1 {
		t.Fatalf("frozen clock advanced: %v -> %v", p1, p2)
	}
	if !r.MarkSleepIfIdle(0) {
		t.Fatal("expected room to fall asleep")
	}
	// Waking continues from the frozen position.
	l2 := &Listener{ID: 2}
	r.AddListener(l2)
	time.Sleep(20 * time.Millisecond)
	if p := r.Playback().Position; p <= p1 {
		t.Fatalf("woken clock did not advance: %v <= %v", p, p1)
	}
}

func TestPermissions(t *testing.T) {
	open := testRoom(t)
	if !open.CanControl(RoleGuest) {
		t.Fatal("collaborative room must let guests control")
	}
	if open.CanControl(RoleNone) {
		t.Fatal("anonymous must not control")
	}
	open.SetCollaborative(false)
	if open.CanControl(RoleGuest) {
		t.Fatal("host-only room must reject guests")
	}
	if !open.CanControl(RoleHost) {
		t.Fatal("host always controls")
	}
}

func TestAuthorizeAndTokens(t *testing.T) {
	r := testRoom(t)
	if got := r.Authorize(r.HostToken()); got != RoleHost {
		t.Fatalf("host token rejected: %v", got)
	}
	if got := r.Authorize(r.GuestToken()); got != RoleGuest {
		t.Fatalf("guest token rejected: %v", got)
	}
	if got := r.Authorize("wrong"); got != RoleNone {
		t.Fatalf("bad token accepted: %v", got)
	}
	if r.ID() == "" || len(r.ID()) != 12 || len(r.HostToken()) < 24 {
		t.Fatal("token/id entropy shape changed")
	}
}

func TestRemoveTrackAdvances(t *testing.T) {
	r := testRoom(t)
	snap := r.Snapshot()
	_ = r.Play(snap.Queue[0], 0)
	if err := r.RemoveTrack(snap.Queue[0]); err != nil {
		t.Fatal(err)
	}
	if id := r.Playback().TrackID; id == snap.Queue[0] {
		t.Fatal("current track not advanced after removal")
	}
	rest := r.Snapshot()
	if len(rest.Tracks) != 1 || len(rest.Queue) != 1 || rest.Queue[0] != snap.Queue[1] {
		t.Fatalf("queue not pruned: %+v", rest)
	}
}

func TestAddTracksDedup(t *testing.T) {
	r := testRoom(t)
	added := r.AddTracks([]model.Track{
		{Title: "A again", SourceURL: "https://EXAMPLE.com/a.mp3"},
		{Title: "C", SourceURL: "https://example.com/c.mp3"},
	}, true)
	if len(added) != 1 || added[0].Title != "C" {
		t.Fatalf("dedup failed: %+v", added)
	}
}
