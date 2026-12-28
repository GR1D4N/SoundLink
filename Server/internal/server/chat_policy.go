package server

import (
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"math"
	"net/http"
	"strconv"
	"sync"
	"time"

	"soundlink/server/internal/config"
	"soundlink/server/internal/stream"
)

// Chat moderation shared by the WS read pump and REST chat routes
// (docs/improvement-plan.md §2.1). One token bucket per *identity*: a logged
// in sender is keyed by the hash of its bearer token, a guest by the client
// IP, always scoped to one stream. The bucket holds cfg.ChatBurst tokens
// (<=0 disables the whole policy) and refills at 1 token/second.
//
// Error codes produced by this policy (user-visible texts are Russian):
//
//	chat_too_long   text exceeds cfg.ChatMaxRunes runes after sanitisation or
//	                carries > chatMaxTextBytes raw bytes. WS: error frame,
//	                socket stays open; REST: 400.
//	rate_limited    bucket empty. WS: error frame with retryAfter (ms), socket
//	                stays open; REST: 429 + Retry-After (seconds).
//	chat_kicked     WS only: the 5th rate_limited rejection inside
//	                chatSpamWindow. Sent once, then the socket is closed with
//	                close code 1008 / reason "chat_spam".
//	chat_muted      the identity is serving its temporary ban (cfg.ChatMute):
//	                further sends are rejected. WS: error frame with
//	                retryAfter (ms) — connecting and listening stay allowed;
//	                REST: 403 + Retry-After (seconds). The REST request that
//	                *triggers* the kick is answered 403 chat_muted too, since
//	                the mute is already in effect by then.
//	stream_full     REST login only: the stream already holds
//	                cfg.MaxStreamUsers nicks. 507.
//	listeners_full  REST live only: more than cfg.MaxLiveListeners listeners.
//	                503 + Retry-After: 10.
const (
	// chatMaxTextBytes hard-caps the raw bytes of one chat message ("text"
	// field / body) before any JSON work — 4 KiB per plan §2.1.
	chatMaxTextBytes = 4 << 10
	// chatSpamStrikes is the number of rate_limited rejections within
	// chatSpamWindow that earns a temporary mute + WS kick.
	chatSpamStrikes = 5
	chatSpamWindow  = 15 * time.Second
	// chatPolicyIdleTTL: untouched identity state is dropped after this long
	// (buckets refill fully long before; mutes expire).
	chatPolicyIdleTTL = 10 * time.Minute
	// chatPolicyMaxEntries bounds the in-memory state like
	// streamProxy.failed does: expired entries are stripped on access, and if
	// the map is still full the oldest entries are evicted.
	chatPolicyMaxEntries = 10_000
	// chatKickCloseReason is the WS close reason for a spam ban (code 1008).
	chatKickCloseReason = "chat_spam"
	// defaultChatMute applies when cfg.ChatMute <= 0 (plan default: 60s).
	defaultChatMute = 60 * time.Second
)

// chatIdentityKey maps a sender to its bucket. Token hashes are keyed "u|"
// (capability secrets are never used raw as map keys), guests fall back to
// the resolved client IP.
func chatIdentityKey(streamID string, role stream.Role, token, ip string) string {
	if token != "" && (role == stream.RoleUser || role == stream.RoleHost) {
		sum := sha256.Sum256([]byte(token))
		return "u|" + streamID + "|" + hex.EncodeToString(sum[:16])
	}
	return "g|" + streamID + "|" + ip
}

type chatEntry struct {
	tokens     float64
	last       time.Time
	strikes    []time.Time
	mutedUntil time.Time
}

type chatVerdict struct {
	allowed    bool
	rate       bool // rejected by the token bucket
	muted      bool // rejected because a previous kick is still active
	kicked     bool // this rejection is the spam strike that starts a mute
	retryAfter time.Duration
}

// chatPolicy is the shared bucket/mute state for one server instance.
type chatPolicy struct {
	burst int
	mute  time.Duration
	max   int

	mu      sync.Mutex
	entries map[string]*chatEntry
}

func newChatPolicy(cfg *config.Config) *chatPolicy {
	mute := cfg.ChatMute
	if mute <= 0 {
		mute = defaultChatMute
	}
	return &chatPolicy{
		burst:   cfg.ChatBurst,
		mute:    mute,
		max:     chatPolicyMaxEntries,
		entries: map[string]*chatEntry{},
	}
}

// allow consumes one burst token for key (or reports why it cannot). A
// capacity <=0 disables the policy entirely: every send is allowed.
func (p *chatPolicy) allow(key string) chatVerdict {
	if p.burst <= 0 {
		return chatVerdict{allowed: true}
	}
	now := time.Now()
	p.mu.Lock()
	defer p.mu.Unlock()
	e, ok := p.entries[key]
	if !ok {
		e = p.insertLocked(key, now)
	}
	if now.Before(e.mutedUntil) {
		return chatVerdict{muted: true, retryAfter: e.mutedUntil.Sub(now)}
	}
	if !e.mutedUntil.IsZero() { // mute expired: start with a clean slate
		e.mutedUntil = time.Time{}
		e.strikes = nil
	}
	if d := now.Sub(e.last); d > 0 {
		e.tokens = math.Min(float64(p.burst), e.tokens+d.Seconds())
		e.last = now
	}
	if e.tokens >= 1 {
		e.tokens--
		return chatVerdict{allowed: true}
	}
	// Rejection: count the strike inside the rolling spam window.
	wait := time.Duration(math.Ceil((1 - e.tokens) * float64(time.Second)))
	cut := now.Add(-chatSpamWindow)
	strikes := e.strikes[:0]
	for _, t := range e.strikes {
		if !t.Before(cut) {
			strikes = append(strikes, t)
		}
	}
	e.strikes = append(strikes, now)
	if len(e.strikes) >= chatSpamStrikes {
		e.strikes = nil
		e.mutedUntil = now.Add(p.mute)
		return chatVerdict{kicked: true, retryAfter: p.mute}
	}
	return chatVerdict{rate: true, retryAfter: wait}
}

// insertLocked creates state for a fresh identity, first shedding expired
// entries and then (if still at capacity) arbitrary ones — the map is a soft
// LRU with a hard ceiling, so flooding with fresh identities cannot grow it
// without bound.
func (p *chatPolicy) insertLocked(key string, now time.Time) *chatEntry {
	if len(p.entries) >= p.max {
		for k, e := range p.entries {
			if now.Sub(e.last) > chatPolicyIdleTTL && !now.Before(e.mutedUntil) {
				delete(p.entries, k)
			}
		}
		for k := range p.entries {
			if len(p.entries) < p.max {
				break
			}
			delete(p.entries, k)
		}
	}
	e := &chatEntry{tokens: float64(p.burst), last: now}
	p.entries[key] = e
	return e
}

// retryAfterSeconds renders an HTTP Retry-After value; it never suggests an
// immediate retry (bucket refills at 1 token/s).
func retryAfterSeconds(d time.Duration) string {
	secs := int64(math.Ceil(d.Seconds()))
	if secs < 1 {
		secs = 1
	}
	return strconv.FormatInt(secs, 10)
}

// chatVerdictError answers a REST chat request rejected by the policy. It
// returns true when the request was answered (and must not proceed).
func chatVerdictError(w http.ResponseWriter, v chatVerdict) bool {
	switch {
	case v.kicked, v.muted:
		w.Header().Set("Retry-After", retryAfterSeconds(v.retryAfter))
		writeErr(w, http.StatusForbidden, "chat_muted", "Временный бан за спам, попробуйте позже")
		return true
	case v.rate:
		w.Header().Set("Retry-After", retryAfterSeconds(v.retryAfter))
		writeErr(w, http.StatusTooManyRequests, "rate_limited", "Слишком много сообщений, попробуйте позже")
		return true
	}
	return false
}

// chatTooLongMessage is the shared user-visible text for chat_too_long; the
// rune limit is quoted when one is configured.
func chatTooLongMessage(maxRunes int) string {
	if maxRunes > 0 {
		return fmt.Sprintf("Сообщение слишком длинное (максимум %d символов)", maxRunes)
	}
	return "Сообщение слишком длинное"
}
