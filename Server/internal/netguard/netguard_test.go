package netguard

import (
	"errors"
	"net"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestIsPublicIP(t *testing.T) {
	cases := []struct {
		ip   string
		want bool
	}{
		{"8.8.8.8", true},
		{"1.1.1.1", true},
		{"2606:4700:4700::1111", true},
		{"127.0.0.1", false},
		{"127.255.255.254", false},
		{"10.0.0.1", false},
		{"172.16.0.1", false},
		{"172.31.255.255", false},
		{"192.168.1.1", false},
		{"169.254.169.254", false},
		{"100.64.0.1", false},
		{"100.127.255.255", false},
		{"0.0.0.0", false},
		{"0.1.2.3", false},
		{"192.0.0.8", false},
		{"192.0.2.1", true}, // documentation range is not in the block list
		{"198.18.0.1", false},
		{"198.19.255.255", false},
		{"224.0.0.1", false},
		{"240.0.0.1", false},
		{"255.255.255.255", false},
		{"::1", false},
		{"::", false},
		{"fe80::1", false},
		{"fc00::1", false},
		{"fd12:3456::1", false},
		{"ff02::1", false},
		{"2001:db8::1", false},
		{"::ffff:127.0.0.1", false},
		{"::ffff:8.8.8.8", true},
		{"not-an-ip", false},
	}
	for _, c := range cases {
		ip := net.ParseIP(c.ip)
		if got := IsPublicIP(ip); got != c.want {
			t.Errorf("IsPublicIP(%q) = %v, want %v", c.ip, got, c.want)
		}
	}
	if IsPublicIP(nil) {
		t.Error("IsPublicIP(nil) = true")
	}
}

func TestClientBlocksPrivateByDefault(t *testing.T) {
	up := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Write([]byte("ok"))
	}))
	defer up.Close()

	for _, raw := range []string{"http://127.0.0.1/", "http://[::1]/", "http://10.0.0.1/", "http://169.254.169.254/"} {
		resp, err := New(false).Get(raw)
		if err == nil {
			resp.Body.Close()
			t.Errorf("GET %s unexpectedly succeeded", raw)
			continue
		}
		if !errors.Is(err, ErrBlockedSource) {
			t.Errorf("GET %s error = %v, want ErrBlockedSource", raw, err)
		}
	}
}

func TestClientAllowPrivate(t *testing.T) {
	up := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Write([]byte("ok"))
	}))
	defer up.Close()

	c := New(true)
	defer c.CloseIdleConnections()
	resp, err := c.Get(up.URL)
	if err != nil {
		t.Fatalf("GET %s: %v", up.URL, err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("status = %d", resp.StatusCode)
	}
}

func TestClientStopsRedirectLoop(t *testing.T) {
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, srv.URL+"/next", http.StatusFound)
	}))
	defer srv.Close()

	c := New(true)
	defer c.CloseIdleConnections()
	resp, err := c.Get(srv.URL)
	if err == nil {
		resp.Body.Close()
		t.Fatal("redirect loop was not stopped")
	}
}

func TestValidateSourceURL(t *testing.T) {
	cases := []struct {
		url          string
		allowPrivate bool
		ok           bool
	}{
		{"https://example.com/audio.mp3", false, true},
		{"https://abc.de/audio.mp3", false, true},
		{"http://8.8.8.8/a.mp3", false, true},
		{"https://[2606:4700:4700::1111]/a", false, true},
		{"https://example.com/x", true, true},
		{"http://localhost/a.mp3", false, false},
		{"http://LOCALHOST./a.mp3", false, false},
		{"http://music.local/a.mp3", false, false},
		{"http://api.internal/a.mp3", false, false},
		{"http://127.0.0.1/a.mp3", false, false},
		{"http://10.0.0.1/a.mp3", false, false},
		{"http://192.168.0.10/a.mp3", false, false},
		{"http://169.254.169.254/latest/meta-data", false, false},
		{"http://[::1]/a.mp3", false, false},
		{"http://[::ffff:127.0.0.1]/a.mp3", false, false},
		{"http://2130706433/a.mp3", false, false},
		{"http://0177.0.0.1/a.mp3", false, false},
		{"http://evil.com@127.0.0.1/a.mp3", false, false},
		{"ftp://example.com/a.mp3", false, false},
		{"http:///nohost.mp3", false, false},
		{"", false, false},
		// Explicit opt-in for local sources (dev/LAN installs).
		{"http://localhost/a.mp3", true, true},
		{"http://127.0.0.1/a.mp3", true, true},
	}
	for _, c := range cases {
		err := ValidateSourceURL(c.url, c.allowPrivate)
		if c.ok && err != nil {
			t.Errorf("ValidateSourceURL(%q, %v) = %v, want nil", c.url, c.allowPrivate, err)
		}
		if !c.ok {
			if err == nil {
				t.Errorf("ValidateSourceURL(%q, %v) = nil, want error", c.url, c.allowPrivate)
			} else if !errors.Is(err, ErrBlockedSource) {
				t.Errorf("ValidateSourceURL(%q, %v) = %v, want ErrBlockedSource", c.url, c.allowPrivate, err)
			}
		}
	}
}
