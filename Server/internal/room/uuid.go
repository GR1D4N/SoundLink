package room

import (
	"crypto/rand"
	"encoding/hex"
	"fmt"
)

// newUUID returns a random UUIDv4 string (lowercase, hyphenated).
func newUUID() string {
	b := make([]byte, 16)
	if _, err := rand.Read(b); err != nil {
		panic("crypto/rand unavailable: " + err.Error())
	}
	b[6] = (b[6] & 0x0f) | 0x40 // version 4
	b[8] = (b[8] & 0x3f) | 0x80 // variant 10
	h := hex.EncodeToString(b)
	return fmt.Sprintf("%s-%s-%s-%s-%s", h[0:8], h[8:12], h[12:16], h[16:20], h[20:32])
}

// NewTrackID is exported for callers that mint ids for client-provided tracks.
func NewTrackID() string { return newUUID() }
