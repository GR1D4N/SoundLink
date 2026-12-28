// Command soundlink-server hosts isolated SoundLink rooms: REST API, WebSocket
// state sync and the audio stream proxy. Configuration is environment-only
// (SL_*), so any number of independent instances can be started for
// horizontal scaling. See Server/README.md for the protocol contract.
package main

import (
	"context"
	"errors"
	"flag"
	"log"
	"net/http"
	"os"
	"os/signal"
	"syscall"
	"time"

	"golang.org/x/crypto/acme/autocert"

	"soundlink/server/internal/config"
	"soundlink/server/internal/extract"
	"soundlink/server/internal/netguard"
	"soundlink/server/internal/room"
	"soundlink/server/internal/server"
)

func main() {
	showVersion := flag.Bool("version", false, "print version and exit")
	flag.Parse()
	if *showVersion {
		log.SetFlags(0)
		log.Printf("soundlink-server %s", server.Version)
		return
	}

	cfg, err := config.Load()
	if err != nil {
		log.Fatalf("config: %v", err)
	}
	if err := os.MkdirAll(cfg.DataDir, 0o750); err != nil {
		log.Fatalf("data dir: %v", err)
	}
	if cfg.Secret, err = config.LoadOrCreateSecret(cfg.DataDir); err != nil {
		log.Fatalf("secret: %v", err)
	}

	mgr := room.NewManager(room.ManagerOptions{
		DataDir:   cfg.DataDir,
		IdleTTL:   cfg.IdleTTL,
		StreamTTL: cfg.StreamTTL,
		Secret:    cfg.Secret,
		TicketTTL: cfg.TicketTTL,
		MaxTracks: cfg.MaxTracks,
		MaxRooms:  cfg.MaxRooms,
	})
	ex := extract.New(cfg.YtdlpPath, cfg.MaxPlaylist)
	// All outbound fetches (probes, configs, VK, redirects) go through the
	// SSRF-guarded client; private addresses are opt-in via
	// SL_ALLOW_PRIVATE_SOURCES.
	ex.SetHTTPClient(netguard.New(cfg.AllowPrivateSources))
	srv := server.New(cfg, mgr, ex)

	if !ex.HasTool() {
		log.Printf("WARNING: yt-dlp not found (set SL_YTDLP_PATH) — only VK, direct URLs and configs will parse")
	}
	mgr.Run()
	if err := mgr.Load(); err != nil {
		log.Printf("load rooms: %v", err)
	}

	httpSrv := &http.Server{
		Handler:           srv.Handler(),
		ReadHeaderTimeout: 15 * time.Second,
		IdleTimeout:       120 * time.Second,
	}
	// every started listener must be shut down on exit, not just the main one:
	// TLS and redirect servers used to leak their sockets through the old
	// single-Shutdown path.
	started := []*http.Server{httpSrv}

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	switch cfg.TLSMode {
	case config.TLSOff:
		httpSrv.Addr = cfg.Addr
		go serve(httpSrv, false)
		log.Printf("soundlink-server %s listening on http%s (TLS off, dev mode)", server.Version, httpSrv.Addr)

	case config.TLSFile:
		httpSrv.Addr = cfg.Addr // plain listener redirects to HTTPS
		redirect := &http.Server{
			Addr:              cfg.Addr,
			Handler:           httpsRedirectHandler(cfg),
			ReadHeaderTimeout: 10 * time.Second,
		}
		started = append(started, redirect)
		go func() {
			if err := redirect.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
				log.Printf("redirect server: %v", err)
			}
		}()
		tlsSrv := &http.Server{
			Addr:              cfg.HTTPSAddr,
			Handler:           srv.Handler(),
			ReadHeaderTimeout: 15 * time.Second,
			IdleTimeout:       120 * time.Second,
		}
		started = append(started, tlsSrv)
		go func() {
			if err := tlsSrv.ListenAndServeTLS(cfg.TLSCertFile, cfg.TLSKeyFile); err != nil && !errors.Is(err, http.ErrServerClosed) {
				log.Fatalf("https: %v", err)
			}
		}()
		log.Printf("soundlink-server %s listening on https%s (file TLS)", server.Version, cfg.HTTPSAddr)

	case config.TLSACME:
		certMgr := &autocert.Manager{
			Prompt:     autocert.AcceptTOS,
			Email:      cfg.ACMEEmail,
			Cache:      autocert.DirCache(cfg.DataDir + "/acme"),
			HostPolicy: autocert.HostWhitelist(cfg.ACMEDomains...),
		}
		// HTTP-01 challenges + redirect to HTTPS on the plain listener.
		// The listener must actually be served: autocert otherwise falls back
		// to TLS-ALPN-01 only, and the documented :80 redirect stays dead.
		httpSrv.Addr = cfg.Addr
		httpSrv.Handler = certMgr.HTTPHandler(httpsRedirectHandler(cfg))
		go serve(httpSrv, false)
		tlsSrv := &http.Server{
			Addr:              cfg.HTTPSAddr,
			Handler:           srv.Handler(),
			ReadHeaderTimeout: 15 * time.Second,
			IdleTimeout:       120 * time.Second,
			TLSConfig:         certMgr.TLSConfig(),
		}
		started = append(started, tlsSrv)
		go func() {
			if err := tlsSrv.ListenAndServeTLS("", ""); err != nil && !errors.Is(err, http.ErrServerClosed) {
				log.Fatalf("https: %v", err)
			}
		}()
		log.Printf("soundlink-server %s listening on https%s (ACME: %v)", server.Version, cfg.HTTPSAddr, cfg.ACMEDomains)
	}

	<-ctx.Done()
	log.Printf("shutting down…")
	timeout := cfg.ShutdownTimeout
	if timeout <= 0 {
		timeout = 10 * time.Second
	}
	// One deadline budget for all listeners (slow clients are force-closed by
	// Shutdown returning, never blocking the exit path).
	shutdownCtx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	for _, hs := range started {
		_ = hs.Shutdown(shutdownCtx)
	}
	srv.Close()           // releases the yt-dlp guard proxy listener
	srv.ShutdownStreams() // live rooms are ephemeral: wipe them on shutdown
	mgr.Stop()            // flushes all rooms to disk
	log.Printf("bye")
}

func serve(srv *http.Server, useTLS bool) {
	var err error
	if useTLS {
		err = srv.ListenAndServeTLS("", "")
	} else {
		err = srv.ListenAndServe()
	}
	if err != nil && !errors.Is(err, http.ErrServerClosed) {
		log.Fatalf("listen: %v", err)
	}
}

// httpsRedirectHandler answers plain HTTP with a 308 to the same https URL.
func httpsRedirectHandler(cfg *config.Config) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		host := r.Host
		if h, _, err := splitHostPort(host); err == nil && h != "" {
			host = h
			if cfg.HTTPSAddr != ":443" && cfg.HTTPSAddr != "443" {
				host = host + portOf(cfg.HTTPSAddr)
			}
		}
		target := "https://" + host + r.URL.RequestURI()
		http.Redirect(w, r, target, http.StatusPermanentRedirect)
	})
}

func splitHostPort(hostport string) (string, string, error) {
	if hostport == "" {
		return "", "", errors.New("empty")
	}
	for i := len(hostport) - 1; i >= 0; i-- {
		if hostport[i] == ':' {
			return hostport[:i], hostport[i:], nil
		}
		if hostport[i] == ']' { // end of IPv6 literal without port
			break
		}
	}
	return hostport, "", nil
}

func portOf(addr string) string {
	for i := len(addr) - 1; i >= 0; i-- {
		if addr[i] == ':' {
			return addr[i:]
		}
	}
	return ""
}
