// Package model defines the shared JSON schema (Track, Playlist, Playback, Room)
// that is byte-compatible with the macOS client's library/config files
// (MacOS/Sources/SoundLink/Models.swift). Field names and formats must stay in sync.
package model

import (
	"encoding/json"
	"fmt"
	"strings"
	"time"
)

// Status of the room transport.
const (
	StatusPlaying = "playing"
	StatusPaused  = "paused"
	StatusStopped = "stopped"
)

// Track mirrors the client `Track` struct. Pointers are used for optional
// fields so they can be omitted, matching Swift's encodeIfPresent behavior.
type Track struct {
	ID           string     `json:"id"`
	Title        string     `json:"title"`
	Artist       string     `json:"artist"`
	Duration     *float64   `json:"duration,omitempty"`
	SourceURL    string     `json:"sourceURL"`
	StreamURL    *string    `json:"streamURL,omitempty"`
	ThumbnailURL *string    `json:"thumbnailURL,omitempty"`
	Source       *string    `json:"source,omitempty"`
	IsDirect     bool       `json:"isDirect"`
	AddedAt      *time.Time `json:"addedAt,omitempty"`
}

// Playlist mirrors the client `Playlist` struct (membership only).
type Playlist struct {
	ID        string     `json:"id"`
	Name      string     `json:"name"`
	TrackIDs  []string   `json:"trackIDs"`
	CreatedAt *time.Time `json:"createdAt,omitempty"`
}

// Playback is the room transport snapshot. Position is valid at UpdatedAt
// (unix milliseconds, server wall clock); live position is derived client-side:
// position + (serverNow - updatedAt)/1000 while status == playing and the room
// is awake.
type Playback struct {
	TrackID   string  `json:"trackID,omitempty"`
	Status    string  `json:"status"`
	Position  float64 `json:"position"`
	UpdatedAt int64   `json:"updatedAt"`
	Repeat    bool    `json:"repeat"`
	// ShuffleOrder is the active shuffle permutation (shuffle-and-play). The
	// visible queue keeps its original order; Next/Previous/end-of-track walk
	// this sequence instead. Empty means normal queue order.
	ShuffleOrder []string `json:"shuffleOrder,omitempty"`
}

// Room is the wire representation of a room. The persisted form (room.doc)
// embeds this plus secrets; see the room package.
type Room struct {
	ID            string    `json:"id"`
	Name          string    `json:"name"`
	CreatedAt     time.Time `json:"createdAt"`
	Collaborative bool      `json:"collaborative"`
	Tracks        []Track   `json:"tracks"`
	Queue         []string  `json:"queue"`
	Playback      Playback  `json:"playback"`
}

// ConfigEnvelope is the `.link`/library exchange format shared with the client
// (see ConfigTransfer.swift). Decoded leniently: playlists optional, dates
// accepted with or without fractional seconds, bare arrays handled separately.
type ConfigEnvelope struct {
	Format     string     `json:"format"`
	Version    int        `json:"version"`
	ExportKind string     `json:"exportKind,omitempty"`
	Tracks     []Track    `json:"tracks"`
	Playlists  []Playlist `json:"playlists,omitempty"`
}

// ParseTime accepts the ISO 8601 variants produced by the Swift client
// (fractional seconds present or absent, 'Z' or offsets).
func ParseTime(s string) (time.Time, error) {
	s = strings.TrimSpace(s)
	if s == "" {
		return time.Time{}, fmt.Errorf("empty time")
	}
	layouts := []string{
		time.RFC3339Nano,
		time.RFC3339,
		"2006-01-02T15:04:05",
	}
	for _, l := range layouts {
		if t, err := time.Parse(l, s); err == nil {
			return t, nil
		}
	}
	return time.Time{}, fmt.Errorf("unsupported time format: %q", s)
}

// UnmarshalJSON for Track: tolerant about id/title/addedAt like the Swift decoder,
// but keeps sourceURL required (a track without a source can never stream).
func (t *Track) UnmarshalJSON(data []byte) error {
	type raw struct {
		ID           string           `json:"id"`
		Title        string           `json:"title"`
		Artist       string           `json:"artist"`
		Duration     *float64         `json:"duration"`
		SourceURL    *string          `json:"sourceURL"`
		StreamURL    *string          `json:"streamURL"`
		ThumbnailURL *string          `json:"thumbnailURL"`
		Source       *string          `json:"source"`
		IsDirect     *bool            `json:"isDirect"`
		AddedAt      *json.RawMessage `json:"addedAt"`
	}
	var r raw
	if err := json.Unmarshal(data, &r); err != nil {
		return err
	}
	if r.SourceURL == nil || strings.TrimSpace(*r.SourceURL) == "" {
		return fmt.Errorf("track without sourceURL")
	}
	*t = Track{
		ID:           r.ID,
		Title:        r.Title,
		Artist:       r.Artist,
		Duration:     r.Duration,
		SourceURL:    strings.TrimSpace(*r.SourceURL),
		StreamURL:    r.StreamURL,
		ThumbnailURL: r.ThumbnailURL,
		Source:       r.Source,
		IsDirect:     r.IsDirect != nil && *r.IsDirect,
	}
	if r.AddedAt != nil {
		var s string
		if err := json.Unmarshal(*r.AddedAt, &s); err == nil {
			if ts, terr := ParseTime(s); terr == nil {
				t.AddedAt = &ts
			}
		}
	}
	return nil
}
