package mcp

import (
	"context"
	"crypto/rand"
	"crypto/subtle"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"
)

// HTTPOptions configures the Streamable HTTP transport.
type HTTPOptions struct {
	// Path is the endpoint path (default "/mcp").
	Path string
	// Token, if set, is required as "Authorization: Bearer <token>".
	Token string
	// AllowedOrigins lists extra exact Origin values accepted besides
	// loopback origins (e.g. "https://claude.ai" behind a tunnel). "*"
	// accepts any origin (not recommended).
	AllowedOrigins []string
	// AllowedHosts lists extra Host header values accepted besides
	// localhost/127.0.0.1/[::1] — e.g. the public hostname of a tunnel
	// (with or without port). Requests with any other Host are refused to
	// resist DNS rebinding.
	AllowedHosts []string
}

const (
	headerSession  = "Mcp-Session-Id"
	headerProtocol = "Mcp-Protocol-Version"
	maxSessions    = 512
)

type httpTransport struct {
	s    *Server
	opts HTTPOptions

	mu       sync.Mutex
	sessions map[string]*httpSession
}

type httpSession struct {
	*session
	lastUsed time.Time
}

// HTTPHandler returns the Streamable HTTP transport handler: POST <path>
// carries JSON-RPC messages answered with application/json (no SSE); GET
// returns 405; DELETE ends a session. Host and Origin are validated and an
// optional bearer token is enforced. It is tunnel-friendly: no absolute
// URLs are generated, and sessions are optional (requests without
// Mcp-Session-Id are served statelessly using the MCP-Protocol-Version
// header).
func (s *Server) HTTPHandler(opts HTTPOptions) http.Handler {
	s.init()
	if opts.Path == "" {
		opts.Path = "/mcp"
	}
	return &httpTransport{s: s, opts: opts, sessions: map[string]*httpSession{}}
}

// ListenAndServeHTTP serves the HTTP transport on addr, which must be a
// loopback address (put a tunnel in front for remote access). It returns
// when ctx is cancelled.
func (s *Server) ListenAndServeHTTP(ctx context.Context, addr string, opts HTTPOptions) error {
	ln, err := ListenLoopback(addr)
	if err != nil {
		return err
	}
	return s.ServeHTTP(ctx, ln, opts)
}

// ListenLoopback listens on addr after checking it is a loopback address.
func ListenLoopback(addr string) (net.Listener, error) {
	host, _, err := net.SplitHostPort(addr)
	if err != nil {
		return nil, fmt.Errorf("mcp: invalid listen address %q: %w", addr, err)
	}
	if !isLoopbackHost(host) {
		return nil, fmt.Errorf("mcp: refusing to listen on non-loopback address %q; bind 127.0.0.1 and put an HTTPS tunnel in front for remote access", addr)
	}
	return net.Listen("tcp", addr)
}

// ServeHTTP serves the HTTP transport on ln until ctx is cancelled.
func (s *Server) ServeHTTP(ctx context.Context, ln net.Listener, opts HTTPOptions) error {
	srv := &http.Server{Handler: s.HTTPHandler(opts), ReadHeaderTimeout: 10 * time.Second}
	stop := context.AfterFunc(ctx, func() {
		sctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		srv.Shutdown(sctx)
	})
	defer stop()
	err := srv.Serve(ln)
	if errors.Is(err, http.ErrServerClosed) {
		return nil
	}
	return err
}

func isLoopbackHost(host string) bool {
	host = strings.TrimSuffix(strings.TrimPrefix(host, "["), "]")
	if strings.EqualFold(host, "localhost") {
		return true
	}
	ip := net.ParseIP(host)
	return ip != nil && ip.IsLoopback()
}

func splitHost(hostport string) string {
	if h, _, err := net.SplitHostPort(hostport); err == nil {
		return h
	}
	return strings.TrimSuffix(strings.TrimPrefix(hostport, "["), "]")
}

func (t *httpTransport) hostAllowed(host string) bool {
	if isLoopbackHost(splitHost(host)) {
		return true
	}
	for _, h := range t.opts.AllowedHosts {
		if strings.EqualFold(h, host) || strings.EqualFold(h, splitHost(host)) {
			return true
		}
	}
	return false
}

func (t *httpTransport) originAllowed(origin string) bool {
	if origin == "" {
		return true // non-browser clients send no Origin
	}
	for _, o := range t.opts.AllowedOrigins {
		if o == "*" || strings.EqualFold(strings.TrimRight(o, "/"), origin) {
			return true
		}
	}
	u, err := url.Parse(origin)
	if err != nil || u.Host == "" {
		return false // includes "null"
	}
	return isLoopbackHost(u.Hostname())
}

func httpError(w http.ResponseWriter, code int, msg string) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(code)
	json.NewEncoder(w).Encode(errorResponse(nil, codeInvalidRequest, msg))
}

func (t *httpTransport) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if !t.hostAllowed(r.Host) {
		httpError(w, http.StatusForbidden, "forbidden host "+r.Host+" (add it with --allow-host when using a tunnel)")
		return
	}
	origin := r.Header.Get("Origin")
	if !t.originAllowed(origin) {
		httpError(w, http.StatusForbidden, "forbidden origin "+origin)
		return
	}
	if origin != "" {
		h := w.Header()
		h.Set("Access-Control-Allow-Origin", origin)
		h.Set("Vary", "Origin")
		h.Set("Access-Control-Allow-Methods", "POST, DELETE, OPTIONS")
		h.Set("Access-Control-Allow-Headers", "Content-Type, Authorization, Accept, Mcp-Session-Id, Mcp-Protocol-Version, Last-Event-ID")
		h.Set("Access-Control-Expose-Headers", "Mcp-Session-Id, WWW-Authenticate")
	}
	if r.URL.Path != t.opts.Path {
		httpError(w, http.StatusNotFound, "not found; the MCP endpoint is "+t.opts.Path)
		return
	}
	if r.Method == http.MethodOptions {
		w.WriteHeader(http.StatusNoContent)
		return
	}
	if t.opts.Token != "" {
		got := r.Header.Get("Authorization")
		const prefix = "bearer "
		ok := len(got) > len(prefix) && strings.EqualFold(got[:len(prefix)], prefix) &&
			subtle.ConstantTimeCompare([]byte(strings.TrimSpace(got[len(prefix):])), []byte(t.opts.Token)) == 1
		if !ok {
			w.Header().Set("WWW-Authenticate", `Bearer realm="accord"`)
			httpError(w, http.StatusUnauthorized, "missing or invalid bearer token")
			return
		}
	}
	switch r.Method {
	case http.MethodPost:
		t.post(w, r)
	case http.MethodDelete:
		if id := r.Header.Get(headerSession); id != "" {
			t.mu.Lock()
			_, ok := t.sessions[id]
			delete(t.sessions, id)
			t.mu.Unlock()
			if !ok {
				httpError(w, http.StatusNotFound, "unknown session")
				return
			}
			w.WriteHeader(http.StatusNoContent)
			return
		}
		httpError(w, http.StatusBadRequest, "missing "+headerSession)
	default:
		// No server-initiated SSE stream is offered.
		w.Header().Set("Allow", "POST, DELETE, OPTIONS")
		httpError(w, http.StatusMethodNotAllowed, "method not allowed; use POST")
	}
}

func (t *httpTransport) post(w http.ResponseWriter, r *http.Request) {
	if ct := r.Header.Get("Content-Type"); ct != "" && !strings.Contains(strings.ToLower(ct), "json") {
		httpError(w, http.StatusUnsupportedMediaType, "Content-Type must be application/json")
		return
	}
	body, err := io.ReadAll(http.MaxBytesReader(w, r.Body, maxMessage))
	if err != nil {
		httpError(w, http.StatusRequestEntityTooLarge, "body too large or unreadable")
		return
	}
	pv := r.Header.Get(headerProtocol)
	if pv != "" && !supported(pv) {
		httpError(w, http.StatusBadRequest, "unsupported "+headerProtocol+" "+pv)
		return
	}

	isInit := isInitialize(body)
	var ss *session
	if id := r.Header.Get(headerSession); id != "" && !isInit {
		t.mu.Lock()
		hs, ok := t.sessions[id]
		if ok {
			hs.lastUsed = time.Now()
		}
		t.mu.Unlock()
		if !ok {
			httpError(w, http.StatusNotFound, "unknown or expired session; re-initialize")
			return
		}
		ss = hs.session
		if pv != "" {
			ss.mu.Lock()
			ss.version = pv
			ss.mu.Unlock()
		}
	} else {
		v := pv
		if v == "" {
			v = DefaultHTTPProtocolVersion
		}
		ss = newSession(v)
	}

	out := t.s.handlePayload(r.Context(), ss, body)
	if isInit {
		id := newSessionID()
		t.mu.Lock()
		t.evictLocked()
		t.sessions[id] = &httpSession{session: ss, lastUsed: time.Now()}
		t.mu.Unlock()
		w.Header().Set(headerSession, id)
	}
	if out == nil {
		w.WriteHeader(http.StatusAccepted)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.Write(out)
}

func (t *httpTransport) evictLocked() {
	if len(t.sessions) < maxSessions {
		return
	}
	var oldest string
	var at time.Time
	for id, s := range t.sessions {
		if oldest == "" || s.lastUsed.Before(at) {
			oldest, at = id, s.lastUsed
		}
	}
	delete(t.sessions, oldest)
}

func isInitialize(body []byte) bool {
	var m struct {
		Method string `json:"method"`
	}
	return json.Unmarshal(body, &m) == nil && m.Method == "initialize"
}

func newSessionID() string {
	var b [16]byte
	rand.Read(b[:])
	return hex.EncodeToString(b[:])
}
