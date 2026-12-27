package model_test

import (
	"encoding/json"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"testing"
	"time"

	"soundlink/server/internal/model"
)

// jsonKeys marshals v and returns its top-level object keys, sorted.
func jsonKeys(t *testing.T, v any) []string {
	t.Helper()
	raw, err := json.Marshal(v)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	var obj map[string]json.RawMessage
	if err := json.Unmarshal(raw, &obj); err != nil {
		t.Fatalf("unmarshal object: %v", err)
	}
	keys := make([]string, 0, len(obj))
	for k := range obj {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return keys
}

func assertKeys(t *testing.T, got []string, want ...string) {
	t.Helper()
	sort.Strings(want)
	if !slices.Equal(got, want) {
		t.Fatalf("JSON keys = %v, want %v", got, want)
	}
}

// TestTrackJSONSchema pins the wire contract shared with the Swift client
// (MacOS/Sources/SoundLink/Models.swift). testdata/track.json is the reference
// payload; every field must survive a decode/encode round-trip unchanged.
func TestTrackJSONSchema(t *testing.T) {
	raw, err := os.ReadFile(filepath.Join("testdata", "track.json"))
	if err != nil {
		t.Fatal(err)
	}
	var tr model.Track
	if err := json.Unmarshal(raw, &tr); err != nil {
		t.Fatalf("unmarshal track: %v", err)
	}

	if tr.ID != "11111111-1111-4111-8111-111111111111" {
		t.Errorf("id = %q", tr.ID)
	}
	if tr.Title != "T" {
		t.Errorf("title = %q", tr.Title)
	}
	if tr.Artist != "A" {
		t.Errorf("artist = %q", tr.Artist)
	}
	if tr.Duration == nil || *tr.Duration != 12.5 {
		t.Errorf("duration = %v", tr.Duration)
	}
	if tr.SourceURL != "https://example.com/a.mp3" {
		t.Errorf("sourceURL = %q", tr.SourceURL)
	}
	if tr.StreamURL == nil || *tr.StreamURL != "https://cdn.example.com/a.mp3" {
		t.Errorf("streamURL = %v", tr.StreamURL)
	}
	if tr.ThumbnailURL == nil || *tr.ThumbnailURL != "https://cdn.example.com/a.jpg" {
		t.Errorf("thumbnailURL = %v", tr.ThumbnailURL)
	}
	if tr.Source == nil || *tr.Source != "Direct" {
		t.Errorf("source = %v", tr.Source)
	}
	if !tr.IsDirect {
		t.Error("isDirect = false")
	}
	wantAdded, err := model.ParseTime("2026-12-27T07:08:21.352Z")
	if err != nil {
		t.Fatal(err)
	}
	if tr.AddedAt == nil || !tr.AddedAt.Equal(wantAdded) {
		t.Errorf("addedAt = %v, want %v", tr.AddedAt, wantAdded)
	}

	assertKeys(t, jsonKeys(t, tr),
		"id", "title", "artist", "duration", "sourceURL", "streamURL",
		"thumbnailURL", "source", "isDirect", "addedAt")

	// The timestamp keeps its exact wire representation after a round-trip.
	encoded, err := json.Marshal(tr)
	if err != nil {
		t.Fatal(err)
	}
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(encoded, &fields); err != nil {
		t.Fatal(err)
	}
	if got := string(fields["addedAt"]); got != `"2026-12-27T07:08:21.352Z"` {
		t.Errorf("addedAt wire value = %s", got)
	}
}

func TestTrackSourceURLRequired(t *testing.T) {
	var tr model.Track
	if err := json.Unmarshal([]byte(`{"title":"x","artist":"a"}`), &tr); err == nil {
		t.Fatal("track without sourceURL accepted")
	}
	if err := json.Unmarshal([]byte(`{"sourceURL":"   "}`), &tr); err == nil {
		t.Fatal("blank sourceURL accepted")
	}
}

func TestTrackOptionalFieldsMayBeAbsent(t *testing.T) {
	var tr model.Track
	if err := json.Unmarshal([]byte(`{"sourceURL":"https://example.com/a.mp3"}`), &tr); err != nil {
		t.Fatalf("minimal track rejected: %v", err)
	}
	if tr.Duration != nil || tr.StreamURL != nil || tr.ThumbnailURL != nil || tr.Source != nil || tr.AddedAt != nil {
		t.Fatalf("optional fields not left nil: %+v", tr)
	}
	if tr.IsDirect {
		t.Fatal("isDirect defaults to true")
	}
}

func TestPlaybackJSONSchema(t *testing.T) {
	raw := []byte(`{"trackID":"t1","status":"playing","position":12.5,"updatedAt":1766828901352,"repeat":true,"shuffleOrder":["t2","t1"]}`)
	var pb model.Playback
	if err := json.Unmarshal(raw, &pb); err != nil {
		t.Fatalf("unmarshal playback: %v", err)
	}
	if pb.TrackID != "t1" || pb.Status != model.StatusPlaying || pb.Position != 12.5 ||
		pb.UpdatedAt != 1766828901352 || !pb.Repeat {
		t.Fatalf("playback = %+v", pb)
	}
	if !slices.Equal(pb.ShuffleOrder, []string{"t2", "t1"}) {
		t.Fatalf("shuffleOrder = %v", pb.ShuffleOrder)
	}

	assertKeys(t, jsonKeys(t, pb), "trackID", "status", "position", "updatedAt", "repeat", "shuffleOrder")

	encoded, err := json.Marshal(pb)
	if err != nil {
		t.Fatal(err)
	}
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(encoded, &fields); err != nil {
		t.Fatal(err)
	}
	if got := string(fields["updatedAt"]); got != "1766828901352" {
		t.Fatalf("updatedAt wire value = %s, want unix milliseconds", got)
	}
}

// TestRoomJSONSchema pins the public room document. model.Room has no
// localFiles field: local files travel as track sourceURLs (uploaded through
// the room proxy), never as room metadata.
func TestRoomJSONSchema(t *testing.T) {
	created := time.Date(2026, 12, 27, 7, 8, 21, 352_000_000, time.UTC)
	rm := model.Room{
		ID:            "AbCdEf123456",
		Name:          "Room",
		CreatedAt:     created,
		Collaborative: true,
		Tracks: []model.Track{{
			ID:        "t1",
			Title:     "T",
			SourceURL: "https://example.com/a.mp3",
			IsDirect:  true,
		}},
		Queue:    []string{"t1"},
		Playback: model.Playback{TrackID: "t1", Status: model.StatusPlaying},
	}

	assertKeys(t, jsonKeys(t, rm),
		"id", "name", "createdAt", "collaborative", "tracks", "queue", "playback")

	encoded, err := json.Marshal(rm)
	if err != nil {
		t.Fatal(err)
	}
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(encoded, &fields); err != nil {
		t.Fatal(err)
	}
	if got := string(fields["createdAt"]); got != `"2026-12-27T07:08:21.352Z"` {
		t.Fatalf("createdAt wire value = %s", got)
	}

	var back model.Room
	if err := json.Unmarshal(encoded, &back); err != nil {
		t.Fatalf("round-trip: %v", err)
	}
	if back.ID != rm.ID || back.Name != rm.Name || !back.CreatedAt.Equal(created) ||
		!back.Collaborative || len(back.Tracks) != 1 || len(back.Queue) != 1 ||
		back.Playback.Status != model.StatusPlaying {
		t.Fatalf("round-trip mismatch: %+v", back)
	}
}
