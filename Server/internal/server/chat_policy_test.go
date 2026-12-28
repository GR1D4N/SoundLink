package server

import (
	"strings"
	"testing"
	"time"

	"soundlink/server/internal/config"
	"soundlink/server/internal/stream"
)

func TestChatIdentityKey(t *testing.T) {
	const streamID = "abcdefghijkl"
	longToken := strings.Repeat("т", 40)
	tests := []struct {
		name       string
		sid, token string
		role       stream.Role
		ip         string
		wantPrefix string
		wantSame   bool // token must never appear raw in the key
	}{
		{"user by token hash", streamID, longToken, stream.RoleUser, "1.2.3.4", "u|" + streamID + "|", false},
		{"host by token hash", streamID, longToken, stream.RoleHost, "1.2.3.4", "u|" + streamID + "|", false},
		{"guest by client ip", streamID, longToken, stream.RoleGuest, "1.2.3.4", "g|" + streamID + "|1.2.3.4", true},
		{"no token falls back to ip", streamID, "", stream.RoleUser, "9.9.9.9", "g|" + streamID + "|9.9.9.9", true},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			key := chatIdentityKey(tc.sid, tc.role, tc.token, tc.ip)
			if !strings.HasPrefix(key, tc.wantPrefix) {
				t.Fatalf("key %q, want prefix %q", key, tc.wantPrefix)
			}
			if !tc.wantSame && strings.Contains(key, tc.token) {
				t.Fatal("identity key embeds the raw capability token")
			}
			if key != chatIdentityKey(tc.sid, tc.role, tc.token, tc.ip) {
				t.Fatal("key is not stable for the same identity")
			}
		})
	}
	// Isolation: another stream and another token are separate identities.
	a := chatIdentityKey(streamID, stream.RoleUser, "tok-a", "1.1.1.1")
	if a == chatIdentityKey(streamID, stream.RoleUser, "tok-b", "1.1.1.1") {
		t.Fatal("different tokens share a bucket")
	}
	if a == chatIdentityKey("zzzzzzzzzzzz", stream.RoleUser, "tok-a", "1.1.1.1") {
		t.Fatal("buckets leak across streams")
	}
	if chatIdentityKey(streamID, stream.RoleGuest, "", "1.1.1.1") != chatIdentityKey(streamID, stream.RoleGuest, "", "1.1.1.1") {
		t.Fatal("same guest IP must share one bucket")
	}
	if chatIdentityKey(streamID, stream.RoleGuest, "", "1.1.1.1") == chatIdentityKey(streamID, stream.RoleGuest, "", "2.2.2.2") {
		t.Fatal("different guest IPs must not share a bucket")
	}
}

// One allow() per simulated request; the table pins the exact per-request
// verdict sequence (plan §2.1: burst passes silently, then polite errors,
// the 5th rejection kicks into a mute).
func TestChatPolicyBurstTable(t *testing.T) {
	tests := []struct {
		name  string
		burst int
		want  string // one letter per request: a=allow r=rate k=kick m=muted
	}{
		{"disabled allows everything", 0, "aaaaaaaaaa"},
		{"20 pass, 21st politely rejected", 20, strings.Repeat("a", 20) + "r"},
		{"burst 3 then strikes to kick", 3, "aaa" + "rrrr" + "k" + "mm"},
		{"burst 1 kicks on fifth rejection", 1, "a" + "rrrr" + "k" + "m"},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			p := newChatPolicy(&config.Config{ChatBurst: tc.burst, ChatMute: time.Minute})
			var got strings.Builder
			key := "u|stream|deadbeef"
			for i := 0; i < len(tc.want); i++ {
				v := p.allow(key)
				switch {
				case v.allowed:
					got.WriteByte('a')
				case v.kicked:
					got.WriteByte('k')
				case v.muted:
					got.WriteByte('m')
				case v.rate:
					got.WriteByte('r')
					if v.retryAfter <= 0 {
						t.Fatalf("strike %d: rate_limited without retryAfter", i+1)
					}
				default:
					t.Fatalf("verdict %d is empty", i+1)
				}
			}
			if got.String() != tc.want {
				t.Fatalf("verdict sequence = %q, want %q", got.String(), tc.want)
			}
		})
	}
}

// The bucket refills at one token/second (measured, small tolerance).
func TestChatPolicyRefill(t *testing.T) {
	p := newChatPolicy(&config.Config{ChatBurst: 1, ChatMute: time.Minute})
	if v := p.allow("k"); !v.allowed {
		t.Fatal("first message rejected")
	}
	if v := p.allow("k"); !v.rate || v.retryAfter < 500*time.Millisecond {
		t.Fatalf("second message should rate-limit with ~1s wait: %+v", v)
	}
	time.Sleep(1100 * time.Millisecond)
	if v := p.allow("k"); !v.allowed {
		t.Fatalf("token did not refill: %+v", v)
	}
}

// A kick mutes the identity for cfg.ChatMute and the mute wears off after it.
func TestChatPolicyMuteExpires(t *testing.T) {
	mute := 400 * time.Millisecond
	p := newChatPolicy(&config.Config{ChatBurst: 1, ChatMute: mute})
	const key = "u|s|kick-me"
	for i := 0; i < 6; i++ { // 1 allow + 4 rate + 5th rejection = kick
		v := p.allow(key)
		if v.kicked {
			break
		}
	}
	v := p.allow(key)
	if !v.muted || v.retryAfter <= 0 || v.retryAfter > mute {
		t.Fatalf("expected fresh mute with retryAfter<=mute, got %+v", v)
	}
	time.Sleep(mute + 1200*time.Millisecond) // mute gone, ≥1 token refilled
	if v := p.allow(key); !v.allowed {
		t.Fatalf("mute never expired: %+v", v)
	}
}

// The identity map is bounded: stale entries are stripped on access and the
// hard cap cannot be exceeded by flooding fresh identities.
func TestChatPolicyMapIsBounded(t *testing.T) {
	p := newChatPolicy(&config.Config{ChatBurst: 2, ChatMute: time.Minute})
	p.max = 5
	for i := 0; i < 40; i++ {
		p.allow(string(rune('a'+i%26)) + "-key")
	}
	p.mu.Lock()
	n := len(p.entries)
	p.mu.Unlock()
	if n > 5 {
		t.Fatalf("entries = %d, want <= cap 5", n)
	}
	// Expired entries are stripped even below the cap once the TTL passes.
	p.mu.Lock()
	for _, e := range p.entries {
		e.last = time.Now().Add(-2 * chatPolicyIdleTTL)
	}
	p.mu.Unlock()
	p.allow("brand-new-key")
	p.mu.Lock()
	n = len(p.entries)
	p.mu.Unlock()
	if n != 1 {
		t.Fatalf("stale entries not stripped on access: %d left", n)
	}
}

func TestRetryAfterSeconds(t *testing.T) {
	for _, tc := range []struct {
		d    time.Duration
		want string
	}{
		{0, "1"},
		{1500 * time.Millisecond, "2"},
		{60 * time.Second, "60"},
	} {
		if got := retryAfterSeconds(tc.d); got != tc.want {
			t.Fatalf("retryAfterSeconds(%v) = %q, want %q", tc.d, got, tc.want)
		}
	}
}
