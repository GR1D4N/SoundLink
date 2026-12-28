package stream

import (
	"encoding/json"
	"errors"
	"log"
	"os"
	"path/filepath"
	"sync"
	"time"

	"soundlink/server/internal/ticket"
)

// Options configures the Manager.
type Options struct {
	DataDir   string
	Secret    []byte // HMAC key for live-stream tickets
	TicketTTL time.Duration

	// ChatSaveDebounce coalesces record writes triggered by chat/logins: the
	// first change schedules a write, further changes restart the timer, so a
	// busy broadcast reaches disk once the traffic settles instead of once per
	// message. A non-positive value persists every mutation synchronously
	// (the pre-plan behaviour, kept for tests that need determinism).
	//
	// Data-loss window: a crash can lose at most one debounce interval of chat
	// history; graceful shutdown flushes via Stop. Streams are ephemeral — the
	// record is deleted entirely when the broadcast ends — so a pending write
	// never has to survive a stop, only a restart.
	ChatSaveDebounce time.Duration
}

// Manager owns live-stream rooms. Streams are ephemeral by design: records are
// written to disk only while a broadcast exists so auth/chat survive a process
// restart, and everything is removed when the broadcaster ends the stream.
type Manager struct {
	mu      sync.RWMutex
	streams map[string]*Stream
	opts    Options
	signer  *ticket.Signer

	// saveMu serialises disk writes and guards the deleted-set: a Delete that
	// already removed the file can never be undone by a late debounced save.
	saveMu   sync.Mutex
	deleted  map[string]struct{}
	stopOnce sync.Once

	// tmu guards the debounce timers and the dirty set. It is deliberately
	// separate from saveMu so scheduling never waits behind a disk write.
	tmu     sync.Mutex
	timers  map[string]*time.Timer
	dirty   map[string]*Stream
	stopped bool
}

func NewManager(opts Options) *Manager {
	return &Manager{
		streams: map[string]*Stream{},
		opts:    opts,
		signer:  ticket.New(opts.Secret),
		deleted: map[string]struct{}{},
		timers:  map[string]*time.Timer{},
		dirty:   map[string]*Stream{},
	}
}

// Load removes stream documents left over from a previous process: an ingest
// connection cannot survive a restart, so those rooms are dead metadata.
func (m *Manager) Load() error {
	dir := filepath.Join(m.opts.DataDir, "streams")
	entries, err := os.ReadDir(dir)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	removed := 0
	for _, e := range entries {
		if e.IsDir() {
			continue
		}
		if err := os.Remove(filepath.Join(dir, e.Name())); err == nil {
			removed++
		}
	}
	if removed > 0 {
		log.Printf("removed %d stale stream record(s)", removed)
	}
	return nil
}

func (m *Manager) docPath(id string) string {
	return filepath.Join(m.opts.DataDir, "streams", id+".json")
}

// Create mints a stream and persists its initial record.
func (m *Manager) Create(name string) (*Stream, error) {
	st := newStream(name, m.opts.Secret)
	st.setSaveHook(func() { m.scheduleSave(st) })
	m.mu.Lock()
	m.streams[st.ID()] = st
	m.mu.Unlock()
	m.saveMu.Lock()
	delete(m.deleted, st.ID())
	err := m.save(st)
	m.saveMu.Unlock()
	if err != nil {
		m.cancelSave(st.ID())
		m.mu.Lock()
		delete(m.streams, st.ID())
		m.mu.Unlock()
		return nil, err
	}
	return st, nil
}

// Get returns a stream by id (memory only — streams never wake from disk).
func (m *Manager) Get(id string) (*Stream, bool) {
	if !validID(id) {
		return nil, false
	}
	m.mu.RLock()
	st, ok := m.streams[id]
	m.mu.RUnlock()
	return st, ok
}

// Delete removes a stream and every byte of its metadata from disk.
func (m *Manager) Delete(id string) error {
	m.mu.Lock()
	delete(m.streams, id)
	m.mu.Unlock()
	// Drop any pending debounced write first, then take the write lock so a
	// save that already started cannot resurrect the file afterwards; the
	// deleted-set guards the race in front of every write.
	m.cancelSave(id)
	m.saveMu.Lock()
	m.deleted[id] = struct{}{}
	err := os.Remove(m.docPath(id))
	m.saveMu.Unlock()
	time.AfterFunc(time.Minute, func() {
		m.saveMu.Lock()
		delete(m.deleted, id)
		m.saveMu.Unlock()
	})
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return nil
}

// save writes the stream record through a unique temp file and an atomic
// rename, unless the id is in the deleted-set (the record must not outlive
// its stream). saveMu is taken by the caller.
func (m *Manager) save(st *Stream) error {
	if _, gone := m.deleted[st.ID()]; gone {
		return nil
	}
	dir := filepath.Join(m.opts.DataDir, "streams")
	if err := os.MkdirAll(dir, 0o750); err != nil {
		return err
	}
	raw, err := json.MarshalIndent(st.Doc(), "", "  ")
	if err != nil {
		return err
	}
	f, err := os.CreateTemp(dir, st.ID()+".*.tmp")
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
	if err := os.Rename(tmp, m.docPath(st.ID())); err != nil {
		os.Remove(tmp)
		return err
	}
	return nil
}

// ------------------------------------------------------------- persistence --

// scheduleSave coalesces mutation-driven writes. With ChatSaveDebounce <= 0 it
// persists synchronously (pre-plan behaviour); otherwise the stream is marked
// dirty and a single restartable timer writes it once the traffic settles.
func (m *Manager) scheduleSave(st *Stream) {
	id := st.ID()
	if m.opts.ChatSaveDebounce <= 0 {
		m.Flush(id)
		return
	}
	m.tmu.Lock()
	defer m.tmu.Unlock()
	if m.stopped {
		// Shutdown path: the stream is being torn down anyway; a final flush
		// happens through Stop.
		return
	}
	// Deleted streams are never written back from stale hooks — but only the
	// saveMu-protected deleted-set is authoritative, checked in persistIfLive.
	m.dirty[id] = st
	if t := m.timers[id]; t != nil {
		t.Reset(m.opts.ChatSaveDebounce)
		return
	}
	m.timers[id] = time.AfterFunc(m.opts.ChatSaveDebounce, func() { m.debouncedSave(id) })
}

// debouncedSave is the timer callback: consume the dirty mark and write once.
func (m *Manager) debouncedSave(id string) {
	m.tmu.Lock()
	delete(m.timers, id)
	if m.stopped {
		m.tmu.Unlock()
		return
	}
	delete(m.dirty, id)
	m.tmu.Unlock()
	m.persistIfLive(id)
}

// cancelSave stops a pending debounced write for id (timer + dirty mark).
func (m *Manager) cancelSave(id string) {
	m.tmu.Lock()
	if t := m.timers[id]; t != nil {
		t.Stop()
		delete(m.timers, id)
	}
	delete(m.dirty, id)
	m.tmu.Unlock()
}

// persistIfLive is save for paths that must not resurrect a deleted stream:
// the deleted-set check and the write share one saveMu critical section, so a
// concurrent Delete either lands before the write (then the write is skipped)
// or after it (then Delete removes the file). Delete always wins.
func (m *Manager) persistIfLive(id string) {
	m.saveMu.Lock()
	defer m.saveMu.Unlock()
	m.mu.RLock()
	st := m.streams[id]
	m.mu.RUnlock()
	if st == nil {
		return
	}
	_ = m.save(st)
}

// Flush persists one stream synchronously (logging failures) and cancels any
// pending debounced write for it.
func (m *Manager) Flush(id string) {
	m.cancelSave(id)
	m.persistIfLive(id)
}

// FlushAll persists every in-memory stream (shutdown).
func (m *Manager) FlushAll() {
	m.mu.RLock()
	ids := make([]string, 0, len(m.streams))
	for id := range m.streams {
		ids = append(ids, id)
	}
	m.mu.RUnlock()
	for _, id := range ids {
		m.Flush(id)
	}
}

// Stop cancels all pending debounced writes, flushes every dirty record and
// refuses further scheduling. Safe to call multiple times and without prior
// activity.
func (m *Manager) Stop() {
	m.stopOnce.Do(func() {
		m.tmu.Lock()
		m.stopped = true
		for id, t := range m.timers {
			t.Stop()
			delete(m.timers, id)
		}
		pending := make([]string, 0, len(m.dirty))
		for id := range m.dirty {
			delete(m.dirty, id)
			pending = append(pending, id)
		}
		m.tmu.Unlock()
		for _, id := range pending {
			m.persistIfLive(id)
		}
		m.FlushAll()
	})
}

// ---------------------------------------------------------------- tickets ---

// TicketFor mints an anonymous, short-lived listen grant for /stream/{id}/live
// (AVPlayer cannot attach Authorization headers). The domain tag keeps live
// grants from colliding with room tickets signed by the same secret.
func (m *Manager) TicketFor(id string) (token string, exp int64) {
	return m.signer.Sign(m.opts.TicketTTL, "stream-live", id)
}

// VerifyTicket validates a listen grant in constant time.
func (m *Manager) VerifyTicket(id, token string, exp int64) bool {
	return m.signer.Verify(token, exp, "stream-live", id)
}

// IDs returns the known stream ids (debug/tests).
func (m *Manager) IDs() []string {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := make([]string, 0, len(m.streams))
	for id := range m.streams {
		out = append(out, id)
	}
	return out
}
