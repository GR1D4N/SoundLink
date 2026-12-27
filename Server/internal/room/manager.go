package room

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"log"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"
)

// Options configures the Manager.
type ManagerOptions struct {
	DataDir   string
	IdleTTL   time.Duration
	StreamTTL time.Duration
	Secret    []byte
	TicketTTL time.Duration
}

// Manager owns all rooms: creation, lookup, persistence, idle sleeping and
// stream tickets. Rooms are independent; the manager only schedules shared
// resources (the tick loop and the idle sweeper).
type Manager struct {
	mu    sync.RWMutex
	rooms map[string]*Room
	opts  ManagerOptions
	quit  chan struct{}
	done  chan struct{}

	// Broadcast sinks, wired by the realtime layer before Run/Load. Called
	// outside room locks; must be cheap and non-blocking.
	OnState func(r *Room)
	OnQueue func(r *Room)
}

func NewManager(opts ManagerOptions) *Manager {
	return &Manager{
		rooms: map[string]*Room{},
		opts:  opts,
		quit:  make(chan struct{}),
		done:  make(chan struct{}),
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

// wire installs the manager's persistence+broadcast hooks on a room.
func (m *Manager) wire(r *Room) {
	r.onState = func() {
		m.Flush(r)
		if m.OnState != nil {
			m.OnState(r)
		}
	}
	r.onQueue = func() {
		m.Flush(r)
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
		r, err := FromDoc(&d, Options{StreamTTL: m.opts.StreamTTL, DataDir: m.opts.DataDir})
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
	go m.loop()
}

// Stop ends the background loop and flushes every room to disk.
func (m *Manager) Stop() {
	close(m.quit)
	<-m.done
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

// sleepIdle freezes rooms nobody listened to for IdleTTL and persists them.
// The room object stays in memory (transport state is tiny); the resolved
// CDN-URL cache is dropped. This is the "room falls asleep" behavior.
func (m *Manager) sleepIdle() {
	m.mu.RLock()
	rooms := make([]*Room, 0, len(m.rooms))
	for _, r := range m.rooms {
		rooms = append(rooms, r)
	}
	m.mu.RUnlock()
	for _, r := range rooms {
		if asleep, _ := r.Asleep(m.opts.IdleTTL); asleep {
			continue
		}
		if was := r.MarkSleepIfIdle(m.opts.IdleTTL); was {
			m.Flush(r)
			log.Printf("room %s idle-slept", r.ID())
		}
	}
}

// Create builds and persists a new room.
func (m *Manager) Create(name string, collaborative bool) (*Room, error) {
	r := New(name, collaborative, Options{StreamTTL: m.opts.StreamTTL, DataDir: m.opts.DataDir})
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
func (m *Manager) Wake(id string) (*Room, bool) {
	if !validID(id) {
		return nil, false
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	if r := m.rooms[id]; r != nil {
		r.Touch()
		return r, true
	}
	raw, err := os.ReadFile(m.roomPath(id))
	if err != nil {
		return nil, false
	}
	var d doc
	if err := json.Unmarshal(raw, &d); err != nil || d.Room.ID != id {
		return nil, false
	}
	r, err := FromDoc(&d, Options{StreamTTL: m.opts.StreamTTL, DataDir: m.opts.DataDir})
	if err != nil {
		return nil, false
	}
	m.wire(r)
	m.rooms[id] = r
	r.Touch()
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
	if err := os.Remove(m.roomPath(id)); err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return os.RemoveAll(m.mediaDir(id))
}

// Flush persists the room best-effort (logging failures).
func (m *Manager) Flush(r *Room) {
	if err := m.save(r); err != nil {
		log.Printf("room %s persist: %v", r.ID(), err)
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

func (m *Manager) save(r *Room) error {
	if err := os.MkdirAll(filepath.Join(m.opts.DataDir, "rooms"), 0o750); err != nil {
		return err
	}
	raw, err := json.MarshalIndent(r.Doc(), "", "  ")
	if err != nil {
		return err
	}
	path := m.roomPath(r.ID())
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, raw, 0o600); err != nil {
		return err
	}
	return os.Rename(tmp, path)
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

// ticketSign computes HMAC(secret, parts...|exp).
func (m *Manager) ticketSign(exp int64, parts ...string) []byte {
	mac := hmac.New(sha256.New, m.opts.Secret)
	for _, p := range parts {
		mac.Write([]byte(p))
		mac.Write([]byte{0})
	}
	var buf [8]byte
	for i := 0; i < 8; i++ {
		buf[i] = byte(exp >> (8 * (7 - i)))
	}
	mac.Write(buf[:])
	return mac.Sum(nil)
}

// TicketFor creates a stream ticket grant: hex HMAC prefix + expiry.
// The ticket grants anonymous (no bearer) access to /stream for its lifetime —
// AVPlayer cannot send Authorization headers.
func (m *Manager) TicketFor(roomID, trackID string) (token string, exp int64) {
	exp = time.Now().Add(m.opts.TicketTTL).Unix()
	sum := m.ticketSign(exp, roomID, trackID)
	return hex.EncodeToString(sum)[:32], exp
}

// VerifyTicket validates a stream grant (constant time, expiry enforced).
func (m *Manager) VerifyTicket(roomID, trackID, token string, exp int64) bool {
	if exp < time.Now().Unix() {
		return false
	}
	want := hex.EncodeToString(m.ticketSign(exp, roomID, trackID)[:16])
	return hmac.Equal([]byte(want), []byte(strings.ToLower(token)))
}

// URITicket signs one HLS sub-resource (segment, key, nested playlist) so the
// rewritten playlist can reference the proxy without exposing upstream URLs.
func (m *Manager) URITicket(roomID, trackID, uri string) (token string, exp int64) {
	exp = time.Now().Add(m.opts.TicketTTL).Unix()
	sum := m.ticketSign(exp, roomID, trackID, "uri", uri)
	return hex.EncodeToString(sum)[:32], exp
}

// VerifyURITicket validates an HLS sub-resource grant.
func (m *Manager) VerifyURITicket(roomID, trackID, uri, token string, exp int64) bool {
	if exp < time.Now().Unix() {
		return false
	}
	want := hex.EncodeToString(m.ticketSign(exp, roomID, trackID, "uri", uri)[:16])
	return hmac.Equal([]byte(want), []byte(strings.ToLower(token)))
}

// validID guards path joining against traversal: room ids are exactly 12 base62.
func validID(id string) bool {
	if len(id) != 12 {
		return false
	}
	for _, c := range id {
		if !strings.ContainsRune(alphabet, c) {
			return false
		}
	}
	return true
}

// RoomIDs returns a sorted snapshot of in-memory rooms (admin/debug).
func (m *Manager) RoomIDs() []string {
	m.mu.RLock()
	defer m.mu.RUnlock()
	ids := make([]string, 0, len(m.rooms))
	for id := range m.rooms {
		ids = append(ids, id)
	}
	sort.Strings(ids)
	return ids
}
