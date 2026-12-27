package room

import (
	"encoding/json"
	"errors"
	"log"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"soundlink/server/internal/ids"
	"soundlink/server/internal/ticket"
)

// defaultSaveDebounce is used when ManagerOptions.SaveDebounce is zero.
const defaultSaveDebounce = 300 * time.Millisecond

// Options configures the Manager.
type ManagerOptions struct {
	DataDir   string
	IdleTTL   time.Duration
	StreamTTL time.Duration
	Secret    []byte
	TicketTTL time.Duration

	// SaveDebounce coalesces room writes triggered by mutations: the first
	// change schedules a write, further changes restart the timer. Zero selects
	// the default (300ms); a negative value disables coalescing and persists
	// every mutation synchronously.
	SaveDebounce time.Duration

	// MaxTracks caps the number of tracks per room (0 = unlimited). It is
	// propagated to every room constructed by the manager.
	MaxTracks int

	// MaxRooms caps how many rooms stay resident in memory. Sleeping rooms
	// without listeners are evicted to disk (LRU by last activity) when the
	// limit is exceeded (0 = unlimited).
	MaxRooms int
}

// Manager owns all rooms: creation, lookup, persistence, idle sleeping and
// stream tickets. Rooms are independent; the manager only schedules shared
// resources (the tick loop and the idle sweeper).
type Manager struct {
	mu       sync.RWMutex
	rooms    map[string]*Room
	loading  map[string]*sync.WaitGroup // singleflight for Wake disk loads
	opts     ManagerOptions
	signer   *ticket.Signer
	quit     chan struct{}
	done     chan struct{}
	running  atomic.Bool
	stopOnce sync.Once

	// saveMu serialises all room writes: two goroutines never write the same
	// room file concurrently, and every write goes through a unique temp file.
	saveMu sync.Mutex

	// tmu guards the debounce timers and the dirty set. It is separate from
	// saveMu so scheduling never waits for an in-flight disk write.
	tmu     sync.Mutex
	timers  map[string]*time.Timer
	dirty   map[string]*Room
	stopped bool

	// Broadcast sinks, wired by the realtime layer before Run/Load. Called
	// outside room locks; must be cheap and non-blocking.
	OnState func(r *Room)
	OnQueue func(r *Room)
}

func NewManager(opts ManagerOptions) *Manager {
	if opts.SaveDebounce == 0 {
		opts.SaveDebounce = defaultSaveDebounce
	}
	return &Manager{
		rooms:   map[string]*Room{},
		loading: map[string]*sync.WaitGroup{},
		opts:    opts,
		signer:  ticket.New(opts.Secret),
		quit:    make(chan struct{}),
		done:    make(chan struct{}),
		timers:  map[string]*time.Timer{},
		dirty:   map[string]*Room{},
	}
}

func (m *Manager) DataDir() string          { return m.opts.DataDir }
func (m *Manager) TicketTTL() time.Duration { return m.opts.TicketTTL }
func (m *Manager) StreamTTL() time.Duration { return m.opts.StreamTTL }

// roomPath is the JSON file for a room id (ids are strict base62).
func (m *Manager) roomPath(id string) string {
	return filepath.Join(m.opts.DataDir, "rooms", id+".json")
}

// mediaDir is the uploads folder for a room.
func (m *Manager) mediaDir(id string) string {
	return filepath.Join(m.opts.DataDir, "media", id)
}

// roomOptions builds the per-room options consistently on every path.
func (m *Manager) roomOptions() Options {
	return Options{StreamTTL: m.opts.StreamTTL, DataDir: m.opts.DataDir, MaxTracks: m.opts.MaxTracks}
}

// wire installs the manager's persistence+broadcast hooks on a room. Both are
// invoked by the room after r.mu is released, so they may call Snapshot.
func (m *Manager) wire(r *Room) {
	r.onState = func() {
		m.scheduleSave(r)
		if m.OnState != nil {
			m.OnState(r)
		}
	}
	r.onQueue = func() {
		m.scheduleSave(r)
		if m.OnQueue != nil {
			m.OnQueue(r)
		}
	}
}

// Load restores all persisted rooms (called once at startup, after OnState is set).
func (m *Manager) Load() error {
	dir := filepath.Join(m.opts.DataDir, "rooms")
	entries, err := os.ReadDir(dir)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	count := 0
	for _, e := range entries {
		if e.IsDir() || !strings.HasSuffix(e.Name(), ".json") {
			continue
		}
		raw, err := os.ReadFile(filepath.Join(dir, e.Name()))
		if err != nil {
			log.Printf("room load: %s: %v", e.Name(), err)
			continue
		}
		var d doc
		if err := json.Unmarshal(raw, &d); err != nil {
			log.Printf("room parse: %s: %v", e.Name(), err)
			continue
		}
		r, err := FromDoc(&d, m.roomOptions())
		if err != nil {
			log.Printf("room init: %s: %v", e.Name(), err)
			continue
		}
		r.SetSleeping(true) // loaded rooms start cold (clock frozen, no cache)
		m.wire(r)
		m.mu.Lock()
		m.rooms[r.ID()] = r
		m.mu.Unlock()
		count++
	}
	log.Printf("loaded %d room(s)", count)
	return nil
}

// Run starts the background tick + idle sweep loop. Stop terminates it.
func (m *Manager) Run() {
	m.running.Store(true)
	go m.loop()
}

// Stop ends the background loop, cancels pending debounce timers and flushes
// every dirty room to disk. It is safe to call without Run.
func (m *Manager) Stop() {
	m.stopOnce.Do(func() { close(m.quit) })
	if m.running.Load() {
		<-m.done
	}

	m.tmu.Lock()
	m.stopped = true
	for id, t := range m.timers {
		t.Stop()
		delete(m.timers, id)
	}
	pending := make([]*Room, 0, len(m.dirty))
	for id, r := range m.dirty {
		delete(m.dirty, id)
		pending = append(pending, r)
	}
	m.tmu.Unlock()

	for _, r := range pending {
		m.Flush(r)
	}
	m.FlushAll()
}

func (m *Manager) loop() {
	defer close(m.done)
	tick := time.NewTicker(time.Second)
	sweep := time.NewTicker(30 * time.Second)
	defer tick.Stop()
	defer sweep.Stop()
	for {
		select {
		case <-m.quit:
			m.FlushAll()
			return
		case now := <-tick.C:
			m.mu.RLock()
			rooms := make([]*Room, 0, len(m.rooms))
			for _, r := range m.rooms {
				rooms = append(rooms, r)
			}
			m.mu.RUnlock()
			for _, r := range rooms {
				r.Tick(now)
			}
		case <-sweep.C:
			m.sleepIdle()
		}
	}
}

// sleepIdle freezes rooms nobody listened to for IdleTTL and persists them,
// then trims the in-memory set down to MaxRooms. The resolved CDN-URL cache is
// dropped on sleep. This is the "room falls asleep" behavior.
func (m *Manager) sleepIdle() {
	m.mu.RLock()
	rooms := make([]*Room, 0, len(m.rooms))
	for _, r := range m.rooms {
		rooms = append(rooms, r)
	}
	m.mu.RUnlock()
	for _, r := range rooms {
		// MarkSleepIfIdle is the single authority: it ignores rooms with
		// listeners and rooms that are already asleep. (An Asleep pre-check
		// here would always be true for idle rooms and skip the flag flip, so
		// nothing would ever be marked sleeping.)
		if was := r.MarkSleepIfIdle(m.opts.IdleTTL); was {
			m.Flush(r)
			log.Printf("room %s idle-slept", r.ID())
		}
	}
	m.evictOverflow()
}

// evictOverflow drops the least recently active sleeping rooms from memory
// until at most MaxRooms remain. Rooms with listeners are never evicted; if
// there are not enough candidates the excess is only reported.
func (m *Manager) evictOverflow() {
	limit := m.opts.MaxRooms
	if limit <= 0 {
		return
	}
	m.mu.RLock()
	rooms := make([]*Room, 0, len(m.rooms))
	for _, r := range m.rooms {
		rooms = append(rooms, r)
	}
	m.mu.RUnlock()
	excess := len(rooms) - limit
	if excess <= 0 {
		return
	}
	type candidate struct {
		room *Room
		last time.Time
	}
	candidates := make([]candidate, 0, len(rooms))
	for _, r := range rooms {
		if !r.EvictionCandidate(m.opts.IdleTTL) {
			continue
		}
		candidates = append(candidates, candidate{room: r, last: r.LastActivity()})
	}
	sort.Slice(candidates, func(i, j int) bool { return candidates[i].last.Before(candidates[j].last) })

	evicted := 0
	for _, c := range candidates {
		if evicted >= excess {
			break
		}
		if m.evictRoom(c.room) {
			evicted++
		}
	}
	if evicted < excess {
		log.Printf("room eviction: %d over SL_MAX_ROOMS (%d), only %d idle rooms evictable; rooms with listeners are kept", excess, limit, evicted)
	}
}

// evictRoom removes a single room from memory after persisting its final state.
// The room file stays on disk: Wake reads it back on demand.
func (m *Manager) evictRoom(r *Room) bool {
	id := r.ID()
	m.mu.Lock()
	// Re-check under the map lock: a concurrent Wake would have touched the
	// room, making it no longer idle.
	if m.rooms[id] != r || !r.EvictionCandidate(m.opts.IdleTTL) {
		m.mu.Unlock()
		return false
	}
	delete(m.rooms, id)
	m.mu.Unlock()

	m.tmu.Lock()
	if t := m.timers[id]; t != nil {
		t.Stop()
		delete(m.timers, id)
	}
	pending := m.dirty[id] == r
	delete(m.dirty, id)
	m.tmu.Unlock()

	// Only rewrite a file that is already current; an untouched room keeps the
	// version created by the last flush/Create. The room is no longer in the
	// map, so this write bypasses the liveness check on purpose.
	if pending {
		if err := m.save(r); err != nil {
			log.Printf("room %s persist before eviction: %v", id, err)
		}
	} else if _, err := os.Stat(m.roomPath(id)); err != nil {
		if err := m.save(r); err != nil {
			log.Printf("room %s persist before eviction: %v", id, err)
		}
	}
	log.Printf("room %s evicted from memory", id)
	return true
}

// Create builds and persists a new room.
func (m *Manager) Create(name string, collaborative bool) (*Room, error) {
	r := New(name, collaborative, m.roomOptions())
	m.wire(r)
	m.mu.Lock()
	m.rooms[r.ID()] = r
	m.mu.Unlock()
	if err := m.save(r); err != nil {
		return nil, err
	}
	return r, nil
}

// Wake returns the room by id (memory or disk), touching activity. The
// disk-on-demand load makes an evicted instance serve any room it can read.
// Concurrent wakes of the same evicted id share one disk read (singleflight).
func (m *Manager) Wake(id string) (*Room, bool) {
	if !validID(id) {
		return nil, false
	}
	m.mu.Lock()
	if r := m.rooms[id]; r != nil {
		m.mu.Unlock()
		r.Touch()
		return r, true
	}
	if wg := m.loading[id]; wg != nil {
		// Somebody is already reading this room from disk: wait for the
		// result instead of issuing a second read.
		m.mu.Unlock()
		wg.Wait()
		m.mu.RLock()
		r := m.rooms[id]
		m.mu.RUnlock()
		if r == nil {
			return nil, false
		}
		r.Touch()
		return r, true
	}
	wg := &sync.WaitGroup{}
	wg.Add(1)
	m.loading[id] = wg
	m.mu.Unlock()

	r, ok := m.loadRoom(id)

	m.mu.Lock()
	delete(m.loading, id)
	if ok {
		m.rooms[id] = r
	}
	m.mu.Unlock()
	wg.Done()

	if !ok {
		return nil, false
	}
	r.Touch()
	return r, true
}

// loadRoom reads and validates a room document from disk (no locks held).
func (m *Manager) loadRoom(id string) (*Room, bool) {
	raw, err := os.ReadFile(m.roomPath(id))
	if err != nil {
		return nil, false
	}
	var d doc
	if err := json.Unmarshal(raw, &d); err != nil || d.Room.ID != id {
		return nil, false
	}
	r, err := FromDoc(&d, m.roomOptions())
	if err != nil {
		return nil, false
	}
	m.wire(r)
	return r, true
}

// Get returns a loaded room without attempting disk wake (presence checks).
func (m *Manager) Get(id string) (*Room, bool) {
	m.mu.RLock()
	r := m.rooms[id]
	m.mu.RUnlock()
	return r, r != nil
}

// Delete removes a room (and its uploads) from memory and disk.
func (m *Manager) Delete(id string) error {
	m.mu.Lock()
	delete(m.rooms, id)
	m.mu.Unlock()

	// Drop any pending debounced write first, then take the write lock so a
	// callback that already started cannot resurrect the file afterwards.
	m.tmu.Lock()
	if t := m.timers[id]; t != nil {
		t.Stop()
		delete(m.timers, id)
	}
	delete(m.dirty, id)
	m.tmu.Unlock()

	m.saveMu.Lock()
	defer m.saveMu.Unlock()
	if err := os.Remove(m.roomPath(id)); err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return os.RemoveAll(m.mediaDir(id))
}

// Flush persists the room synchronously (logging failures) and cancels any
// pending debounced write for it.
func (m *Manager) Flush(r *Room) {
	id := r.ID()
	m.tmu.Lock()
	if t := m.timers[id]; t != nil {
		t.Stop()
		delete(m.timers, id)
	}
	delete(m.dirty, id)
	m.tmu.Unlock()
	if err := m.persistIfLive(r); err != nil {
		log.Printf("room %s persist: %v", id, err)
	}
}

// FlushAll persists every room (shutdown).
func (m *Manager) FlushAll() {
	m.mu.RLock()
	rooms := make([]*Room, 0, len(m.rooms))
	for _, r := range m.rooms {
		rooms = append(rooms, r)
	}
	m.mu.RUnlock()
	for _, r := range rooms {
		m.Flush(r)
	}
}

// scheduleSave coalesces mutation-driven writes. A negative SaveDebounce
// persists synchronously; otherwise the room is marked dirty and a single
// restartable timer writes it once the changes settle.
func (m *Manager) scheduleSave(r *Room) {
	if m.opts.SaveDebounce < 0 {
		m.Flush(r)
		return
	}
	id := r.ID()
	m.mu.RLock()
	_, live := m.rooms[id]
	m.mu.RUnlock()
	if !live {
		// Deleted/evicted rooms are not written back from stale hooks.
		return
	}
	m.tmu.Lock()
	defer m.tmu.Unlock()
	if m.stopped {
		return
	}
	m.dirty[id] = r
	if t := m.timers[id]; t != nil {
		t.Reset(m.opts.SaveDebounce)
		return
	}
	m.timers[id] = time.AfterFunc(m.opts.SaveDebounce, func() { m.debouncedSave(id, r) })
}

// debouncedSave is the timer callback: consume the dirty mark and write once.
func (m *Manager) debouncedSave(id string, r *Room) {
	m.tmu.Lock()
	delete(m.timers, id)
	if m.stopped {
		m.tmu.Unlock()
		return
	}
	pending := m.dirty[id] == r
	delete(m.dirty, id)
	m.tmu.Unlock()
	if !pending {
		return
	}
	if err := m.persistIfLive(r); err != nil {
		log.Printf("room %s persist: %v", id, err)
	}
}

// save writes the room through a unique temp file and an atomic rename. The
// write lock is taken before the liveness check so a Delete that already
// removed the file cannot be undone by a late debounce callback.
func (m *Manager) save(r *Room) error {
	m.saveMu.Lock()
	defer m.saveMu.Unlock()
	return m.writeRoom(r)
}

// persistIfLive is save for paths that must not resurrect a deleted room.
func (m *Manager) persistIfLive(r *Room) error {
	m.saveMu.Lock()
	defer m.saveMu.Unlock()
	m.mu.RLock()
	live := m.rooms[r.ID()] == r
	m.mu.RUnlock()
	if !live {
		return nil
	}
	return m.writeRoom(r)
}

func (m *Manager) writeRoom(r *Room) error {
	dir := filepath.Join(m.opts.DataDir, "rooms")
	if err := os.MkdirAll(dir, 0o750); err != nil {
		return err
	}
	raw, err := json.MarshalIndent(r.Doc(), "", "  ")
	if err != nil {
		return err
	}
	f, err := os.CreateTemp(dir, r.ID()+".*.tmp")
	if err != nil {
		return err
	}
	tmp := f.Name()
	_, err = f.Write(raw)
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err == nil {
		err = os.Chmod(tmp, 0o600)
	}
	if err != nil {
		os.Remove(tmp)
		return err
	}
	if err := os.Rename(tmp, m.roomPath(r.ID())); err != nil {
		os.Remove(tmp)
		return err
	}
	return nil
}

// EnsureMediaDir creates the upload directory for a room.
func (m *Manager) EnsureMediaDir(roomID string) (string, error) {
	dir := m.mediaDir(roomID)
	return dir, os.MkdirAll(dir, 0o750)
}

// MediaPath returns the absolute path for a stored upload file.
func (m *Manager) MediaPath(roomID, fileName string) string {
	return filepath.Join(m.mediaDir(roomID), fileName)
}

// ---------------------------------------------------------------- tickets --

// TicketFor creates a stream ticket grant: hex HMAC prefix + expiry, using the
// manager's default ticket lifetime.
// The ticket grants anonymous (no bearer) access to /stream for its lifetime —
// AVPlayer cannot send Authorization headers.
func (m *Manager) TicketFor(roomID, trackID string) (token string, exp int64) {
	return m.TicketForWithTTL(roomID, trackID, m.opts.TicketTTL)
}

// TicketForWithTTL is TicketFor with an explicit lifetime. Long tracks need a
// ticket that outlives the media so seeking near the end never hits an expired
// grant. A non-positive ttl falls back to the configured default.
func (m *Manager) TicketForWithTTL(roomID, trackID string, ttl time.Duration) (token string, exp int64) {
	if ttl <= 0 {
		ttl = m.opts.TicketTTL
	}
	return m.signer.Sign(ttl, roomID, trackID)
}

// VerifyTicket validates a stream grant (constant time, expiry enforced).
func (m *Manager) VerifyTicket(roomID, trackID, token string, exp int64) bool {
	return m.signer.Verify(token, exp, roomID, trackID)
}

// URITicket signs one HLS sub-resource (segment, key, nested playlist) so the
// rewritten playlist can reference the proxy without exposing upstream URLs.
func (m *Manager) URITicket(roomID, trackID, uri string) (token string, exp int64) {
	return m.signer.Sign(m.opts.TicketTTL, roomID, trackID, "uri", uri)
}

// VerifyURITicket validates an HLS sub-resource grant.
func (m *Manager) VerifyURITicket(roomID, trackID, uri, token string, exp int64) bool {
	return m.signer.Verify(token, exp, roomID, trackID, "uri", uri)
}

// validID guards path joining against traversal: room ids are exactly 12 base62.
func validID(id string) bool {
	return ids.ValidID(id, 12)
}

// RoomIDs returns a sorted snapshot of in-memory rooms (admin/debug).
func (m *Manager) RoomIDs() []string {
	m.mu.RLock()
	defer m.mu.RUnlock()
	roomIDs := make([]string, 0, len(m.rooms))
	for id := range m.rooms {
		roomIDs = append(roomIDs, id)
	}
	sort.Strings(roomIDs)
	return roomIDs
}
