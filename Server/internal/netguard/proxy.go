// proxy.go implements the loopback forward proxy that brings yt-dlp (and any
// other external tool that opens its own sockets and resolves DNS itself)
// under the same SSRF policy this package enforces for Go clients.

package netguard

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"strings"
	"sync"
	"time"
)

// tunnelDialTimeout bounds DNS resolution and connection setup of one CONNECT
// target. It deliberately does not limit the tunnel itself: CONNECT carries
// long media downloads and must stay open until either peer hangs up.
const tunnelDialTimeout = 15 * time.Second

// hopByHopHeaders are the connection-scoped headers RFC 9110 forbids a proxy
// to forward: they describe one transport hop, not the end-to-end exchange.
// Anything additionally listed in a "Connection" header is stripped by the Go
// HTTP stack before the request reaches the handler.
var hopByHopHeaders = []string{
	"Connection",
	"Proxy-Connection",
	"Proxy-Authenticate",
	"Proxy-Authorization",
	"Keep-Alive",
	"TE",
	"Trailer",
	"Transfer-Encoding",
	"Upgrade",
}

func isHopByHop(name string) bool {
	for _, h := range hopByHopHeaders {
		if strings.EqualFold(name, h) {
			return true
		}
	}
	return false
}

// GuardProxy is an HTTP forward proxy bound to 127.0.0.1 that enforces this
// package's SSRF policy on every connection it makes. Point yt-dlp at it with
// --proxy (see URL) so the tool's own DNS lookups can no longer bypass the
// guarded dialer.
//
// Two request shapes are served:
//
//   - Plain proxied requests (absolute-URI GET/POST/HEAD/…): re-issued
//     through the http.Client from New(allowPrivate), i.e. through
//     guardedDialContext, and copied back minus hop-by-hop headers.
//   - CONNECT: the target name is resolved exactly once via ResolvePublic and
//     the socket is dialed to the concrete validated IP, so a second
//     (rebinding) DNS answer can never swap the destination after the check.
//     With allowPrivate=false a private or mixed public/private address set
//     is refused with 403 before anything is dialed.
type GuardProxy struct {
	listener net.Listener
	server   *http.Server
	client   *http.Client
	dialer   *net.Dialer

	allowPrivate bool
	url          string
}

// StartGuardProxy binds a new guard proxy to an ephemeral loopback port and
// serves it in the background. Close releases the listener.
func StartGuardProxy(allowPrivate bool) (*GuardProxy, error) {
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, fmt.Errorf("netguard: guard proxy listen: %w", err)
	}
	gp := &GuardProxy{
		listener:     ln,
		client:       New(allowPrivate),
		dialer:       &net.Dialer{Timeout: tunnelDialTimeout, KeepAlive: 30 * time.Second},
		allowPrivate: allowPrivate,
		url:          "http://" + ln.Addr().String(),
	}
	// No global read/write timeout: tunnels and forwarded media streams live
	// as long as the tool keeps them open; only header parsing is bounded.
	gp.server = &http.Server{
		Handler:           gp,
		ReadHeaderTimeout: 15 * time.Second,
	}
	go func() {
		// Serve only returns after Close (ErrServerClosed/ErrClosed) or on a
		// permanent accept error, which the loopback listener cannot really
		// produce; either way there is nothing left to do but stop.
		_ = gp.server.Serve(ln)
	}()
	return gp, nil
}

// URL returns the proxy endpoint for a --proxy argument, e.g.
// "http://127.0.0.1:34567".
func (gp *GuardProxy) URL() string { return gp.url }

// Close stops the listener and the proxy server and releases idle upstream
// connections. CONNECT tunnels were hijacked away from http.Server and simply
// run until their peers disconnect — in practice they end when the tool
// process behind them exits.
func (gp *GuardProxy) Close() {
	gp.server.Close()
	gp.listener.Close()
	gp.client.CloseIdleConnections()
}

// ServeHTTP dispatches tunnel and absolute-URI requests.
func (gp *GuardProxy) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.Method == http.MethodConnect {
		gp.handleConnect(w, r)
		return
	}
	gp.forward(w, r)
}

// forward re-issues an absolute-URI request through the guarded client and
// pipes the response back to the caller.
func (gp *GuardProxy) forward(w http.ResponseWriter, r *http.Request) {
	if r.URL.Scheme != "http" && r.URL.Scheme != "https" {
		http.Error(w, "guard proxy: ожидался абсолютный URL http(s)", http.StatusBadRequest)
		return
	}
	req, err := http.NewRequestWithContext(r.Context(), r.Method, r.URL.String(), r.Body)
	if err != nil {
		http.Error(w, "guard proxy: "+err.Error(), http.StatusBadRequest)
		return
	}
	req.ContentLength = r.ContentLength
	copyHeaders(req.Header, r.Header, true)

	resp, err := gp.client.Do(req)
	if err != nil {
		code := http.StatusBadGateway
		if errors.Is(err, ErrBlockedSource) {
			code = http.StatusForbidden
		}
		http.Error(w, "guard proxy: "+err.Error(), code)
		return
	}
	defer resp.Body.Close()
	copyHeaders(w.Header(), resp.Header, false)
	w.WriteHeader(resp.StatusCode)
	_, _ = io.Copy(w, resp.Body)
}

// handleConnect answers CONNECT requests: resolve + validate first, so a
// refused target never opens a socket (no DNS-rebinding window between check
// and connect — the validated IP, not the name, is dialed), then hijack the
// client connection and pump both directions until either side closes.
func (gp *GuardProxy) handleConnect(w http.ResponseWriter, r *http.Request) {
	target := r.Host
	if target == "" && r.URL != nil {
		target = r.URL.Host
	}
	if target == "" {
		http.Error(w, "guard proxy: CONNECT без цели", http.StatusBadRequest)
		return
	}
	backend, err := gp.dialGuarded(r.Context(), target)
	if err != nil {
		code := http.StatusBadGateway
		if errors.Is(err, ErrBlockedSource) {
			code = http.StatusForbidden
		}
		http.Error(w, "guard proxy: "+err.Error(), code)
		return
	}
	hj, ok := w.(http.Hijacker)
	if !ok {
		backend.Close()
		http.Error(w, "guard proxy: hijack недоступен", http.StatusInternalServerError)
		return
	}
	client, _, err := hj.Hijack()
	if err != nil {
		backend.Close()
		return
	}
	if _, err := io.WriteString(client, "HTTP/1.1 200 Connection Established\r\n\r\n"); err != nil {
		client.Close()
		backend.Close()
		return
	}
	go pumpTunnel(client, backend)
}

// dialGuarded resolves target once under the policy and dials the concrete
// validated IP addresses in order until one connects.
func (gp *GuardProxy) dialGuarded(ctx context.Context, target string) (net.Conn, error) {
	// The context bounds resolution and dialing only; an established tunnel
	// must outlive it.
	dialCtx, cancel := context.WithTimeout(ctx, tunnelDialTimeout)
	defer cancel()
	addrs, err := ResolvePublic(dialCtx, target, gp.allowPrivate)
	if err != nil {
		return nil, err
	}
	var lastErr error
	for _, addr := range addrs {
		conn, err := gp.dialer.DialContext(dialCtx, "tcp", addr)
		if err == nil {
			return conn, nil
		}
		lastErr = err
		if dialCtx.Err() != nil {
			return nil, dialCtx.Err()
		}
	}
	return nil, lastErr
}

// pumpTunnel copies bytes in both directions. Either direction ending (peer
// close or error) closes both sockets, which unblocks the other direction, so
// no goroutine outlives the tunnel.
func pumpTunnel(client, backend net.Conn) {
	var wg sync.WaitGroup
	wg.Add(2)
	go func() {
		defer wg.Done()
		_, _ = io.Copy(backend, client)
		backend.Close()
		client.Close()
	}()
	go func() {
		defer wg.Done()
		_, _ = io.Copy(client, backend)
		client.Close()
		backend.Close()
	}()
	wg.Wait()
}

// copyHeaders clones src into dst, skipping hop-by-hop fields (and Host when
// building an outgoing request, where http.NewRequest sets it from the URL).
func copyHeaders(dst, src http.Header, skipHost bool) {
	for name, values := range src {
		if isHopByHop(name) || (skipHost && strings.EqualFold(name, "Host")) {
			continue
		}
		for _, v := range values {
			dst.Add(name, v)
		}
	}
}
