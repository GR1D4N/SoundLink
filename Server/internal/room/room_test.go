package room

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"soundlink/server/internal/model"
)

func floatPtr(v float64) *float64 { return &v }

func testManager(t *testing.T, dir string, tune func(*ManagerOptions)) *Manager {
	t.Helper()
	opts := ManagerOptions{
		DataDir:   dir,
		IdleTTL:   time.Hour,
		StreamTTL: time.Minute,
		Secret:    []byte("test-secret-key-0123456789abcdef"),
		TicketTTL: time.Minute,
	}
	if tune != nil {
		tune(&opts)
	}
	m := NewManager(opts)
	t.Cleanup(m.Stop)
	return m
}

func directTrack(title, url string, duration float64) model.Track {
	return model.Track{Title: title, SourceURL: url, Duration: floatPtr(duration), IsDirect: true}
}

func testRoom(t *testing.T) *Room {
	t.Helper()
	r := New("тест", true, Options{StreamTTL: time.Minute, DataDir: t.TempDir()})
	r.AddTracks([]model.Track{
		{Title: "A", SourceURL: "https://example.com/a.mp3", Duration: floatPtr(10), IsDirect: true},
		{Title: "B", SourceURL: "https://example.com/b.mp3", Duration: floatPtr(20), IsDirect: true},
	})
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
	})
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
	// The permutation covers the queue exactly once and starts with the pick.
	if len(pb.ShuffleOrder) != len(snap.Queue) {
		t.Fatalf("shuffle order = %v, want a permutation of the queue %v", pb.ShuffleOrder, snap.Queue)
	}
	if pb.ShuffleOrder[0] != pb.TrackID {
		t.Fatalf("shuffle order starts with %s, playback is %s", pb.ShuffleOrder[0], pb.TrackID)
	}
	perm := append([]string{}, pb.ShuffleOrder...)
	slices.Sort(perm)
	sortedQueue := append([]string{}, snap.Queue...)
	slices.Sort(sortedQueue)
	if !slices.Equal(perm, sortedQueue) {
		t.Fatalf("shuffle order is not a permutation of the queue: %v vs %v", pb.ShuffleOrder, snap.Queue)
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

// Shuffle must drive Next/Previous/end-of-track, not just the first pick: the
// whole queue plays in the randomized sequence while the visible order stays.
func TestShuffleOrderDrivesNextAndPrevious(t *testing.T) {
	r := testRoom(t)
	r.AddTracks([]model.Track{
		{Title: "A", SourceURL: "https://example.com/a.mp3", Duration: floatPtr(10), IsDirect: true},
		{Title: "B", SourceURL: "https://example.com/b.mp3", Duration: floatPtr(10), IsDirect: true},
		{Title: "C", SourceURL: "https://example.com/c.mp3", Duration: floatPtr(20), IsDirect: true},
		{Title: "D", SourceURL: "https://example.com/d.mp3", Duration: floatPtr(30), IsDirect: true},
	})
	r.AddListener(&Listener{ID: 1})
	snap := r.Snapshot()
	if err := r.Shuffle(""); err != nil {
		t.Fatal(err)
	}
	order := r.Playback().ShuffleOrder

	if err := r.Next(); err != nil {
		t.Fatal(err)
	}
	if got := r.Playback().TrackID; got != order[1] {
		t.Fatalf("next in shuffle = %s, want %s", got, order[1])
	}
	if !slices.Equal(r.Snapshot().Queue, snap.Queue) {
		t.Fatalf("next changed the visible queue: %v -> %v", snap.Queue, r.Snapshot().Queue)
	}
	if err := r.Previous(); err != nil {
		t.Fatal(err)
	}
	if got := r.Playback().TrackID; got != order[0] {
		t.Fatalf("previous in shuffle = %s, want %s", got, order[0])
	}
	// End-of-track tick advances along the same permutation.
	current, _ := r.TrackByID(order[0])
	dur := 10.0
	if current.Duration != nil {
		dur = *current.Duration
	}
	r.Tick(time.Now().Add(time.Duration(dur+1) * time.Second))
	if got := r.Playback().TrackID; got != order[1] {
		t.Fatalf("tick after shuffle started = %s, want %s", got, order[1])
	}
	// Manually playing a row restores the visible list order.
	if err := r.Play(snap.Queue[2], 0); err != nil {
		t.Fatal(err)
	}
	if order := r.Playback().ShuffleOrder; len(order) != 0 {
		t.Fatalf("explicit play kept the shuffle order: %v", order)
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

func TestRemoveTracksBulkAdvances(t *testing.T) {
	r := testRoom(t)
	r.AddTracks([]model.Track{{Title: "D", SourceURL: "https://example.com/d.mp3"}})
	snap := r.Snapshot()
	if len(snap.Queue) != 3 {
		t.Fatalf("expected 3 queued tracks, got %d", len(snap.Queue))
	}
	_ = r.Play(snap.Queue[0], 0)
	// Removing the current track plus one more advances onto a survivor.
	ids := []string{snap.Queue[0], snap.Queue[2]}
	if err := r.RemoveTracks(ids); err != nil {
		t.Fatal(err)
	}
	after := r.Snapshot()
	if len(after.Tracks) != 1 || len(after.Queue) != 1 {
		t.Fatalf("bulk removal left %+v", after)
	}
	removed := map[string]bool{ids[0]: true, ids[1]: true}
	for _, q := range after.Queue {
		if removed[q] {
			t.Fatalf("queue still contains removed track %s", q)
		}
	}
	if removed[after.Playback.TrackID] {
		t.Fatalf("playback still on a removed track: %s", after.Playback.TrackID)
	}
	if err := r.RemoveTracks([]string{"ffffffffffff"}); err != ErrTrackUnknown {
		t.Fatalf("unknown ids must report ErrTrackUnknown, got %v", err)
	}
}

func TestClearQueueStopsAndEmpties(t *testing.T) {
	r := testRoom(t)
	snap := r.Snapshot()
	_ = r.Play(snap.Queue[0], 3)
	rev0 := r.QueueRev()
	r.ClearQueue()
	after := r.Snapshot()
	if len(after.Tracks) != 0 || len(after.Queue) != 0 {
		t.Fatalf("clear queue left %+v", after)
	}
	pb := r.Playback()
	if pb.Status != model.StatusStopped || pb.TrackID != "" {
		t.Fatalf("playback not stopped: %+v", pb)
	}
	if r.QueueRev() <= rev0 {
		t.Fatal("queue revision must advance on clear")
	}
	// Clearing an empty room is a no-op that must not panic.
	r.ClearQueue()
}

func TestAddTracksDedup(t *testing.T) {
	r := testRoom(t)
	added := r.AddTracks([]model.Track{
		{Title: "A again", SourceURL: "https://EXAMPLE.com/a.mp3"},
		{Title: "C", SourceURL: "https://example.com/c.mp3"},
	})
	if len(added) != 1 || added[0].Title != "C" {
		t.Fatalf("dedup failed: %+v", added)
	}
}

// TestConcurrentMutationsPersistConsistently reproduces the historical race:
// many goroutines mutate a room (which used to write path+".tmp" directly)
// while others flush. The final file must parse, reflect every added track and
// leave no temp files behind.
func TestConcurrentMutationsPersistConsistently(t *testing.T) {
	const (
		rounds     = 5
		goroutines = 100
		seedTracks = 3
	)
	for round := 0; round < rounds; round++ {
		dir := t.TempDir()
		m := testManager(t, dir, func(o *ManagerOptions) {
			o.SaveDebounce = 5 * time.Millisecond
		})
		r, err := m.Create("stress", true)
		if err != nil {
			t.Fatal(err)
		}
		seed := make([]model.Track, 0, seedTracks)
		for i := 0; i < seedTracks; i++ {
			seed = append(seed, directTrack(fmt.Sprintf("seed-%d", i), fmt.Sprintf("https://example.com/seed-%d-%d.mp3", round, i), 10))
		}
		r.AddTracks(seed)

		var added int64
		var addMu sync.Mutex
		var wg sync.WaitGroup
		for i := 0; i < goroutines; i++ {
			wg.Add(1)
			go func(i int) {
				defer wg.Done()
				switch i % 8 {
				case 0:
					_ = r.Play("", 0)
				case 1:
					r.Pause()
				case 2:
					_ = r.Seek(float64(i))
				case 3:
					got := r.AddTracks([]model.Track{
						directTrack(fmt.Sprintf("t-%d", i), fmt.Sprintf("https://example.com/round-%d-%d.mp3", round, i), 5),
					})
					addMu.Lock()
					added += int64(len(got))
					addMu.Unlock()
				case 4:
					_ = r.Next()
				case 5:
					m.Flush(r)
				case 6:
					_ = r.Resume()
				case 7:
					r.Stop()
				}
			}(i)
		}
		wg.Wait()

		// Give the debounce timers time to fire, then verify the on-disk
		// version (no explicit Flush from here on).
		time.Sleep(50 * time.Millisecond)
		waitForNoTempFiles(t, dir)
		doc := readRoomDoc(t, m.roomPath(r.ID()))
		want := seedTracks + int(added)
		if len(doc.Room.Tracks) != want {
			t.Fatalf("round %d: persisted %d tracks, want %d", round, len(doc.Room.Tracks), want)
		}
		if len(doc.Room.Queue) != want {
			t.Fatalf("round %d: persisted %d queue entries, want %d", round, len(doc.Room.Queue), want)
		}

		// Shutdown must flush the final state as well.
		m.Stop()
		doc = readRoomDoc(t, m.roomPath(r.ID()))
		if len(doc.Room.Tracks) != want {
			t.Fatalf("round %d: after Stop %d tracks, want %d", round, len(doc.Room.Tracks), want)
		}
		if leftovers := tempFiles(t, dir); len(leftovers) != 0 {
			t.Fatalf("round %d: temp files left behind: %v", round, leftovers)
		}
	}
}

func waitForNoTempFiles(t *testing.T, dir string) {
	t.Helper()
	deadline := time.Now().Add(2 * time.Second)
	for {
		if len(tempFiles(t, dir)) == 0 {
			return
		}
		if time.Now().After(deadline) {
			t.Fatalf("temp files never disappeared: %v", tempFiles(t, dir))
		}
		time.Sleep(5 * time.Millisecond)
	}
}

func tempFiles(t *testing.T, dir string) []string {
	t.Helper()
	var out []string
	err := filepath.WalkDir(dir, func(path string, d os.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if !d.IsDir() && strings.HasSuffix(d.Name(), ".tmp") {
			out = append(out, path)
		}
		return nil
	})
	if err != nil && !os.IsNotExist(err) {
		t.Fatal(err)
	}
	return out
}

func readRoomDoc(t *testing.T, path string) *doc {
	t.Helper()
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read room file: %v", err)
	}
	var d doc
	if err := json.Unmarshal(raw, &d); err != nil {
		t.Fatalf("parse room file: %v", err)
	}
	return &d
}

// TestHooksRunOutsideLockInOrder proves the broadcast hooks are synchronous and
// invoked after r.mu is released: the callback may call Snapshot (RLock), which
// would deadlock if the room still held the write lock. AddTracks must emit the
// queue notification before the state one, exactly once each.
func TestHooksRunOutsideLockInOrder(t *testing.T) {
	r := New("hooks", true, Options{StreamTTL: time.Minute, DataDir: t.TempDir()})
	var mu sync.Mutex
	var events []string
	r.onQueue = func() {
		_ = r.Snapshot() // deadlocks under r.mu
		mu.Lock()
		events = append(events, "queue")
		mu.Unlock()
	}
	r.onState = func() {
		_ = r.Snapshot()
		mu.Lock()
		events = append(events, "state")
		mu.Unlock()
	}

	if added := r.AddTracks([]model.Track{directTrack("A", "https://example.com/a.mp3", 10)}); len(added) != 1 {
		t.Fatalf("add failed: %+v", added)
	}
	r.Play("", 0)
	r.Pause()
	r.Seek(3)
	r.SetRepeat(true)
	r.Stop()

	mu.Lock()
	defer mu.Unlock()
	want := []string{"queue", "state", "state", "state", "state", "state", "state"}
	if !slices.Equal(events, want) {
		t.Fatalf("hook order/duplication: got %v, want %v", events, want)
	}
}

// TestAddTracksHonorsMaxTracks checks the hard room-level cap: the queue never
// grows past MaxTracks and the excess is dropped, not buffered.
func TestAddTracksHonorsMaxTracks(t *testing.T) {
	r := New("limit", true, Options{StreamTTL: time.Minute, DataDir: t.TempDir(), MaxTracks: 3})
	tracks := make([]model.Track, 0, 5)
	for i := 0; i < 5; i++ {
		tracks = append(tracks, directTrack(fmt.Sprintf("T%d", i), fmt.Sprintf("https://example.com/%d.mp3", i), 5))
	}
	added := r.AddTracks(tracks)
	if len(added) != 3 {
		t.Fatalf("added %d tracks, want 3", len(added))
	}
	snap := r.Snapshot()
	if len(snap.Tracks) != 3 || len(snap.Queue) != 3 {
		t.Fatalf("room exceeds limit: %d tracks, %d queue", len(snap.Tracks), len(snap.Queue))
	}
	// A second batch is rejected outright.
	if more := r.AddTracks([]model.Track{directTrack("X", "https://example.com/x.mp3", 1)}); len(more) != 0 {
		t.Fatalf("limit not enforced on later adds: %+v", more)
	}
}

// TestManualNextWrapsAndTickStops pins the transport edge behavior: a manual
// Next wraps to the first track, the end-of-track tick stops and clears the
// dangling TrackID, and adding tracks to such a stopped room restarts it.
func TestManualNextWrapsAndTickStops(t *testing.T) {
	r := testRoom(t)
	r.AddListener(&Listener{ID: 1})
	snap := r.Snapshot()
	last := len(snap.Queue) - 1

	if err := r.Play(snap.Queue[last], 0); err != nil {
		t.Fatal(err)
	}
	if err := r.Next(); err != nil {
		t.Fatal(err)
	}
	if pb := r.Playback(); pb.TrackID != snap.Queue[0] || pb.Status != model.StatusPlaying {
		t.Fatalf("manual Next should wrap to the first track: %+v", pb)
	}

	if err := r.Play(snap.Queue[last], 0); err != nil {
		t.Fatal(err)
	}
	if err := r.Seek(19.8); err != nil {
		t.Fatal(err)
	}
	r.Tick(time.Now().Add(time.Second))
	pb := r.Playback()
	if pb.Status != model.StatusStopped || pb.TrackID != "" {
		t.Fatalf("tick at end of queue must stop and clear TrackID: %+v", pb)
	}

	// A stopped room with no current track starts the first queue entry again.
	r.AddTracks([]model.Track{directTrack("C", "https://example.com/c.mp3", 30)})
	if pb := r.Playback(); pb.Status != model.StatusPlaying || pb.TrackID != snap.Queue[0] {
		t.Fatalf("stopped room did not autostart after adding tracks: %+v", pb)
	}
}

// TestEvictionCandidateRequiresSleep guards the LRU filter used by the manager.
func TestEvictionCandidateRequiresSleep(t *testing.T) {
	r := testRoom(t)
	if r.EvictionCandidate(0) {
		t.Fatal("fresh room must not be an eviction candidate")
	}
	if !r.MarkSleepIfIdle(0) {
		t.Fatal("idle room should fall asleep")
	}
	if !r.EvictionCandidate(0) {
		t.Fatal("sleeping idle room should be evictable")
	}
	r.AddListener(&Listener{ID: 1})
	if r.EvictionCandidate(0) {
		t.Fatal("room with a listener must never be evicted")
	}
}

// TestManagerEvictsLRUAsleepRooms checks the MaxRooms cap: idle sleeping rooms
// beyond the limit are unloaded from memory, their files stay on disk, and Wake
// brings an evicted room back.
func TestManagerEvictsLRUAsleepRooms(t *testing.T) {
	dir := t.TempDir()
	m := testManager(t, dir, func(o *ManagerOptions) {
		o.IdleTTL = time.Minute
		o.MaxRooms = 2
		o.SaveDebounce = -1
	})
	ids := make([]string, 0, 4)
	for i := 0; i < 4; i++ {
		r, err := m.Create(fmt.Sprintf("room-%d", i), true)
		if err != nil {
			t.Fatal(err)
		}
		ids = append(ids, r.ID())
		// Distinct lastActivity values define the LRU order.
		time.Sleep(2 * time.Millisecond)
	}
	// Backdate the idle clock so every room is sleepable.
	for _, id := range ids {
		r, ok := m.Get(id)
		if !ok {
			t.Fatalf("room %s missing", id)
		}
		r.mu.Lock()
		r.lastActivity = time.Now().Add(-2 * time.Minute)
		r.mu.Unlock()
	}

	m.sleepIdle()

	left := m.RoomIDs()
	if len(left) != 2 {
		t.Fatalf("expected 2 resident rooms, got %d: %v", len(left), left)
	}
	// The two oldest (created first) are the evicted ones.
	for _, id := range ids[:2] {
		if _, ok := m.Get(id); ok {
			t.Fatalf("oldest room %s was not evicted", id)
		}
	}
	for _, id := range ids[2:] {
		if _, ok := m.Get(id); !ok {
			t.Fatalf("newest room %s was evicted", id)
		}
	}
	// Every room keeps its file on disk.
	for _, id := range ids {
		if _, err := os.Stat(m.roomPath(id)); err != nil {
			t.Fatalf("room %s file missing: %v", id, err)
		}
	}
	// Wake reloads an evicted room from disk.
	r, ok := m.Wake(ids[0])
	if !ok || r == nil || r.ID() != ids[0] {
		t.Fatalf("wake of evicted room failed: %v %v", r, ok)
	}
	if d := r.Doc(); d.Room.ID != ids[0] {
		t.Fatalf("woken room mismatch: %s", d.Room.ID)
	}
}

// TestWakeSingleflightSharesOneLoad hammers Wake on an evicted room: every
// caller must receive the same *Room and no read may race with another.
func TestWakeSingleflightSharesOneLoad(t *testing.T) {
	dir := t.TempDir()
	m := testManager(t, dir, func(o *ManagerOptions) { o.SaveDebounce = -1 })
	r, err := m.Create("wake", true)
	if err != nil {
		t.Fatal(err)
	}
	r.AddTracks([]model.Track{directTrack("A", "https://example.com/a.mp3", 10)})
	id := r.ID()
	m.Flush(r)
	// Simulate eviction: drop from memory, keep the file.
	m.mu.Lock()
	delete(m.rooms, id)
	m.mu.Unlock()

	const callers = 20
	results := make([]*Room, callers)
	var wg sync.WaitGroup
	for i := 0; i < callers; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			got, ok := m.Wake(id)
			if !ok {
				return
			}
			results[i] = got
		}(i)
	}
	wg.Wait()
	for i, got := range results {
		if got == nil {
			t.Fatalf("caller %d got no room", i)
		}
		if got != results[0] {
			t.Fatalf("caller %d got a different instance", i)
		}
	}
	if len(results[0].Snapshot().Tracks) != 1 {
		t.Fatalf("woken room lost its tracks: %+v", results[0].Snapshot())
	}
}

// TestRemovingLastTrackWithRepeatClearsTransport: emptying the queue while
// repeat is on must stop playback and drop the track reference instead of
// looping a removed track forever.
func TestRemovingLastTrackWithRepeatClearsTransport(t *testing.T) {
	r := testRoom(t)
	r.SetRepeat(true)
	for _, id := range r.Snapshot().Queue {
		if err := r.RemoveTrack(id); err != nil {
			t.Fatalf("remove %s: %v", id, err)
		}
	}
	pb := r.Playback()
	if pb.Status != model.StatusStopped || pb.TrackID != "" {
		t.Fatalf("empty queue with repeat left a dangling transport: %+v", pb)
	}
}
