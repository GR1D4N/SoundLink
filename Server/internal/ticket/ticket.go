// Package ticket mints and verifies short-lived HMAC bearer tokens. Media
// grants are passed in URLs because players such as AVPlayer cannot attach
// Authorization headers to their requests.
package ticket

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"strings"
	"time"
)

// tokenHexLen is the number of hex characters exposed to clients. The full
// HMAC is 64 characters; the first 128 bits are plenty for a short-lived URL
// grant and keep share links compact.
const tokenHexLen = 32

// Signer signs and verifies tickets with a shared HMAC-SHA256 key.
type Signer struct {
	secret []byte
}

// New returns a Signer bound to secret.
func New(secret []byte) *Signer {
	return &Signer{secret: secret}
}

// Sign returns a ticket for parts with the given lifetime, plus its expiry as
// unix seconds. The signed payload is each part followed by \x00 and the
// big-endian 8-byte expiry.
func (s *Signer) Sign(ttl time.Duration, parts ...string) (token string, exp int64) {
	exp = time.Now().Add(ttl).Unix()
	return s.signAt(exp, parts...), exp
}

// Verify reports whether token matches the signature of parts at exp. Expiry
// keeps the established semantics: a ticket is valid while exp >= now (unix
// seconds), and token matching is constant-time and case-insensitive.
func (s *Signer) Verify(token string, exp int64, parts ...string) bool {
	if exp < time.Now().Unix() {
		return false
	}
	want := s.signAt(exp, parts...)
	return hmac.Equal([]byte(want), []byte(strings.ToLower(token)))
}

// signAt signs parts with an explicit expiry. Sign and Verify share it so the
// byte layout is defined in exactly one place.
func (s *Signer) signAt(exp int64, parts ...string) string {
	mac := hmac.New(sha256.New, s.secret)
	for _, p := range parts {
		mac.Write([]byte(p))
		mac.Write([]byte{0})
	}
	var buf [8]byte
	binary.BigEndian.PutUint64(buf[:], uint64(exp))
	mac.Write(buf[:])
	return hex.EncodeToString(mac.Sum(nil))[:tokenHexLen]
}
