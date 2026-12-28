package server

import (
	"fmt"
	"testing"
	"time"
)

// The limiter window refills once the period elapses; inside the period the
// per-key counter caps at limit.
func TestRateLimiterWindowRefill(t *testing.T) {
	l := newRateLimiterWithCap(2, 60*time.Millisecond, 16)
	for i := 0; i < 2; i++ {
		if !l.Allow("k") {
			t.Fatalf("call %d inside the limit must be allowed", i+1)
		}
	}
	if l.Allow("k") {
		t.Fatal("third call inside the window must be rate limited")
	}
	if !l.Allow("other") {
		t.Fatal("each key carries its own budget")
	}
	time.Sleep(80 * time.Millisecond) // window rolls over
	if !l.Allow("k") {
		t.Fatal("expired window must refill the budget")
	}
}

// The stale-key sweep runs every period (not every 10 periods): after one
// period of quiet a fresh call must find the map purged.
func TestRateLimiterGCEveryPeriod(t *testing.T) {
	l := newRateLimiterWithCap(10, 50*time.Millisecond, 1000)
	for i := 0; i < 10; i++ {
		l.Allow(fmt.Sprintf("k%d", i))
	}
	time.Sleep(80 * time.Millisecond)
	l.Allow("fresh")
	l.mu.Lock()
	size := len(l.seen)
	l.mu.Unlock()
	if size != 1 {
		t.Fatalf("stale keys must be GC'd on the period cadence, map holds %d", size)
	}
}

// At the cap a new key must be admitted: expired windows are purged first.
func TestRateLimiterCapPurgesStale(t *testing.T) {
	l := newRateLimiterWithCap(10, 50*time.Millisecond, 4)
	for i := 0; i < 4; i++ {
		l.Allow(fmt.Sprintf("k%d", i))
	}
	l.mu.Lock()
	if len(l.seen) != 4 {
		l.mu.Unlock()
		t.Fatalf("want 4 tracked keys, got %d", len(l.seen))
	}
	l.mu.Unlock()
	time.Sleep(80 * time.Millisecond) // all windows expire
	if !l.Allow("fresh") {
		t.Fatal("new key at cap must be admitted")
	}
	l.mu.Lock()
	defer l.mu.Unlock()
	if len(l.seen) > 4 {
		t.Fatalf("cap exceeded: %d keys", len(l.seen))
	}
	if _, ok := l.seen["k0"]; ok {
		t.Fatal("stale key survived the overflow purge")
	}
}

// With every window still fresh, the overflow evicts the oldest quarter by
// bucket.window and keeps the recent keys.
func TestRateLimiterCapEvictsOldest(t *testing.T) {
	l := newRateLimiterWithCap(10, time.Hour, 4)
	for i := 0; i < 4; i++ {
		l.Allow(fmt.Sprintf("k%d", i))
		time.Sleep(time.Millisecond) // strictly order the windows
	}
	if !l.Allow("fresh") {
		t.Fatal("overflow key must be admitted after eviction")
	}
	l.mu.Lock()
	defer l.mu.Unlock()
	if len(l.seen) > 4 {
		t.Fatalf("cap exceeded: %d keys", len(l.seen))
	}
	if _, ok := l.seen["k0"]; ok {
		t.Fatal("oldest key was not evicted")
	}
	for _, k := range []string{"k1", "k2", "k3", "fresh"} {
		if _, ok := l.seen[k]; !ok {
			t.Fatalf("recent key %q must survive a 25%% eviction", k)
		}
	}
}

// A sustained key flood never grows the map past the cap.
func TestRateLimiterCapBoundsFlood(t *testing.T) {
	l := newRateLimiterWithCap(5, time.Hour, 100)
	for i := 0; i < 5000; i++ {
		l.Allow(fmt.Sprintf("ip-%d", i))
	}
	l.mu.Lock()
	size := len(l.seen)
	l.mu.Unlock()
	if size > 100 {
		t.Fatalf("flood grew the map to %d keys, cap is 100", size)
	}
}

// The production constructor uses the hard 100k memory ceiling.
func TestRateLimiterDefaultCap(t *testing.T) {
	if got := newRateLimiter(1, time.Minute).cap; got != rateLimiterCap {
		t.Fatalf("default cap = %d, want %d", got, rateLimiterCap)
	}
}
