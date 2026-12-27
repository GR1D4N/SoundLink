package extract

import "testing"

// A config with several playlists is merged into one ordered list: playlists
// in file order, shared tracks once, library-only tracks behind them.
func TestParseConfigMergesPlaylists(t *testing.T) {
	e := New("", 10)
	body := `{"format":"soundlink","version":1,"exportKind":"library",
	  "tracks":[
	    {"id":"a","title":"A","sourceURL":"https://x/a.mp3","isDirect":true},
	    {"id":"b","title":"B","sourceURL":"https://x/b.mp3","isDirect":true},
	    {"id":"c","title":"C","sourceURL":"https://x/c.mp3","isDirect":true},
	    {"id":"d","title":"D","sourceURL":"https://x/d.mp3","isDirect":true}
	  ],
	  "playlists":[
	    {"id":"p1","name":"Первый","trackIDs":["b","a"]},
	    {"id":"p2","name":"Второй","trackIDs":["c","a"]}
	  ]}`
	res, err := e.ParseConfig([]byte(body))
	if err != nil {
		t.Fatal(err)
	}
	if res.PlaylistName != "Первый" {
		t.Fatalf("playlist name: %q", res.PlaylistName)
	}
	got := make([]string, len(res.Tracks))
	for i, tr := range res.Tracks {
		got[i] = tr.Title
	}
	want := []string{"B", "A", "C", "D"}
	if len(got) != len(want) {
		t.Fatalf("tracks: %v", got)
	}
	for i := range want {
		if got[i] != want[i] {
			t.Fatalf("order: got %v, want %v", got, want)
		}
	}
}

// Rooms live on the server: local paths in an imported config are dropped.
func TestParseConfigDropsLocalTracks(t *testing.T) {
	e := New("", 10)
	body := `{"format":"soundlink","version":1,"exportKind":"library",
	  "tracks":[
	    {"id":"a","title":"Remote","sourceURL":"https://x/a.mp3","isDirect":true},
	    {"id":"l1","title":"Path","sourceURL":"/Users/me/Music/song.mp3","isDirect":true,"source":"Local"},
	    {"id":"l2","title":"FileURL","sourceURL":"file:///Users/me/Music/other.mp3","isDirect":true,"source":"Local"}
	  ],
	  "playlists":[{"id":"p1","name":"Микс","trackIDs":["a","l1","l2"]}]}`
	res, err := e.ParseConfig([]byte(body))
	if err != nil {
		t.Fatal(err)
	}
	if len(res.Tracks) != 1 || res.Tracks[0].Title != "Remote" {
		t.Fatalf("local tracks must be dropped: %+v", res.Tracks)
	}

	// A config made only of local tracks yields a clear "nothing playable".
	localOnly := `[{"id":"l","title":"Path","sourceURL":"/Users/me/song.mp3"}]`
	if _, err := e.ParseConfig([]byte(localOnly)); err == nil {
		t.Fatal("expected an error for a local-only config")
	}
}
