package extract

import (
	"context"
	"net/http"
	"net/http/httptest"
	"testing"
)

// Config links without a JSON content type are sniffed by their first byte,
// matching the desktop client's importer.
func TestExtractConfigWithoutJSONContentType(t *testing.T) {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /share", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "text/plain")
		_, _ = w.Write([]byte(`{"format":"soundlink","version":1,"exportKind":"library",
		  "tracks":[
		    {"id":"a","title":"A","sourceURL":"https://x/a.mp3","isDirect":true},
		    {"id":"l","title":"Local","sourceURL":"/Users/me/a.mp3","isDirect":true,"source":"Local"}
		  ],
		  "playlists":[{"id":"p","name":"Mix","trackIDs":["a","l"]}]}`))
	})
	srv := httptest.NewServer(mux)
	defer srv.Close()

	e := New("", 10)
	res, err := e.Extract(context.Background(), srv.URL+"/share")
	if err != nil {
		t.Fatal(err)
	}
	if len(res.Tracks) != 1 || res.Tracks[0].Title != "A" {
		t.Fatalf("sniffed config: %+v", res.Tracks)
	}
}
