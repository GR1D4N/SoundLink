package ticket

import (
	"encoding/hex"
	"strings"
	"testing"
	"time"
)

const (
	testSecret = "test-secret-key-0123456789abcdef"
	testRoomID = "AbCdEf123456"
	testTrack  = "11111111-1111-4111-8111-111111111111"
	testURI    = "/seg/1.ts"
	refExp     = int64(1700000000)
)

// TestSignAtReference pins the wire format: these values were produced by the
// pre-refactor room/stream implementations and must never change, otherwise
// tickets minted by an old process would be rejected after a deploy.
func TestSignAtReference(t *testing.T) {
	s := New([]byte(testSecret))
	cases := []struct {
		name  string
		parts []string
		want  string
	}{
		{"room", []string{testRoomID, testTrack}, "00957cd6f69568000d5330e8ee53f3b3"},
		{"uri", []string{testRoomID, testTrack, "uri", testURI}, "c8c44b9895c09ecf2d343814d22b78c5"},
		{"stream-live", []string{"stream-live", testRoomID}, "34ab6cc0b80f4d6cb7f58bc2a40d58f3"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			if got := s.signAt(refExp, tc.parts...); got != tc.want {
				t.Fatalf("signature = %q, want %q", got, tc.want)
			}
		})
	}
}

func TestSignAndVerify(t *testing.T) {
	s := New([]byte(testSecret))
	before := time.Now().Add(2 * time.Minute).Unix()
	token, exp := s.Sign(2*time.Minute, testRoomID, testTrack)
	after := time.Now().Add(2 * time.Minute).Unix()
	if exp < before || exp > after {
		t.Fatalf("exp = %d, want within [%d, %d]", exp, before, after)
	}
	if len(token) != 32 {
		t.Fatalf("token length = %d, want 32", len(token))
	}
	if _, err := hex.DecodeString(token); err != nil {
		t.Fatalf("token is not hex: %v", err)
	}
	if !s.Verify(token, exp, testRoomID, testTrack) {
		t.Fatal("fresh token rejected")
	}
	// Grants are lowercased before comparison, so an uppercased token works.
	if !s.Verify(strings.ToUpper(token), exp, testRoomID, testTrack) {
		t.Fatal("uppercased token rejected")
	}
}

func TestVerifyExpiry(t *testing.T) {
	s := New([]byte(testSecret))
	now := time.Now().Unix()
	expired := s.signAt(now-1, testRoomID, testTrack)
	if s.Verify(expired, now-1, testRoomID, testTrack) {
		t.Fatal("expired token accepted")
	}
	future := s.signAt(now+60, testRoomID, testTrack)
	if !s.Verify(future, now+60, testRoomID, testTrack) {
		t.Fatal("future token rejected")
	}
	// The expiry is part of the signed payload: shifting it invalidates the tag.
	if s.Verify(future, now+61, testRoomID, testTrack) {
		t.Fatal("token accepted with a different expiry")
	}
}

func TestVerifyRejectsTampering(t *testing.T) {
	s := New([]byte(testSecret))
	exp := time.Now().Add(time.Minute).Unix()
	token := s.signAt(exp, testRoomID, testTrack)

	tampered := []byte(token)
	if tampered[len(tampered)-1] == '0' {
		tampered[len(tampered)-1] = '1'
	} else {
		tampered[len(tampered)-1] = '0'
	}
	if s.Verify(string(tampered), exp, testRoomID, testTrack) {
		t.Fatal("tampered token accepted")
	}
	if s.Verify(token, exp, "other-room-1", testTrack) {
		t.Fatal("token accepted for a different room id")
	}
	if s.Verify(token, exp, testRoomID, "another-track") {
		t.Fatal("token accepted for a different track id")
	}
	if s.Verify("", exp, testRoomID, testTrack) {
		t.Fatal("empty token accepted")
	}
}

func TestDistinctPartsYieldDistinctTokens(t *testing.T) {
	s := New([]byte(testSecret))
	a := s.signAt(refExp, "a", "bc")
	b := s.signAt(refExp, "ab", "c")
	if a == b {
		t.Fatal("part boundary is not signed: [a bc] and [ab c] collide")
	}
	c := s.signAt(refExp, "a", "bd")
	if a == c {
		t.Fatal("different parts produced the same token")
	}
	if s.signAt(refExp, "a", "bc") != a {
		t.Fatal("signature is not deterministic")
	}
}

func TestURIParts(t *testing.T) {
	s := New([]byte(testSecret))
	token, exp := s.Sign(time.Minute, testRoomID, testTrack, "uri", testURI)
	if !s.Verify(token, exp, testRoomID, testTrack, "uri", testURI) {
		t.Fatal("URI ticket rejected")
	}
	if s.Verify(token, exp, testRoomID, testTrack, "uri", "/seg/2.ts") {
		t.Fatal("URI ticket accepted for another sub-resource")
	}
	if s.Verify(token, exp, testRoomID, testTrack, testURI) {
		t.Fatal("URI ticket accepted without the domain tag")
	}
}

func TestDifferentSecrets(t *testing.T) {
	a := New([]byte(testSecret))
	b := New([]byte("another-secret-key-0123456789abcdef"))
	exp := time.Now().Add(time.Minute).Unix()
	if a.signAt(exp, testRoomID) == b.signAt(exp, testRoomID) {
		t.Fatal("different secrets produced the same token")
	}
}
