// Package room implements isolated playback rooms: transport state, queue,
// permissions, persistence and idle sleeping. Each room is fully independent;
// rooms never share state, which keeps A/B isolation and horizontal scaling simple.
package room

import (
	"crypto/subtle"
	"errors"
	"fmt"
	"log"
	randv2 "math/rand/v2"
	"strings"
	"sync"
	"time"

	"soundlink/server/internal/ids"
	"soundlink/server/internal/model"
)

// Roles returned by token checks.
type Role int

const (
	RoleNone Role = iota
	RoleGuest
	RoleHost
)

func (r Role) String() string {
	switch r {
	case RoleHost:
		return "host"
	case RoleGuest:
		return "guest"
	}
	return "none"
}

// Errors mapped to HTTP codes by the API layer.
var (
	ErrNotFound     = errors.New("room not found")
	ErrForbidden    = errors.New("forbidden")
	ErrBadRequest   = errors.New("bad request")
	ErrQueueEmpty   = errors.New("queue is empty")
	ErrTrackUnknown = errors.New("unknown track")
	// ErrRoomFull is returned when a room already holds the maximum number of
	// tracks. It wraps ErrBadRequest so legacy error mapping keeps answering
	// 400; the REST layer maps it to 413 before reaching this point.
	ErrRoomFull = fmt.Errorf("%w: room track limit reached", ErrBadRequest)
)

func constantTimeEqual(a, b string) bool {
	return subtle.ConstantTimeCompare([]byte(a), []byte(b)) == 1
}

// NewID creates the unguessable public room identifier.
func NewID() string { return ids.New(12) }

// NewGuestToken / NewHostToken mint the capability secrets.
func NewGuestToken() string { return ids.New(24) }
func NewHostToken() string  { return ids.New(32) }

// ResolvedStream caches an upstream media URL (yt-dlp output or probe result).
// Headers are sent verbatim to the CDN by the stream proxy; they are secrets
// (signed URLs) and never leave the server.
type ResolvedStream struct {
	URL       string            `json:"url"`
	Headers   map[string]string `json:"headers,omitempty"`
	ExpiresAt time.Time         `json:"expiresAt"`
}

// doc is the on-disk / in-memory master record of a room. The public part is
// the embedded model.Room; tokens and upload bookkeeping stay private.
type doc struct {
	Room     model.Room        `json:"room"`
	GuestTok string            `json:"guestToken"`
	HostTok  string            `json:"hostToken"`
	Uploads  map[string]string `json:"uploads,omitempty"` // trackID -> stored file name
	Revision int64             `json:"revision"`          // bumped on every mutation
	QueueRev int64             `json:"queueRev"`
}

// Room is a concurrency-safe room instance.
type Room struct {
	mu sync.RWMutex

	d *doc

	// Volatile state (never persisted).
	listeners map[*Listener]struct{}
	resolved  map[string]*ResolvedStream
	hls       map[string]struct{} // tracks resolved to HLS (yt-dlp live)
	frozen    bool                // transport clock paused (no listeners) — position does not drift
	sleeping  bool                // fully unloaded candidate (memory kept until eviction)

	// Broadcast hooks wired by the hub (invoked with r.mu released).
	onState func()
	onQueue func()

	lastActivity time.Time
	streamTTL    time.Duration
	dir          string // data dir for upload file paths
	maxTracks    int    // hard cap on tracks (0 = unlimited)
	limitLogged  bool   // the track-limit event was already logged
}

// Listener is an attached realtime client (WebSocket connection). The ID field
// guarantees distinct allocations have distinct addresses (zero-sized structs
// may share a pointer).
type Listener struct {
	ID int64
}

// Options constructs rooms consistently across create/load paths.
type Options struct {
	StreamTTL time.Duration
	DataDir   string
	// MaxTracks caps the number of tracks a room can hold; 0 means unlimited.
	// AddTracks truncates anything beyond the cap.
	MaxTracks int
}

// New creates a fresh room with minted tokens.
func New(name string, collaborative bool, opts Options) *Room {
	now := time.Now().UTC().Truncate(time.Millisecond)
	name = sanitizeName(name)
	r := &Room{
		d: &doc{
			Room: model.Room{
				ID:            NewID(),
				Name:          name,
				CreatedAt:     now,
				Collaborative: collaborative,
				Tracks:        []model.Track{},
				Queue:         []string{},
				Playback:      model.Playback{Status: model.StatusStopped},
			},
			GuestTok: NewGuestToken(),
			HostTok:  NewHostToken(),
			Uploads:  map[string]string{},
		},
		listeners:    map[*Listener]struct{}{},
		resolved:     map[string]*ResolvedStream{},
		streamTTL:    opts.StreamTTL,
		dir:          opts.DataDir,
		lastActivity: now,
		maxTracks:    opts.MaxTracks,
	}
	return r
}

func sanitizeName(name string) string {
	name = strings.TrimSpace(name)
	name = strings.Map(func(r rune) rune {
		if r == '\n' || r == '\r' || r == '\t' {
			return ' '
		}
		return r
	}, name)
	if len([]rune(name)) > 120 {
		name = string([]rune(name)[:120])
	}
	if name == "" {
		name = "Комната"
	}
	return name
}

// FromDoc restores a room from persistence.
func FromDoc(d *doc, opts Options) (*Room, error) {
	if d == nil || d.Room.ID == "" || d.GuestTok == "" || d.HostTok == "" {
		return nil, errors.New("invalid room document")
	}
	if d.Room.Tracks == nil {
		d.Room.Tracks = []model.Track{}
	}
	if d.Room.Queue == nil {
		d.Room.Queue = []string{}
	}
	if d.Uploads == nil {
		d.Uploads = map[string]string{}
	}
	if d.Room.Playback.Status == "" {
		d.Room.Playback.Status = model.StatusStopped
	}
	r := &Room{
		d:            d,
		listeners:    map[*Listener]struct{}{},
		resolved:     map[string]*ResolvedStream{},
		frozen:       true,
		lastActivity: time.Now(),
		streamTTL:    opts.StreamTTL,
		dir:          opts.DataDir,
		maxTracks:    opts.MaxTracks,
	}
	return r, nil
}

// ---------------------------------------------------------------- identity ---

func (r *Room) ID() string { r.mu.RLock(); defer r.mu.RUnlock(); return r.d.Room.ID }

// Authorize maps a bearer token to a role (RoleNone when unknown).
func (r *Room) Authorize(token string) Role {
	r.mu.RLock()
	defer r.mu.RUnlock()
	switch {
	case constantTimeEqual(token, r.d.HostTok):
		return RoleHost
	case constantTimeEqual(token, r.d.GuestTok):
		return RoleGuest
	}
	return RoleNone
}

// CanControl reports whether the role may mutate playback/queue.
func (r *Room) CanControl(role Role) bool {
	if role == RoleHost {
		return true
	}
	r.mu.RLock()
	defer r.mu.RUnlock()
	return role == RoleGuest && r.d.Room.Collaborative
}

// ------------------------------------------------------------- snapshots ----

// Snapshot returns the public wire view (no secrets, streamURL stripped from
// tracks so signed CDN URLs never reach clients).
func (r *Room) Snapshot() model.Room {
	r.mu.RLock()
	defer r.mu.RUnlock()
	return r.snapshotLocked()
}

func (r *Room) snapshotLocked() model.Room {
	out := r.d.Room
	out.Tracks = make([]model.Track, len(r.d.Room.Tracks))
	for i, t := range r.d.Room.Tracks {
		t.StreamURL = nil
		out.Tracks[i] = t
	}
	// Non-nil even when empty: a JSON `null` queue/tracks breaks strict
	// clients, and `append(nil, empty...)` yields nil.
	out.Queue = make([]string, len(r.d.Room.Queue))
	copy(out.Queue, r.d.Room.Queue)
	// Publish live position so clients can adopt the transport clock directly.
	pb := r.d.Room.Playback
	pb.Position = r.effectivePositionLocked(time.Now())
	pb.UpdatedAt = time.Now().UnixMilli()
	// Deep copy: the snapshot must not share the shuffle permutation slice.
	if len(pb.ShuffleOrder) > 0 {
		pb.ShuffleOrder = append([]string{}, pb.ShuffleOrder...)
	}
	out.Playback = pb
	return out
}

// Doc is a deep copy for persistence (includes tokens; disk only).
func (r *Room) Doc() *doc {
	r.mu.RLock()
	defer r.mu.RUnlock()
	cp := *r.d
	cp.Room.Tracks = append([]model.Track{}, r.d.Room.Tracks...)
	cp.Room.Queue = append([]string{}, r.d.Room.Queue...)
	if len(r.d.Room.Playback.ShuffleOrder) > 0 {
		cp.Room.Playback.ShuffleOrder = append([]string{}, r.d.Room.Playback.ShuffleOrder...)
	}
	cp.Uploads = map[string]string{}
	for k, v := range r.d.Uploads {
		cp.Uploads[k] = v
	}
	return &cp
}

func (r *Room) Revision() int64 { r.mu.RLock(); defer r.mu.RUnlock(); return r.d.Revision }
func (r *Room) QueueRev() int64 { r.mu.RLock(); defer r.mu.RUnlock(); return r.d.QueueRev }

// TrackByID returns a copy of the track.
func (r *Room) TrackByID(id string) (model.Track, bool) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	t, ok := r.trackLocked(id)
	return t, ok
}

func (r *Room) trackLocked(id string) (model.Track, bool) {
	for _, t := range r.d.Room.Tracks {
		if t.ID == id {
			return t, true
		}
	}
	return model.Track{}, false
}

// UploadFile returns the stored upload path for a track ("" when absent).
func (r *Room) UploadFile(trackID string) string {
	r.mu.RLock()
	defer r.mu.RUnlock()
	name := r.d.Uploads[trackID]
	if name == "" {
		return ""
	}
	return r.dir + "/media/" + r.d.Room.ID + "/" + name
}

// ------------------------------------------------------- stream resolution --

// SetResolved caches a resolved upstream stream for a track.
func (r *Room) SetResolved(trackID string, res ResolvedStream) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.resolved == nil {
		r.resolved = map[string]*ResolvedStream{}
	}
	cp := res
	cp.Headers = map[string]string{}
	for k, v := range res.Headers {
		cp.Headers[k] = v
	}
	r.resolved[trackID] = &cp
}

// Resolved returns a fresh cached stream URL if present and unexpired.
func (r *Room) Resolved(trackID string) (ResolvedStream, bool) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	res, ok := r.resolved[trackID]
	if !ok || res == nil || time.Now().After(res.ExpiresAt) {
		return ResolvedStream{}, false
	}
	cp := *res
	return cp, true
}

// DropResolved invalidates the cached stream (expired CDN URL).
func (r *Room) DropResolved(trackID string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	delete(r.resolved, trackID)
}

// MarkHLS remembers that a track resolves to an HLS playlist. yt-dlp returns
// m3u8 manifests for YouTube Live without marking the track Source as HLS, and
// segment requests must know they belong to an HLS track.
func (r *Room) MarkHLS(trackID string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.hls == nil {
		r.hls = map[string]struct{}{}
	}
	r.hls[trackID] = struct{}{}
}

// IsHLS reports whether the track was detected as HLS.
func (r *Room) IsHLS(trackID string) bool {
	r.mu.RLock()
	defer r.mu.RUnlock()
	_, ok := r.hls[trackID]
	return ok
}

// ------------------------------------------------------------ transport ----

// effectivePositionLocked computes the live playhead; frozen rooms hold still.
func (r *Room) effectivePositionLocked(now time.Time) float64 {
	pb := r.d.Room.Playback
	if pb.Status != model.StatusPlaying || r.frozen {
		return pb.Position
	}
	drift := float64(now.UnixMilli()-pb.UpdatedAt) / 1000.0
	if drift < 0 {
		drift = 0
	}
	return pb.Position + drift
}

// Playback returns the live transport state.
func (r *Room) Playback() model.Playback {
	r.mu.RLock()
	defer r.mu.RUnlock()
	return r.playbackLocked(time.Now())
}

func (r *Room) playbackLocked(now time.Time) model.Playback {
	pb := r.d.Room.Playback
	pb.Position = r.effectivePositionLocked(now)
	pb.UpdatedAt = now.UnixMilli()
	return pb
}

// Touch marks activity (prevents idle sleep).
func (r *Room) Touch() {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.lastActivity = time.Now()
}

// AddListener attaches a realtime listener and wakes the room.
// Returns the number of listeners after the change and whether the room woke.
func (r *Room) AddListener(l *Listener) (count int, woke bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.listeners[l] = struct{}{}
	r.lastActivity = time.Now()
	if r.frozen {
		r.frozen = false
		woke = true
		// Continue the clock from the frozen snapshot position.
		r.d.Room.Playback.UpdatedAt = time.Now().UnixMilli()
	}
	r.sleeping = false
	return len(r.listeners), woke
}

// RemoveListener detaches a listener; the last departure freezes the clock so
// an unattended room does not drift (it "falls asleep" in place).
func (r *Room) RemoveListener(l *Listener) (count int, froze bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if _, ok := r.listeners[l]; !ok {
		return len(r.listeners), false
	}
	delete(r.listeners, l)
	r.lastActivity = time.Now()
	if len(r.listeners) == 0 && !r.frozen {
		// Freeze: persist the live position as the snapshot.
		r.d.Room.Playback.Position = r.effectivePositionLocked(time.Now())
		r.d.Room.Playback.UpdatedAt = time.Now().UnixMilli()
		r.frozen = true
		froze = true
	}
	return len(r.listeners), froze
}

// ListenerCount returns attached realtime listeners.
func (r *Room) ListenerCount() int {
	r.mu.RLock()
	defer r.mu.RUnlock()
	return len(r.listeners)
}

// Asleep reports idle-eviction candidacy: nobody listening since IdleTTL.
func (r *Room) Asleep(idleTTL time.Duration) (asleep bool, lastActive time.Time) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	return r.sleeping || (len(r.listeners) == 0 && time.Since(r.lastActivity) >= idleTTL), r.lastActivity
}

// LastActivity returns the last observed activity timestamp (LRU key for
// manager-side eviction).
func (r *Room) LastActivity() time.Time {
	r.mu.RLock()
	defer r.mu.RUnlock()
	return r.lastActivity
}

// EvictionCandidate reports whether the room may be dropped from memory: it
// is asleep, unattended and has been idle for at least ttl. The activity check
// closes the race with a Wake right before eviction.
func (r *Room) EvictionCandidate(ttl time.Duration) bool {
	r.mu.RLock()
	defer r.mu.RUnlock()
	return r.sleeping && len(r.listeners) == 0 && time.Since(r.lastActivity) >= ttl
}

// MarkSleepIfIdle puts the room to sleep when it has been unattended for
// idleTTL: the transport clock is frozen (position snapshotted) and the
// resolved-CDN cache is dropped. Returns true when the room just fell asleep.
func (r *Room) MarkSleepIfIdle(idleTTL time.Duration) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.sleeping || len(r.listeners) != 0 || time.Since(r.lastActivity) < idleTTL {
		return false
	}
	r.sleeping = true
	r.resolved = map[string]*ResolvedStream{}
	if !r.frozen {
		r.d.Room.Playback.Position = r.effectivePositionLocked(time.Now())
		r.d.Room.Playback.UpdatedAt = time.Now().UnixMilli()
		r.frozen = true
	}
	return true
}

// SetSleeping is used by the manager after eviction/reload bookkeeping.
func (r *Room) SetSleeping(v bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.sleeping = v
	if v {
		r.resolved = map[string]*ResolvedStream{}
	}
}

// ------------------------------------------------------- queue mutation ----

// AddTracks appends tracks (deduplicated by canonical sourceURL) and returns
// the ones actually added. Missing ids/dates are filled in; new tracks always
// join the end of the queue. When the room is at
// maxTracks the excess is silently dropped (the queue never grows past the cap);
// the event is logged once per room.
func (r *Room) AddTracks(tracks []model.Track) []model.Track {
	var added []model.Track
	var dropped int
	logLimit := false
	r.mu.Lock()
	if r.maxTracks > 0 && len(r.d.Room.Tracks) >= r.maxTracks {
		dropped = len(tracks)
		logLimit = !r.limitLogged
		r.limitLogged = true
		r.mu.Unlock()
		if logLimit {
			log.Printf("room %s: track limit (%d) reached, %d incoming track(s) dropped", r.ID(), r.maxTracks, dropped)
		}
		return nil
	}
	seen := make(map[string]struct{}, len(r.d.Room.Tracks))
	for _, t := range r.d.Room.Tracks {
		seen[canonicalKey(t.SourceURL)] = struct{}{}
	}
	now := time.Now().UTC().Truncate(time.Millisecond)
	for _, t := range tracks {
		key := canonicalKey(t.SourceURL)
		if key == "" {
			continue
		}
		if _, ok := seen[key]; ok {
			continue
		}
		if r.maxTracks > 0 && len(r.d.Room.Tracks) >= r.maxTracks {
			dropped++
			continue
		}
		seen[key] = struct{}{}
		if t.ID == "" {
			t.ID = newUUID()
		}
		if t.AddedAt == nil {
			cp := now
			t.AddedAt = &cp
		}
		r.d.Room.Tracks = append(r.d.Room.Tracks, t)
		r.d.Room.Queue = append(r.d.Room.Queue, t.ID)
		added = append(added, t)
	}
	if dropped > 0 && !r.limitLogged {
		r.limitLogged = true
		logLimit = true
	}
	if len(added) > 0 {
		r.touchLocked()
		r.d.Revision++
		r.d.QueueRev++
		// Idle room + first tracks = start playing for everyone. Explicit
		// pauses are respected (status paused keeps the playhead). A stopped
		// room whose current track vanished (end of queue) restarts from the
		// first entry.
		if r.d.Room.Playback.Status == model.StatusStopped {
			if id := r.d.Room.Playback.TrackID; id == "" || r.queueIndexLocked(id) < 0 {
				r.setTrackLocked(r.d.Room.Queue[0], model.StatusPlaying, 0)
			}
		}
	}
	r.mu.Unlock()
	if logLimit {
		log.Printf("room %s: track limit (%d) reached, %d track(s) dropped", r.ID(), r.maxTracks, dropped)
	}
	// Queue snapshot first, then the transport state: clients apply the new
	// list before adopting the playhead that points into it.
	if len(added) > 0 && r.onQueue != nil {
		r.onQueue()
	}
	if len(added) > 0 && r.onState != nil {
		r.onState()
	}
	return added
}

func (r *Room) touchLocked() { r.lastActivity = time.Now() }

// RemoveTrack drops a track from the room and queue; removing the current track
// advances to the next one (keeps playing if something is left).
func (r *Room) RemoveTrack(id string) error {
	id = strings.ToLower(id)
	r.mu.Lock()
	var tracks []model.Track
	found := false
	for _, t := range r.d.Room.Tracks {
		if t.ID == id {
			found = true
			continue
		}
		tracks = append(tracks, t)
	}
	if !found {
		r.mu.Unlock()
		return ErrTrackUnknown
	}
	var queue []string
	removedCurrent := r.d.Room.Playback.TrackID == id
	for _, q := range r.d.Room.Queue {
		if q == id {
			continue
		}
		queue = append(queue, q)
	}
	r.d.Room.Tracks = tracks
	r.d.Room.Queue = queue
	// The shuffle permutation is derived state over the queue: drop the
	// removed entry so the remaining shuffle keeps its relative order.
	if order := r.d.Room.Playback.ShuffleOrder; len(order) > 0 {
		kept := order[:0]
		for _, q := range order {
			if q != id {
				kept = append(kept, q)
			}
		}
		r.d.Room.Playback.ShuffleOrder = kept
	}
	delete(r.d.Uploads, id)
	delete(r.resolved, id)
	delete(r.hls, id)
	r.touchLocked()
	r.d.Revision++
	r.d.QueueRev++
	if removedCurrent {
		r.advanceLocked(true)
	}
	r.mu.Unlock()
	if r.onQueue != nil {
		r.onQueue()
	}
	if r.onState != nil {
		r.onState()
	}
	return nil
}

// RemoveTracks drops a batch of tracks from the room and queue in one step;
// removing the current track advances the transport (same rules as
// RemoveTrack). Unknown ids are ignored, and ErrTrackUnknown is returned only
// when nothing matched at all.
func (r *Room) RemoveTracks(ids []string) error {
	set := make(map[string]struct{}, len(ids))
	for _, id := range ids {
		set[strings.ToLower(id)] = struct{}{}
	}
	if len(set) == 0 {
		return ErrTrackUnknown
	}
	r.mu.Lock()
	var tracks []model.Track
	removed := 0
	for _, t := range r.d.Room.Tracks {
		if _, ok := set[t.ID]; ok {
			removed++
			continue
		}
		tracks = append(tracks, t)
	}
	if removed == 0 {
		r.mu.Unlock()
		return ErrTrackUnknown
	}
	var queue []string
	for _, q := range r.d.Room.Queue {
		if _, ok := set[q]; ok {
			continue
		}
		queue = append(queue, q)
	}
	_, wasCurrent := set[r.d.Room.Playback.TrackID]
	r.d.Room.Tracks = tracks
	r.d.Room.Queue = queue
	if order := r.d.Room.Playback.ShuffleOrder; len(order) > 0 {
		kept := order[:0]
		for _, q := range order {
			if _, ok := set[q]; !ok {
				kept = append(kept, q)
			}
		}
		r.d.Room.Playback.ShuffleOrder = kept
	}
	for id := range set {
		delete(r.d.Uploads, id)
		delete(r.resolved, id)
		delete(r.hls, id)
	}
	r.touchLocked()
	r.d.Revision++
	r.d.QueueRev++
	if wasCurrent {
		r.advanceLocked(true)
	}
	r.mu.Unlock()
	if r.onQueue != nil {
		r.onQueue()
	}
	if r.onState != nil {
		r.onState()
	}
	return nil
}

// ClearQueue empties the room: every track and upload reference is dropped and
// the transport stops (the repeat flag survives, like Stop).
func (r *Room) ClearQueue() {
	r.mu.Lock()
	r.d.Room.Tracks = []model.Track{}
	r.d.Room.Queue = []string{}
	r.d.Uploads = map[string]string{}
	r.resolved = map[string]*ResolvedStream{}
	r.hls = map[string]struct{}{}
	r.d.Room.Playback = model.Playback{
		Status:    model.StatusStopped,
		UpdatedAt: time.Now().UnixMilli(),
		Repeat:    r.d.Room.Playback.Repeat,
	}
	r.touchLocked()
	r.d.Revision++
	r.d.QueueRev++
	r.mu.Unlock()
	if r.onQueue != nil {
		r.onQueue()
	}
	if r.onState != nil {
		r.onState()
	}
}

// ReorderQueue replaces the queue with the provided track id order.
func (r *Room) ReorderQueue(ids []string) error {
	r.mu.Lock()
	known := map[string]struct{}{}
	for _, t := range r.d.Room.Tracks {
		known[t.ID] = struct{}{}
	}
	seen := map[string]struct{}{}
	var out []string
	for _, id := range ids {
		if _, ok := known[id]; !ok {
			r.mu.Unlock()
			return ErrTrackUnknown
		}
		if _, dup := seen[id]; dup {
			continue
		}
		seen[id] = struct{}{}
		out = append(out, id)
	}
	if len(out) != len(known) {
		r.mu.Unlock()
		return fmt.Errorf("%w: queue must contain every track exactly once", ErrBadRequest)
	}
	r.d.Room.Queue = out
	// A manual reorder defines the new visible playback order; an old shuffle
	// permutation would contradict it.
	r.d.Room.Playback.ShuffleOrder = nil
	r.touchLocked()
	r.d.Revision++
	r.d.QueueRev++
	r.mu.Unlock()
	if r.onQueue != nil {
		r.onQueue()
	}
	return nil
}

// Shuffle starts shuffle-and-play: a random permutation of the queue becomes
// the playback sequence without reordering the visible queue. Every listener
// keeps seeing the same list; Next/Previous/end-of-track follow the shuffled
// sequence until an explicit track is played again. `trackID` lets a client
// start from its optimistic pick (which is moved to the front); an empty or
// unknown id falls back to a random entry (never the current one when an
// alternative exists).
func (r *Room) Shuffle(trackID string) error {
	r.mu.Lock()
	if len(r.d.Room.Queue) == 0 {
		r.mu.Unlock()
		return ErrQueueEmpty
	}
	order := append([]string{}, r.d.Room.Queue...)
	randv2.Shuffle(len(order), func(i, j int) { order[i], order[j] = order[j], order[i] })
	// Explicit pick first, then the randomized rest.
	idx := -1
	if pick := strings.ToLower(strings.TrimSpace(trackID)); pick != "" {
		for i, id := range order {
			if id == pick {
				idx = i
				break
			}
		}
	}
	if idx < 0 {
		// Avoid starting on the current entry: the control must feel like it
		// did something whenever another track exists.
		if current := r.d.Room.Playback.TrackID; order[0] == current && len(order) > 1 {
			order[0], order[1] = order[1], order[0]
		}
	} else if idx != 0 {
		order[0], order[idx] = order[idx], order[0]
	}
	r.d.Room.Playback.ShuffleOrder = order
	r.setTrackLocked(order[0], model.StatusPlaying, 0)
	r.mu.Unlock()
	if r.onState != nil {
		r.onState()
	}
	return nil
}

// sequenceLocked returns the active playback order: the visible queue, or the
// shuffle permutation while one is active. Entries that left the queue are
// skipped; tracks added after the shuffle started join the end of the sequence.
func (r *Room) sequenceLocked() []string {
	order := r.d.Room.Playback.ShuffleOrder
	if len(order) == 0 {
		return r.d.Room.Queue
	}
	inQueue := make(map[string]struct{}, len(r.d.Room.Queue))
	for _, id := range r.d.Room.Queue {
		inQueue[id] = struct{}{}
	}
	seen := make(map[string]struct{}, len(order))
	seq := make([]string, 0, len(r.d.Room.Queue))
	for _, id := range order {
		if _, ok := inQueue[id]; !ok {
			continue
		}
		if _, dup := seen[id]; dup {
			continue
		}
		seen[id] = struct{}{}
		seq = append(seq, id)
	}
	for _, id := range r.d.Room.Queue {
		if _, ok := seen[id]; ok {
			continue
		}
		seen[id] = struct{}{}
		seq = append(seq, id)
	}
	return seq
}

// sequenceIndexLocked is queueIndexLocked for the active playback sequence.
func (r *Room) sequenceIndexLocked(id string) int {
	for i, q := range r.sequenceLocked() {
		if q == id {
			return i
		}
	}
	return -1
}

// UpcomingTrackID returns the next track in the active playback sequence
// (shuffle-aware), or "" at the end of the queue. Used to prewarm the next
// stream while the current one plays.
func (r *Room) UpcomingTrackID() string {
	r.mu.RLock()
	defer r.mu.RUnlock()
	seq := r.sequenceLocked()
	for i, id := range seq {
		if id != r.d.Room.Playback.TrackID {
			continue
		}
		if i+1 < len(seq) {
			return seq[i+1]
		}
		return ""
	}
	return ""
}

// ---------------------------------------------------------------- control ---

// Play starts (or restarts) the given track, or the current/first queue track
// when id is empty. position overrides the stored playhead when >= 0.
func (r *Room) Play(id string, position float64) error {
	r.mu.Lock()
	explicit := strings.TrimSpace(id) != ""
	id = strings.ToLower(id)
	if id == "" {
		id = r.d.Room.Playback.TrackID
	}
	if id == "" && len(r.d.Room.Queue) > 0 {
		id = r.d.Room.Queue[0]
	}
	t, ok := r.trackLocked(id)
	if !ok {
		empty := len(r.d.Room.Queue) == 0
		r.mu.Unlock()
		if empty {
			return ErrQueueEmpty
		}
		return ErrTrackUnknown
	}
	// Clicking a row plays that track and continues in the visible list order,
	// matching the local player: an active shuffle permutation is dropped.
	if explicit {
		r.d.Room.Playback.ShuffleOrder = nil
	}
	pb := r.d.Room.Playback
	if pb.TrackID != t.ID {
		position = 0
	} else if position < 0 {
		position = r.effectivePositionLocked(time.Now())
	}
	r.setTrackLocked(t.ID, model.StatusPlaying, clampPos(position, t.Duration))
	r.mu.Unlock()
	if r.onState != nil {
		r.onState()
	}
	return nil
}

// Pause freezes the transport at the live position.
func (r *Room) Pause() {
	r.mu.Lock()
	pb := &r.d.Room.Playback
	if pb.Status != model.StatusPlaying {
		r.mu.Unlock()
		return
	}
	r.commitPositionLocked(time.Now())
	pb.Status = model.StatusPaused
	r.touchLocked()
	r.d.Revision++
	r.mu.Unlock()
	if r.onState != nil {
		r.onState()
	}
}

// Resume continues playback from the paused position (or restarts a stopped room).
func (r *Room) Resume() error {
	r.mu.Lock()
	pb := &r.d.Room.Playback
	if pb.Status == model.StatusPlaying {
		r.mu.Unlock()
		return nil
	}
	if pb.TrackID == "" {
		if len(r.d.Room.Queue) == 0 {
			r.mu.Unlock()
			return ErrQueueEmpty
		}
		pb.TrackID = r.d.Room.Queue[0]
		pb.Position = 0
	}
	pb.Status = model.StatusPlaying
	pb.UpdatedAt = time.Now().UnixMilli()
	if r.frozen {
		// A frozen room resumes counting even before a listener arrives.
		r.frozen = false
	}
	r.touchLocked()
	r.d.Revision++
	r.mu.Unlock()
	if r.onState != nil {
		r.onState()
	}
	return nil
}

// Seek moves the playhead.
func (r *Room) Seek(position float64) error {
	r.mu.Lock()
	pb := &r.d.Room.Playback
	if pb.TrackID == "" {
		r.mu.Unlock()
		return ErrTrackUnknown
	}
	t, _ := r.trackLocked(pb.TrackID)
	if position < 0 {
		position = 0
	}
	if t.Duration != nil && *t.Duration > 0 && position > *t.Duration {
		position = *t.Duration
	}
	r.commitPositionLocked(time.Now())
	pb.Position = position
	pb.UpdatedAt = time.Now().UnixMilli()
	r.touchLocked()
	r.d.Revision++
	r.mu.Unlock()
	if r.onState != nil {
		r.onState()
	}
	return nil
}

// Next advances one track. At the end of the queue a manual skip wraps to the
// first entry and keeps playing (the client expects this); the end-of-track
// tick stops instead. See advanceLocked.
func (r *Room) Next() error {
	r.mu.Lock()
	if len(r.d.Room.Queue) == 0 {
		r.mu.Unlock()
		return ErrQueueEmpty
	}
	r.advanceLocked(false)
	r.mu.Unlock()
	if r.onState != nil {
		r.onState()
	}
	return nil
}

// Previous restarts the current track when past 3 s, else steps back.
func (r *Room) Previous() error {
	r.mu.Lock()
	if len(r.d.Room.Queue) == 0 {
		r.mu.Unlock()
		return ErrQueueEmpty
	}
	if r.effectivePositionLocked(time.Now()) > 3 {
		r.commitPositionLocked(time.Now())
		r.d.Room.Playback.Position = 0
		r.d.Room.Playback.UpdatedAt = time.Now().UnixMilli()
		r.touchLocked()
		r.d.Revision++
		r.mu.Unlock()
		if r.onState != nil {
			r.onState()
		}
		return nil
	}
	idx := r.sequenceIndexLocked(r.d.Room.Playback.TrackID)
	if idx > 0 {
		id := r.sequenceLocked()[idx-1]
		t, _ := r.trackLocked(id)
		r.setTrackLocked(t.ID, model.StatusPlaying, 0)
	} else {
		r.commitPositionLocked(time.Now())
		r.d.Room.Playback.Position = 0
		r.d.Room.Playback.UpdatedAt = time.Now().UnixMilli()
		r.touchLocked()
		r.d.Revision++
		r.mu.Unlock()
		if r.onState != nil {
			r.onState()
		}
		return nil
	}
	r.mu.Unlock()
	if r.onState != nil {
		r.onState()
	}
	return nil
}

// SetRepeat toggles repeat-one.
func (r *Room) SetRepeat(enabled bool) {
	r.mu.Lock()
	if r.d.Room.Playback.Repeat == enabled {
		r.mu.Unlock()
		return
	}
	r.d.Room.Playback.Repeat = enabled
	r.touchLocked()
	r.d.Revision++
	r.mu.Unlock()
	if r.onState != nil {
		r.onState()
	}
}

// Stop halts playback and clears the current track reference.
func (r *Room) Stop() {
	r.mu.Lock()
	r.d.Room.Playback = model.Playback{Status: model.StatusStopped, UpdatedAt: time.Now().UnixMilli(), Repeat: r.d.Room.Playback.Repeat}
	r.touchLocked()
	r.d.Revision++
	r.mu.Unlock()
	if r.onState != nil {
		r.onState()
	}
}

func (r *Room) queueIndexLocked(id string) int {
	for i, q := range r.d.Room.Queue {
		if q == id {
			return i
		}
	}
	return -1
}

// commitPositionLocked folds the live playhead into the stored snapshot.
func (r *Room) commitPositionLocked(now time.Time) {
	pb := &r.d.Room.Playback
	pb.Position = r.effectivePositionLocked(now)
	pb.UpdatedAt = now.UnixMilli()
}

func (r *Room) setTrackLocked(trackID, status string, position float64) {
	pb := &r.d.Room.Playback
	pb.TrackID = trackID
	pb.Status = status
	pb.Position = position
	pb.UpdatedAt = time.Now().UnixMilli()
	r.touchLocked()
	r.d.Revision++
}

// advanceLocked moves to the next queue entry. A manual skip (fromEnd=false)
// wraps to the first track at the end of the queue and keeps playing; the
// end-of-track tick (fromEnd=true) stops instead and clears the dangling track
// reference.
func (r *Room) advanceLocked(fromEnd bool) {
	pb := &r.d.Room.Playback
	seq := r.sequenceLocked()
	idx := -1
	for i, id := range seq {
		if id == pb.TrackID {
			idx = i
			break
		}
	}
	// Repeat only loops a track that is still in the playing sequence: a
	// removed current track (idx < 0) must fall through to the empty-queue stop.
	if pb.Repeat && fromEnd && idx >= 0 {
		pb.Position = 0
		pb.UpdatedAt = time.Now().UnixMilli()
		pb.Status = model.StatusPlaying
		r.touchLocked()
		r.d.Revision++
		return
	}
	if len(seq) == 0 || idx+1 >= len(seq) {
		if !fromEnd && len(seq) > 0 {
			r.setTrackLocked(seq[0], model.StatusPlaying, 0)
			return
		}
		r.commitPositionLocked(time.Now())
		pb.Status = model.StatusStopped
		pb.TrackID = ""
		pb.ShuffleOrder = nil
		r.touchLocked()
		r.d.Revision++
		return
	}
	id := seq[idx+1]
	r.setTrackLocked(id, model.StatusPlaying, 0)
}

// Tick advances the transport for active rooms: when the current track ends it
// repeats or moves on. Called by the manager on a ticker; returns whether the
// broadcast happened.
func (r *Room) Tick(now time.Time) {
	r.mu.Lock()
	if r.frozen || len(r.listeners) == 0 {
		r.mu.Unlock()
		return
	}
	pb := r.d.Room.Playback
	if pb.Status != model.StatusPlaying || pb.TrackID == "" {
		r.mu.Unlock()
		return
	}
	t, ok := r.trackLocked(pb.TrackID)
	if !ok {
		r.advanceLocked(true)
		r.mu.Unlock()
		if r.onState != nil {
			r.onState()
		}
		return
	}
	dur := 0.0
	if t.Duration != nil {
		dur = *t.Duration
	}
	if dur <= 0 {
		r.mu.Unlock()
		return
	}
	if r.effectivePositionLocked(now) < dur+0.25 {
		r.mu.Unlock()
		return
	}
	r.advanceLocked(true)
	r.mu.Unlock()
	if r.onState != nil {
		r.onState()
	}
}

// ApplyMeta updates title/artist of a track (room-wide metadata edit).
func (r *Room) ApplyMeta(trackID, title, artist string) bool {
	r.mu.Lock()
	for i := range r.d.Room.Tracks {
		if r.d.Room.Tracks[i].ID == trackID {
			if title != "" {
				r.d.Room.Tracks[i].Title = title
			}
			if artist != "" {
				r.d.Room.Tracks[i].Artist = artist
			}
			r.touchLocked()
			r.d.Revision++
			r.mu.Unlock()
			if r.onQueue != nil {
				r.onQueue()
			}
			return true
		}
	}
	r.mu.Unlock()
	return false
}

// SetUpload records a stored upload file name for a track.
func (r *Room) SetUpload(trackID, fileName string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.d.Uploads == nil {
		r.d.Uploads = map[string]string{}
	}
	r.d.Uploads[trackID] = fileName
	r.touchLocked()
	r.d.Revision++
}

// Name/Collaborative getters/setters.

func (r *Room) Name() string { r.mu.RLock(); defer r.mu.RUnlock(); return r.d.Room.Name }
func (r *Room) Collaborative() bool {
	r.mu.RLock()
	defer r.mu.RUnlock()
	return r.d.Room.Collaborative
}

// SetCollaborative flips the shared-control switch (host only).
func (r *Room) SetCollaborative(v bool) {
	r.mu.Lock()
	changed := r.d.Room.Collaborative != v
	r.d.Room.Collaborative = v
	if changed {
		r.touchLocked()
		r.d.Revision++
	}
	r.mu.Unlock()
	if changed && r.onState != nil {
		r.onState()
	}
}

func (r *Room) CreatedAt() time.Time { r.mu.RLock(); defer r.mu.RUnlock(); return r.d.Room.CreatedAt }

// GuestToken / HostToken are only used by the manager (persistence, responses).
func (r *Room) GuestToken() string { r.mu.RLock(); defer r.mu.RUnlock(); return r.d.GuestTok }
func (r *Room) HostToken() string  { r.mu.RLock(); defer r.mu.RUnlock(); return r.d.HostTok }

func clampPos(v float64, dur *float64) float64 {
	if v < 0 {
		v = 0
	}
	if dur != nil && *dur > 0 && v > *dur {
		v = *dur
	}
	return v
}

func canonicalKey(u string) string {
	return strings.ToLower(strings.TrimSpace(u))
}
