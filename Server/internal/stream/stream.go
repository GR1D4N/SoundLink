// Package stream implements ephemeral live-stream rooms: a broadcaster feeds
// audio into a room, listeners relay it from the server and everyone shares a
// chat. Stream metadata (broadcaster/listener credentials and chat history) is
// persisted only while the broadcast is running and is wiped the moment the
// streamer ends it.
package stream

import (
	"crypto/hmac"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/hex"
	"errors"
	"fmt"
	"strings"
	"sync"
	"time"

	"soundlink/server/internal/ids"
)

// Role of a caller resolved from its token.
type Role int

const (
	RoleNone Role = iota
	RoleGuest
	RoleUser
	RoleHost
)

func (r Role) String() string {
	switch r {
	case RoleHost:
		return "host"
	case RoleUser:
		return "user"
	case RoleGuest:
		return "guest"
	}
	return "none"
}

var (
	ErrNotFound    = errors.New("stream not found")
	ErrForbidden   = errors.New("forbidden")
	ErrBadRequest  = errors.New("bad request")
	ErrNickTaken   = errors.New("nick already taken")
	ErrNotLive     = errors.New("stream is not live")
	ErrChatTooLong = errors.New("chat message too long")
)

// maxChat bounds the persisted/broadcast history per stream.
const maxChat = 300

// Message is one chat line. At is the server wall clock in unix milliseconds;
// Host marks messages written by the broadcaster (rendered highlighted).
type Message struct {
	ID   string `json:"id"`
	Nick string `json:"nick"`
	Text string `json:"text"`
	At   int64  `json:"at"`
	Host bool   `json:"host"`
}

type userRecord struct {
	Nick      string    `json:"nick"`
	TokenHash string    `json:"tokenHash"`
	JoinedAt  time.Time `json:"joinedAt"`
}

// doc is the persisted stream record. Tokens are capability secrets: they are
// stored on disk (0600) only for the lifetime of the broadcast.
type doc struct {
	ID        string                `json:"id"`
	Name      string                `json:"name"`
	CreatedAt time.Time             `json:"createdAt"`
	GuestTok  string                `json:"guestToken"`
	HostTok   string                `json:"hostToken"`
	Users     map[string]userRecord `json:"users"`
	Chat      []Message             `json:"chat"`
}

// Stream is a concurrency-safe live-stream room.
type Stream struct {
	mu sync.RWMutex

	d    *doc
	live bool

	// lastActivity is used by the manager to expire abandoned broadcasts.
	lastActivity time.Time

	secret []byte
	onSave func()
}

// NewID creates the unguessable public stream identifier.
func NewID() string { return ids.New(12) }

func validID(id string) bool {
	return ids.ValidID(id, 12)
}

// ValidID reports whether id has the exact public stream id shape.
func ValidID(id string) bool { return validID(id) }

func constantTimeEqual(a, b string) bool {
	return subtle.ConstantTimeCompare([]byte(a), []byte(b)) == 1
}

func (s *Stream) hashToken(token string) string {
	mac := hmac.New(sha256.New, s.secret)
	mac.Write([]byte("stream-user\x00"))
	mac.Write([]byte(s.d.ID))
	mac.Write([]byte{0})
	mac.Write([]byte(token))
	return hex.EncodeToString(mac.Sum(nil))
}

// newStream builds a fresh live-stream room.
func newStream(name string, secret []byte) *Stream {
	now := time.Now().UTC().Truncate(time.Millisecond)
	return &Stream{
		d: &doc{
			ID:        NewID(),
			Name:      sanitizeName(name),
			CreatedAt: now,
			GuestTok:  ids.New(24),
			HostTok:   ids.New(32),
			Users:     map[string]userRecord{},
			Chat:      []Message{},
		},
		secret:       secret,
		lastActivity: now,
	}
}

func sanitizeName(name string) string {
	name = strings.Map(func(r rune) rune {
		if r == '\n' || r == '\r' || r == '\t' {
			return ' '
		}
		return r
	}, strings.TrimSpace(name))
	name = strings.Join(strings.Fields(name), " ")
	if name == "" {
		name = "Трансляция"
	}
	if runes := []rune(name); len(runes) > 80 {
		name = string(runes[:80])
	}
	return name
}

// MaxNickRunes caps a chat display nick. Clients clamp the login field to the
// same length so the server-side truncation never surprises anyone.
const MaxNickRunes = 15

// sanitizeNick trims/limits a display nick and removes control characters.
func sanitizeNick(nick string) string {
	nick = strings.Map(func(r rune) rune {
		if r < 0x20 || r == 0x7f {
			return -1
		}
		return r
	}, strings.TrimSpace(nick))
	nick = strings.Join(strings.Fields(nick), " ")
	if runes := []rune(nick); len(runes) > MaxNickRunes {
		nick = string(runes[:MaxNickRunes])
	}
	return nick
}

// sanitizeChat normalises a chat message: newlines/tabs collapse to spaces and
// other control characters are removed. It no longer truncates silently — an
// over-long message is rejected by AddChat (see ErrChatTooLong, plan §2).
func sanitizeChat(text string) string {
	text = strings.Map(func(r rune) rune {
		if r == '\n' || r == '\r' || r == '\t' {
			return ' '
		}
		if r < 0x20 || r == 0x7f {
			return -1
		}
		return r
	}, strings.TrimSpace(text))
	return text
}

// ---------------------------------------------------------------- identity ---

func (s *Stream) ID() string { s.mu.RLock(); defer s.mu.RUnlock(); return s.d.ID }
func (s *Stream) Name() string {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.d.Name
}
func (s *Stream) CreatedAt() time.Time {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.d.CreatedAt
}
func (s *Stream) GuestToken() string { s.mu.RLock(); defer s.mu.RUnlock(); return s.d.GuestTok }
func (s *Stream) HostToken() string  { s.mu.RLock(); defer s.mu.RUnlock(); return s.d.HostTok }

// Live reports whether the broadcaster's ingest is currently attached.
func (s *Stream) Live() bool { s.mu.RLock(); defer s.mu.RUnlock(); return s.live }

// SetLive updates the broadcast state.
func (s *Stream) SetLive(v bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.live = v
	s.lastActivity = time.Now()
}

// Touch marks activity so the manager does not expire an active stream.
func (s *Stream) Touch() {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.lastActivity = time.Now()
}

// Authorize maps a capability token to a role and (for logged-in listeners)
// the claimed nick.
func (s *Stream) Authorize(token string) (Role, string) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	switch {
	case token == "":
		return RoleNone, ""
	case constantTimeEqual(token, s.d.HostTok):
		return RoleHost, s.d.Name
	case constantTimeEqual(token, s.d.GuestTok):
		return RoleGuest, ""
	}
	hash := s.hashToken(token)
	for _, u := range s.d.Users {
		if constantTimeEqual(hash, u.TokenHash) {
			return RoleUser, u.Nick
		}
	}
	return RoleNone, ""
}

// Login claims a nick and returns a user token. Duplicate nicks (case
// insensitive) and the broadcaster's own nick are rejected.
func (s *Stream) Login(nick string) (string, error) {
	nick = sanitizeNick(nick)
	if nick == "" {
		return "", fmt.Errorf("%w: пустой ник", ErrBadRequest)
	}
	key := strings.ToLower(nick)
	s.mu.Lock()
	if key == strings.ToLower(s.d.Name) {
		s.mu.Unlock()
		return "", ErrNickTaken
	}
	if _, ok := s.d.Users[key]; ok {
		s.mu.Unlock()
		return "", ErrNickTaken
	}
	token := ids.New(24)
	s.d.Users[key] = userRecord{
		Nick:      nick,
		TokenHash: s.hashToken(token),
		JoinedAt:  time.Now().UTC().Truncate(time.Millisecond),
	}
	s.lastActivity = time.Now()
	save := s.onSave
	s.mu.Unlock()
	if save != nil {
		save()
	}
	return token, nil
}

// Nick returns the nick bound to a user token ("" when unknown).
func (s *Stream) Nick(token string) string {
	role, nick := s.Authorize(token)
	if role == RoleUser || role == RoleHost {
		return nick
	}
	return ""
}

// UserCount is the number of logged-in listeners.
func (s *Stream) UserCount() int {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return len(s.d.Users)
}

// ---------------------------------------------------------------- chat ------

// AddChat appends a validated chat message and returns the stored copy.
// maxRunes caps the sanitised message length (<=0 = no limit); over-long text
// is rejected with ErrChatTooLong *before* anything is stored, so nothing
// reaches history or disk (plan §2: no silent truncation).
func (s *Stream) AddChat(nick, text string, host bool, maxRunes int) (Message, error) {
	text = sanitizeChat(text)
	if text == "" {
		return Message{}, fmt.Errorf("%w: пустое сообщение", ErrBadRequest)
	}
	if maxRunes > 0 && len([]rune(text)) > maxRunes {
		return Message{}, ErrChatTooLong
	}
	msg := Message{
		ID:   NewID(),
		Nick: nick,
		Text: text,
		At:   time.Now().UnixMilli(),
		Host: host,
	}
	s.mu.Lock()
	s.d.Chat = append(s.d.Chat, msg)
	if len(s.d.Chat) > maxChat {
		s.d.Chat = append([]Message{}, s.d.Chat[len(s.d.Chat)-maxChat:]...)
	}
	s.lastActivity = time.Now()
	save := s.onSave
	s.mu.Unlock()
	if save != nil {
		save()
	}
	return msg, nil
}

// DeleteChat removes one message by id. Returns false when it is already gone.
func (s *Stream) DeleteChat(id string) bool {
	s.mu.Lock()
	found := false
	out := s.d.Chat[:0]
	for _, msg := range s.d.Chat {
		if msg.ID == id {
			found = true
			continue
		}
		out = append(out, msg)
	}
	if !found {
		s.mu.Unlock()
		return false
	}
	s.d.Chat = out
	s.lastActivity = time.Now()
	save := s.onSave
	s.mu.Unlock()
	if save != nil {
		save()
	}
	return true
}

// Messages returns a copy of the chat history.
func (s *Stream) Messages() []Message {
	s.mu.RLock()
	defer s.mu.RUnlock()
	out := make([]Message, len(s.d.Chat))
	copy(out, s.d.Chat)
	return out
}

// Doc is a deep copy for persistence.
func (s *Stream) Doc() *doc {
	s.mu.RLock()
	defer s.mu.RUnlock()
	cp := *s.d
	cp.Chat = append([]Message{}, s.d.Chat...)
	cp.Users = make(map[string]userRecord, len(s.d.Users))
	for k, v := range s.d.Users {
		cp.Users[k] = v
	}
	return &cp
}

// LastActivity exposes the idle timestamp to the manager.
func (s *Stream) LastActivity() time.Time {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.lastActivity
}

// setSaveHook wires the manager's persistence callback.
func (s *Stream) setSaveHook(fn func()) {
	s.mu.Lock()
	s.onSave = fn
	s.mu.Unlock()
}
