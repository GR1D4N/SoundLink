// Package ids mints and validates the opaque public identifiers used by rooms,
// streams and capability tokens.
package ids

import (
	"crypto/rand"
	"strings"
)

// Alphabet is the base62 symbol set shared by every public id and secret.
const Alphabet = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"

// rejectionLimit is the largest multiple of len(Alphabet) that fits in a byte.
// Bytes at or above it are discarded so every symbol is equally likely.
const rejectionLimit = 256 - 256%len(Alphabet)

// New returns n random characters from Alphabet using the CSPRNG. It panics if
// the system entropy source is unavailable: the server cannot safely mint
// capability secrets without it.
func New(n int) string {
	if n <= 0 {
		return ""
	}
	out := make([]byte, 0, n)
	buf := make([]byte, n)
	for len(out) < n {
		if _, err := rand.Read(buf); err != nil {
			panic("crypto/rand unavailable: " + err.Error())
		}
		for _, b := range buf {
			if int(b) >= rejectionLimit {
				continue
			}
			out = append(out, Alphabet[int(b)%len(Alphabet)])
			if len(out) == n {
				break
			}
		}
	}
	return string(out)
}

// ValidID reports whether s is exactly n characters from Alphabet.
func ValidID(s string, n int) bool {
	if len(s) != n {
		return false
	}
	for _, c := range s {
		if !strings.ContainsRune(Alphabet, c) {
			return false
		}
	}
	return true
}
