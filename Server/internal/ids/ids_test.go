package ids

import (
	"strings"
	"testing"
)

func TestNewFormat(t *testing.T) {
	for _, n := range []int{0, 1, 12, 24, 32} {
		got := New(n)
		if len(got) != n {
			t.Fatalf("New(%d) length = %d", n, len(got))
		}
		if !ValidID(got, n) {
			t.Fatalf("New(%d) = %q, not a valid id", n, got)
		}
	}
	if got := New(-1); got != "" {
		t.Fatalf("New(-1) = %q, want empty", got)
	}
}

func TestNewUniqueness(t *testing.T) {
	const count = 10000
	seen := make(map[string]struct{}, count)
	for i := 0; i < count; i++ {
		id := New(12)
		if len(id) != 12 {
			t.Fatalf("id %q has length %d", id, len(id))
		}
		if _, dup := seen[id]; dup {
			t.Fatalf("duplicate id after %d draws: %q", i, id)
		}
		seen[id] = struct{}{}
	}
}

func TestValidID(t *testing.T) {
	valid := "AbCdEf123456"
	if !ValidID(valid, 12) {
		t.Fatalf("%q rejected", valid)
	}
	bad := []struct {
		name string
		id   string
		n    int
	}{
		{"too short", "AbCdEf12345", 12},
		{"too long", "AbCdEf1234567", 12},
		{"hyphen", "AbCdEf-23456", 12},
		{"underscore", "AbCdEf_23456", 12},
		{"non-ascii", "AbCdEf12345Ж", 12},
		{"space", "AbCdEf 23456", 12},
		{"empty", "", 12},
		{"wrong alphabet case", strings.ToLower("ABCDEFGHIJKL") + "!", 12},
	}
	for _, tc := range bad {
		t.Run(tc.name, func(t *testing.T) {
			if ValidID(tc.id, tc.n) {
				t.Fatalf("%q accepted with n=%d", tc.id, tc.n)
			}
		})
	}
	// The same string is valid for its actual length.
	if !ValidID(valid, len(valid)) {
		t.Fatal("valid id rejected at its own length")
	}
}
