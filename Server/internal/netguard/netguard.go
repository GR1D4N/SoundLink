// Package netguard builds outbound HTTP clients that refuse to talk to
// private, loopback and link-local addresses. Every fetch the server makes on
// behalf of a user (stream proxy, HLS sub-resources, probes, extractors) goes
// through such a client, so a user-supplied URL cannot be used to reach the
// host's own services or the local network (SSRF).
//
// The guard is enforced in DialContext: the host name is resolved once and the
// connection is made to the concrete public IP, which also defeats DNS
// rebinding (a name that later resolves to 127.0.0.1 is never dialed again).
// Redirects are re-dialed through the same dialer and are capped at 10.
package netguard

import (
	"context"
	"errors"
	"fmt"
	"net"
	"net/http"
	"net/url"
	"strings"
	"time"
)

// ErrBlockedSource is returned when a URL or a resolved address points at a
// non-public destination. Callers map it to a 4xx response.
var ErrBlockedSource = errors.New("источник недоступен")

// maxRedirects limits the redirect chain of a guarded client.
const maxRedirects = 10

// blockedNets4 are IPv4 ranges that are never dialed (when private sources are
// disabled). 0.0.0.0/8 covers "this network" and the unspecified address,
// 240.0.0.0/4 covers the broadcast address.
var blockedNets4 = mustCIDRs(
	"0.0.0.0/8",
	"10.0.0.0/8",
	"100.64.0.0/10",
	"127.0.0.0/8",
	"169.254.0.0/16",
	"172.16.0.0/12",
	"192.0.0.0/24",
	"192.168.0.0/16",
	"198.18.0.0/15",
	"224.0.0.0/4",
	"240.0.0.0/4",
)

// blockedNets6 are the IPv6 counterparts. IPv4-mapped addresses are rejected
// separately (see IsPublicIP) so they cannot bypass the IPv4 checks.
var blockedNets6 = mustCIDRs(
	"::/128",
	"::1/128",
	"fc00::/7",
	"fe80::/10",
	"ff00::/8",
	"2001:db8::/32",
)

func mustCIDRs(cidrs ...string) []*net.IPNet {
	out := make([]*net.IPNet, 0, len(cidrs))
	for _, raw := range cidrs {
		_, network, err := net.ParseCIDR(raw)
		if err != nil {
			panic("netguard: bad CIDR " + raw)
		}
		out = append(out, network)
	}
	return out
}

// IsPublicIP reports whether ip is a globally routable unicast address.
// Loopback, private, link-local, multicast, unspecified, carrier-grade NAT,
// benchmarking and reserved ranges are rejected. IPv4-mapped IPv6 addresses
// are classified by their IPv4 form, so ::ffff:127.0.0.1 is rejected as
// loopback (the mapped notation itself is refused in ValidateSourceURL).
func IsPublicIP(ip net.IP) bool {
	if ip == nil {
		return false
	}
	if v4 := ip.To4(); v4 != nil {
		return !inNets(v4, blockedNets4)
	}
	if len(ip) != net.IPv6len {
		return false
	}
	if ip.Equal(net.IPv6unspecified) || ip.Equal(net.IPv6loopback) {
		return false
	}
	return !inNets(ip, blockedNets6)
}

func inNets(ip net.IP, networks []*net.IPNet) bool {
	for _, n := range networks {
		if n.Contains(ip) {
			return true
		}
	}
	return false
}

// New returns an HTTP client that only connects to public addresses unless
// allowPrivate is set. It also caps redirects and bounds idle connections.
func New(allowPrivate bool) *http.Client {
	base, ok := http.DefaultTransport.(*http.Transport)
	var tr *http.Transport
	if ok {
		tr = base.Clone()
	} else {
		tr = &http.Transport{TLSHandshakeTimeout: 15 * time.Second}
	}
	tr.MaxIdleConns = 256
	tr.MaxIdleConnsPerHost = 64
	tr.IdleConnTimeout = 90 * time.Second
	tr.ResponseHeaderTimeout = 30 * time.Second

	dialer := &net.Dialer{Timeout: 15 * time.Second, KeepAlive: 30 * time.Second}
	if allowPrivate {
		tr.DialContext = dialer.DialContext
	} else {
		tr.DialContext = guardedDialContext(dialer.DialContext)
	}
	return &http.Client{
		Transport: tr,
		// No overall Timeout: audio streams live as long as the listener.
		CheckRedirect: func(req *http.Request, via []*http.Request) error {
			if len(via) >= maxRedirects {
				return fmt.Errorf("stopped after %d redirects", maxRedirects)
			}
			return nil
		},
	}
}

// guardedDialContext resolves the host once and dials each candidate public IP
// directly (never the name), so a rebinding resolver cannot redirect the
// connection to a private address after the check.
func guardedDialContext(dial func(context.Context, string, string) (net.Conn, error)) func(context.Context, string, string) (net.Conn, error) {
	return func(ctx context.Context, network, addr string) (net.Conn, error) {
		host, port, err := net.SplitHostPort(addr)
		if err != nil {
			return nil, err
		}
		ips, err := lookupIPs(ctx, host)
		if err != nil {
			return nil, err
		}
		var lastErr error
		for _, ip := range ips {
			if !IsPublicIP(ip) {
				lastErr = fmt.Errorf("%w: %s → %s", ErrBlockedSource, host, ip)
				continue
			}
			next := network
			switch {
			case ip.To4() != nil:
				if next == "tcp6" {
					continue
				}
				next = "tcp4"
			default:
				if next == "tcp4" {
					continue
				}
				next = "tcp6"
			}
			conn, dialErr := dial(ctx, next, net.JoinHostPort(ip.String(), port))
			if dialErr == nil {
				return conn, nil
			}
			lastErr = dialErr
			if ctx.Err() != nil {
				return nil, ctx.Err()
			}
		}
		if lastErr == nil {
			lastErr = fmt.Errorf("%w: %s не имеет публичного адреса", ErrBlockedSource, host)
		}
		return nil, lastErr
	}
}

// ResolvePublic resolves a dial target ("host:port"; IP literals are used
// directly without any DNS) into the concrete "ip:port" addresses that the
// guard policy allows, in resolver order. It is exported for the loopback
// guard proxy (see proxy.go): the tool behind it (yt-dlp) resolves names
// itself, so the proxy must resolve and validate every CONNECT target on its
// own and dial only the validated IP literal — the name is never handed to a
// dialer, which is what defeats DNS rebinding.
//
// The returned targets carry an error wrapping ErrBlockedSource when nothing
// may be dialed, and addr must include a port.
func ResolvePublic(ctx context.Context, addr string, allowPrivate bool) ([]string, error) {
	host, port, err := net.SplitHostPort(addr)
	if err != nil {
		return nil, fmt.Errorf("netguard: адрес цели должен быть вида host:port: %w", err)
	}
	ips, err := lookupIPs(ctx, host)
	if err != nil {
		return nil, err
	}
	ips, err = GuardIPs(host, ips, allowPrivate)
	if err != nil {
		return nil, err
	}
	out := make([]string, 0, len(ips))
	for _, ip := range ips {
		out = append(out, net.JoinHostPort(ip.String(), port))
	}
	return out, nil
}

// GuardIPs applies the dial policy to already-resolved addresses. With
// allowPrivate every address is accepted. Otherwise the answer must consist
// only of public addresses: a name mixing public and private records is
// refused as a whole rather than dialed through its public subset, because
// such an answer is exactly what a DNS-rebinding probe looks like (and a
// zero-address answer yields ErrBlockedSource).
func GuardIPs(host string, ips []net.IP, allowPrivate bool) ([]net.IP, error) {
	if len(ips) == 0 {
		return nil, fmt.Errorf("%w: %s не имеет адресов", ErrBlockedSource, host)
	}
	if allowPrivate {
		return ips, nil
	}
	for _, ip := range ips {
		if !IsPublicIP(ip) {
			return nil, fmt.Errorf("%w: %s → %s", ErrBlockedSource, host, ip)
		}
	}
	return ips, nil
}

func lookupIPs(ctx context.Context, host string) ([]net.IP, error) {
	// Drop a zone ("fe80::1%en0") before parsing a literal.
	if i := strings.IndexByte(host, '%'); i >= 0 {
		host = host[:i]
	}
	if ip := net.ParseIP(host); ip != nil {
		return []net.IP{ip}, nil
	}
	addrs, err := net.DefaultResolver.LookupIPAddr(ctx, host)
	if err != nil {
		return nil, err
	}
	if len(addrs) == 0 {
		return nil, fmt.Errorf("%w: %s не имеет адресов", ErrBlockedSource, host)
	}
	ips := make([]net.IP, 0, len(addrs))
	for _, a := range addrs {
		ips = append(ips, a.IP)
	}
	return ips, nil
}

// ValidateSourceURL rejects obviously dangerous user-supplied URLs before they
// are stored or queued for background extraction: only http(s) is accepted and,
// unless private sources are enabled, literal private IPs and local host names
// are refused. Resolved-name protection still happens at dial time.
func ValidateSourceURL(raw string, allowPrivate bool) error {
	u, err := url.Parse(strings.TrimSpace(raw))
	if err != nil || u.Host == "" || (u.Scheme != "http" && u.Scheme != "https") {
		return fmt.Errorf("%w: ожидается ссылка http(s)", ErrBlockedSource)
	}
	if allowPrivate {
		return nil
	}
	host := strings.ToLower(strings.TrimSuffix(u.Hostname(), "."))
	if host == "" {
		return fmt.Errorf("%w: пустой хост", ErrBlockedSource)
	}
	if host == "localhost" || strings.HasSuffix(host, ".localhost") ||
		strings.HasSuffix(host, ".local") || strings.HasSuffix(host, ".internal") {
		return fmt.Errorf("%w: локальный хост %s", ErrBlockedSource, host)
	}
	// Numeric-only hosts (127.0.0.1, 2130706433, 0177.0.0.1) must be real,
	// public IP literals; anything else numeric is refused. Exotic encodings
	// (0x7f000001, ...) are caught by the dial-time check, which never trusts
	// a host name.
	if strings.Trim(host, "0123456789.") == "" {
		if ip := net.ParseIP(host); ip == nil || !IsPublicIP(ip) {
			return fmt.Errorf("%w: локальный адрес %s", ErrBlockedSource, host)
		}
	}
	// An IPv6 literal written in IPv4-mapped form (::ffff:1.2.3.4) is refused
	// outright instead of being unwrapped.
	if strings.Contains(host, ":") {
		ip := net.ParseIP(strings.SplitN(host, "%", 2)[0])
		if ip == nil {
			return fmt.Errorf("%w: некорректный адрес %s", ErrBlockedSource, host)
		}
		if ip.To4() != nil {
			return fmt.Errorf("%w: IPv4-mapped адрес %s", ErrBlockedSource, host)
		}
		if !IsPublicIP(ip) {
			return fmt.Errorf("%w: локальный адрес %s", ErrBlockedSource, host)
		}
	}
	return nil
}
