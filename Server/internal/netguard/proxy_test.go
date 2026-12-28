package netguard

import (
	"bufio"
	"context"
	"crypto/tls"
	"errors"
	"fmt"
	"net"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"
	"time"
)

func startProxy(t *testing.T, allowPrivate bool) *GuardProxy {
	t.Helper()
	gp, err := StartGuardProxy(allowPrivate)
	if err != nil {
		t.Fatalf("StartGuardProxy(%v): %v", allowPrivate, err)
	}
	t.Cleanup(gp.Close)
	if !strings.HasPrefix(gp.URL(), "http://127.0.0.1:") {
		t.Fatalf("URL() = %q, want an http://127.0.0.1 endpoint", gp.URL())
	}
	return gp
}

func proxyClient(t *testing.T, gp *GuardProxy, insecureTLS bool) *http.Client {
	t.Helper()
	u, err := url.Parse(gp.URL())
	if err != nil {
		t.Fatal(err)
	}
	tr := &http.Transport{
		Proxy:             http.ProxyURL(u),
		TLSClientConfig:   &tls.Config{InsecureSkipVerify: insecureTLS},
		ForceAttemptHTTP2: false,
	}
	c := &http.Client{Transport: tr, Timeout: 20 * time.Second}
	t.Cleanup(c.CloseIdleConnections)
	return c
}

// (a) Plain absolute-URI requests flow through an allowPrivate proxy: headers
// and body are copied both ways.
func TestGuardProxyForwardPlain(t *testing.T) {
	var gotCustom, gotUA string
	backend := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		gotCustom = r.Header.Get("X-Custom")
		gotUA = r.Header.Get("User-Agent")
		if r.URL.Path != "/track.mp3" {
			t.Errorf("backend path = %q", r.URL.Path)
		}
		w.Header().Set("X-Reply", "from-backend")
		w.Header().Set("Content-Type", "audio/mpeg")
		fmt.Fprint(w, "hello backend")
	}))
	defer backend.Close()

	gp := startProxy(t, true)
	c := proxyClient(t, gp, false)
	req, err := http.NewRequest(http.MethodGet, backend.URL+"/track.mp3", nil)
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("X-Custom", "kept")
	req.Header.Set("User-Agent", "yt-dlp-test")
	resp, err := c.Do(req)
	if err != nil {
		t.Fatalf("GET through proxy: %v", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("status = %d, want 200", resp.StatusCode)
	}
	buf := make([]byte, 64)
	n, _ := resp.Body.Read(buf)
	if string(buf[:n]) != "hello backend" {
		t.Fatalf("body = %q", buf[:n])
	}
	if resp.Header.Get("X-Reply") != "from-backend" || resp.Header.Get("Content-Type") != "audio/mpeg" {
		t.Fatalf("response headers not copied: %v", resp.Header)
	}
	if gotCustom != "kept" || gotUA != "yt-dlp-test" {
		t.Fatalf("request headers not forwarded: custom=%q ua=%q", gotCustom, gotUA)
	}
	if strings.HasPrefix(resp.Header.Get("Connection"), "close") {
		t.Fatal("hop-by-hop Connection leaked through the proxy")
	}
}

// Plain requests are guarded too: with allowPrivate=false a loopback backend
// must be refused (403) even through the proxy.
func TestGuardProxyForwardBlocksPrivate(t *testing.T) {
	backend := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		t.Error("blocked backend was reached")
	}))
	defer backend.Close()

	gp := startProxy(t, false)
	resp, err := proxyClient(t, gp, false).Get(backend.URL + "/x")
	if err != nil {
		t.Fatalf("request through proxy: %v", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusForbidden {
		t.Fatalf("status = %d, want 403", resp.StatusCode)
	}
}

// (b) CONNECT tunnels work: the TLS endpoint lives on loopback, which only an
// allowPrivate proxy may dial; the tunnel must carry a full TLS exchange.
func TestGuardProxyConnectTunnel(t *testing.T) {
	backend := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		fmt.Fprint(w, "secure payload")
	}))
	defer backend.Close()

	gp := startProxy(t, true)
	// InsecureSkipVerify: httptest uses a self-signed cert; the point of the
	// test is the tunnel, not certificate trust.
	resp, err := proxyClient(t, gp, true).Get(backend.URL + "/stream")
	if err != nil {
		t.Fatalf("https GET through CONNECT tunnel: %v", err)
	}
	defer resp.Body.Close()
	buf := make([]byte, 64)
	n, _ := resp.Body.Read(buf)
	if resp.StatusCode != http.StatusOK || string(buf[:n]) != "secure payload" {
		t.Fatalf("tunnel response: %d %q", resp.StatusCode, buf[:n])
	}
}

// (c) Guarded mode refuses CONNECT to loopback/private targets — by literal IP
// and by a name resolving to loopback ("localhost") — with 403, and the
// refused targets must never be dialed.
func TestGuardProxyConnectBlocksPrivate(t *testing.T) {
	// Dummy origin: nothing may ever connect to it in guarded mode.
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	accepted := make(chan struct{}, 16)
	go func() {
		for {
			conn, err := ln.Accept()
			if err != nil {
				return
			}
			select {
			case accepted <- struct{}{}:
			default:
			}
			conn.Close()
		}
	}()
	dummyPort := ln.Addr().(*net.TCPAddr).Port

	gp := startProxy(t, false)
	addr := strings.TrimPrefix(gp.URL(), "http://")
	targets := []string{
		fmt.Sprintf("127.0.0.1:%d", dummyPort),
		fmt.Sprintf("localhost:%d", dummyPort),
		fmt.Sprintf("[::1]:%d", dummyPort),
		"10.0.0.1:80",
		"169.254.169.254:80",
	}
	for _, target := range targets {
		status := connectProbe(t, addr, target)
		if status != http.StatusForbidden {
			t.Errorf("CONNECT %s: status = %d, want 403", target, status)
		}
	}
	select {
	case <-accepted:
		t.Fatal("dummy origin was dialed despite the 403")
	case <-time.After(150 * time.Millisecond):
	}
}

// connectProbe sends a raw CONNECT through the proxy and returns the status
// line code.
func connectProbe(t *testing.T, proxyAddr, target string) int {
	t.Helper()
	conn, err := net.DialTimeout("tcp", proxyAddr, 5*time.Second)
	if err != nil {
		t.Fatalf("dial proxy: %v", err)
	}
	defer conn.Close()
	conn.SetDeadline(time.Now().Add(5 * time.Second))
	if _, err := fmt.Fprintf(conn, "CONNECT %s HTTP/1.1\r\nHost: %s\r\n\r\n", target, target); err != nil {
		t.Fatalf("write CONNECT %s: %v", target, err)
	}
	resp, err := http.ReadResponse(bufio.NewReader(conn), &http.Request{Method: http.MethodConnect, URL: &url.URL{Opaque: target}, Host: target})
	if err != nil {
		t.Fatalf("read CONNECT %s response: %v", target, err)
	}
	defer resp.Body.Close()
	return resp.StatusCode
}

// (d) The exported resolve helpers used by the CONNECT path.
func TestResolvePublic(t *testing.T) {
	cases := []struct {
		addr         string
		allowPrivate bool
		want         []string
		blocked      bool // error wraps ErrBlockedSource
	}{
		{"8.8.8.8:443", false, []string{"8.8.8.8:443"}, false},
		{"[2606:4700:4700::1111]:443", false, []string{"[2606:4700:4700::1111]:443"}, false},
		{"[::ffff:8.8.8.8]:443", false, []string{"8.8.8.8:443"}, false}, // mapped form is judged by its IPv4
		{"127.0.0.1:80", false, nil, true},
		{"127.255.255.254:8080", false, nil, true},
		{"10.0.0.1:8080", false, nil, true},
		{"192.168.1.5:443", false, nil, true},
		{"169.254.169.254:80", false, nil, true},
		{"[::1]:80", false, nil, true},
		{"[fc00::1]:443", false, nil, true},
		{"[::ffff:127.0.0.1]:443", false, nil, true},
		// allowPrivate keeps every literal (dev/LAN installs).
		{"127.0.0.1:80", true, []string{"127.0.0.1:80"}, false},
		{"10.0.0.1:8080", true, []string{"10.0.0.1:8080"}, false},
		{"[::1]:631", true, []string{"[::1]:631"}, false},
	}
	for _, c := range cases {
		got, err := ResolvePublic(context.Background(), c.addr, c.allowPrivate)
		if err != nil {
			if !c.blocked || !errors.Is(err, ErrBlockedSource) {
				t.Errorf("ResolvePublic(%q, %v) = err %v, want blocked=%v", c.addr, c.allowPrivate, err, c.blocked)
			}
			continue
		}
		if c.blocked {
			t.Errorf("ResolvePublic(%q, %v) = %v, want ErrBlockedSource", c.addr, c.allowPrivate, got)
			continue
		}
		if len(got) != len(c.want) {
			t.Errorf("ResolvePublic(%q, %v) = %v, want %v", c.addr, c.allowPrivate, got, c.want)
			continue
		}
		for i := range got {
			if got[i] != c.want[i] {
				t.Errorf("ResolvePublic(%q, %v) = %v, want %v", c.addr, c.allowPrivate, got, c.want)
				break
			}
		}
	}
	// A missing port is a usage error, not a policy block.
	if _, err := ResolvePublic(context.Background(), "8.8.8.8", false); err == nil || errors.Is(err, ErrBlockedSource) {
		t.Errorf("ResolvePublic(\"8.8.8.8\", false) = %v, want plain error", err)
	}
}

// GuardIPs carries the multi-A-record policy: any private record poisons the
// whole answer (that is what a rebinding probe looks like), while an
// all-public set keeps resolver order.
func TestGuardIPs(t *testing.T) {
	public := net.ParseIP("8.8.8.8")
	public6 := net.ParseIP("2606:4700:4700::1111")
	loop := net.ParseIP("127.0.0.1")
	priv := net.ParseIP("192.168.0.1")

	got, err := GuardIPs("ok.example", []net.IP{public, public6}, false)
	if err != nil || len(got) != 2 || !got[0].Equal(public) || !got[1].Equal(public6) {
		t.Errorf("all-public: got %v err %v", got, err)
	}
	// Mixed public+private answer: refused as a whole, in either order.
	if _, err := GuardIPs("evil.example", []net.IP{public, loop}, false); !errors.Is(err, ErrBlockedSource) {
		t.Errorf("mixed public/loopback: err = %v, want ErrBlockedSource", err)
	}
	if _, err := GuardIPs("evil.example", []net.IP{priv, public}, false); !errors.Is(err, ErrBlockedSource) {
		t.Errorf("mixed private/public: err = %v, want ErrBlockedSource", err)
	}
	if _, err := GuardIPs("zero.example", nil, false); !errors.Is(err, ErrBlockedSource) {
		t.Errorf("empty answer: err = %v, want ErrBlockedSource", err)
	}
	if _, err := GuardIPs("zero.example", nil, true); !errors.Is(err, ErrBlockedSource) {
		t.Errorf("empty answer (allowPrivate): err = %v, want ErrBlockedSource", err)
	}
	got, err = GuardIPs("dev.example", []net.IP{loop, priv}, true)
	if err != nil || len(got) != 2 {
		t.Errorf("allowPrivate must keep private addresses: got %v err %v", got, err)
	}
}
