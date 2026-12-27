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
}

// Manager owns live-stream rooms. Streams are ephemeral by design: records are
// written to disk only while a broadcast exists so auth/chat survive a process
// restart, and everything is removed when the broadcaster ends the stream.
type Manager struct {
	mu      sync.RWMutex
	streams map[string]*Stream
	opts    Options
	signer  *ticket.Signer
	saveMu  sync.Mutex
	deleted map[string]struct{}
}

func NewManager(opts Options) *Manager {
	return &Manager{
		streams: map[string]*Stream{},
		opts:    opts,
		signer:  ticket.New(opts.Secret),
		deleted: map[string]struct{}{},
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
	st.setSaveHook(func() { _ = m.save(st) })
	m.mu.Lock()
	m.streams[st.ID()] = st
	m.mu.Unlock()
	m.saveMu.Lock()
	delete(m.deleted, st.ID())
	m.saveMu.Unlock()
	if err := m.save(st); err != nil {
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

func (m *Manager) save(st *Stream) error {
	m.saveMu.Lock()
	defer m.saveMu.Unlock()
	if _, gone := m.deleted[st.ID()]; gone {
		return nil
	}
	if err := os.MkdirAll(filepath.Join(m.opts.DataDir, "streams"), 0o750); err != nil {
		return err
	}
	raw, err := json.MarshalIndent(st.Doc(), "", "  ")
	if err != nil {
		return err
	}
	path := m.docPath(st.ID())
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, raw, 0o600); err != nil {
		return err
	}
	return os.Rename(tmp, path)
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
