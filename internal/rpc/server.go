package rpc

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net"
	"os"
	"path/filepath"
	"runtime/debug"
	"sync"
	"sync/atomic"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
)

// ErrAlreadyRunning is returned by Listen when another live server is
// listening on (or holds the lock for) the socket path.
var ErrAlreadyRunning = errors.New("another accordd instance is already running")

// Server serves an api.Service on a Unix socket.
type Server struct {
	Service api.Service
	// Logf, if set, receives diagnostic messages (rejected peers, panics).
	Logf func(format string, args ...any)

	mu       sync.Mutex
	ln       *net.UnixListener
	path     string
	unlock   func()
	conns    map[*serverConn]struct{}
	closing  atomic.Bool
	base     context.Context
	cancel   context.CancelFunc
	wg       sync.WaitGroup // connection handlers
	serveEnd chan struct{}
	stopped  chan struct{} // closed when Shutdown has completed
	stopOnce sync.Once

	// peerUID is replaceable in tests.
	peerUID func(*net.UnixConn) (int, error)
}

type serverConn struct {
	c    *net.UnixConn
	busy atomic.Bool
}

func (s *Server) logf(format string, args ...any) {
	if s.Logf != nil {
		s.Logf(format, args...)
	} else {
		log.Printf("rpc: "+format, args...)
	}
}

// Listen creates the socket at path (mode 0600) inside a 0700 directory. A
// leftover socket file is removed only if nothing answers on it; if another
// server is live Listen fails with ErrAlreadyRunning. A lock file
// (<path>.lock, flock) guards against two servers racing for the path.
func (s *Server) Listen(path string) error {
	if s.Service == nil {
		return errors.New("rpc: Server.Service is nil")
	}
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return fmt.Errorf("rpc: create socket dir: %w", err)
	}
	st, err := os.Stat(dir)
	if err != nil {
		return err
	}
	if st.Mode().Perm()&0o077 != 0 {
		if err := os.Chmod(dir, 0o700); err != nil {
			return fmt.Errorf("rpc: socket directory %s must be private (0700): %w", dir, err)
		}
	}
	unlock, err := lockFile(path + ".lock")
	if err != nil {
		if errors.Is(err, ErrAlreadyRunning) {
			return fmt.Errorf("rpc: %w (lock %s.lock is held)", ErrAlreadyRunning, path)
		}
		return fmt.Errorf("rpc: lock: %w", err)
	}
	if fi, err := os.Lstat(path); err == nil {
		if fi.Mode()&os.ModeSocket == 0 {
			unlock()
			return fmt.Errorf("rpc: %s exists and is not a socket; refusing to remove it", path)
		}
		if c, err := net.DialTimeout("unix", path, time.Second); err == nil {
			c.Close()
			unlock()
			return fmt.Errorf("rpc: %w (listening on %s)", ErrAlreadyRunning, path)
		}
		if err := os.Remove(path); err != nil {
			unlock()
			return fmt.Errorf("rpc: remove stale socket: %w", err)
		}
	}
	ln, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		unlock()
		return fmt.Errorf("rpc: listen %s: %w", path, err)
	}
	if err := os.Chmod(path, 0o600); err != nil {
		ln.Close()
		unlock()
		return fmt.Errorf("rpc: chmod socket: %w", err)
	}
	ln.SetUnlinkOnClose(true)
	s.mu.Lock()
	s.ln, s.path, s.unlock = ln, path, unlock
	s.conns = map[*serverConn]struct{}{}
	s.base, s.cancel = context.WithCancel(context.Background())
	s.serveEnd = make(chan struct{})
	s.stopped = make(chan struct{})
	s.stopOnce = sync.Once{}
	s.mu.Unlock()
	return nil
}

// Path returns the socket path after Listen.
func (s *Server) Path() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.path
}

// Serve accepts connections until ctx is cancelled or Close/Shutdown is
// called. Cancelling ctx performs a graceful shutdown (in-flight requests
// get up to 10 seconds). Serve returns nil after a clean shutdown.
func (s *Server) Serve(ctx context.Context) error {
	s.mu.Lock()
	ln := s.ln
	end := s.serveEnd
	s.mu.Unlock()
	if ln == nil {
		return errors.New("rpc: Serve called before Listen")
	}
	defer close(end)
	stop := context.AfterFunc(ctx, func() {
		sctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		s.Shutdown(sctx)
	})
	defer stop()
	var backoff time.Duration
	for {
		c, err := ln.AcceptUnix()
		if err != nil {
			if s.closing.Load() || errors.Is(err, net.ErrClosed) {
				s.mu.Lock()
				stopped := s.stopped
				s.mu.Unlock()
				<-stopped // wait for Shutdown to drain connections and release the lock
				return nil
			}
			var ne net.Error
			if errors.As(err, &ne) && ne.Timeout() || isTemporary(err) {
				if backoff == 0 {
					backoff = 5 * time.Millisecond
				} else if backoff *= 2; backoff > time.Second {
					backoff = time.Second
				}
				time.Sleep(backoff)
				continue
			}
			return err
		}
		backoff = 0
		sc := &serverConn{c: c}
		s.mu.Lock()
		if s.closing.Load() {
			s.mu.Unlock()
			c.Close()
			continue
		}
		s.conns[sc] = struct{}{}
		s.wg.Add(1)
		s.mu.Unlock()
		go s.handle(sc)
	}
}

func isTemporary(err error) bool {
	t, ok := err.(interface{ Temporary() bool })
	return ok && t.Temporary()
}

// Shutdown stops accepting, lets in-flight requests finish (until ctx is
// done, after which their contexts are cancelled and connections closed),
// removes the socket and releases the lock.
func (s *Server) Shutdown(ctx context.Context) error {
	s.mu.Lock()
	if s.ln == nil {
		s.mu.Unlock()
		return nil
	}
	first := !s.closing.Swap(true)
	ln := s.ln
	conns := make([]*serverConn, 0, len(s.conns))
	for c := range s.conns {
		conns = append(conns, c)
	}
	s.mu.Unlock()
	if first {
		ln.Close()
	}
	// Wake readers; idle connections close, busy ones finish their request.
	for _, c := range conns {
		c.c.SetReadDeadline(time.Unix(1, 0))
		if !c.busy.Load() {
			c.c.Close()
		}
	}
	done := make(chan struct{})
	go func() { s.wg.Wait(); close(done) }()
	var err error
	select {
	case <-done:
	case <-ctx.Done():
		s.cancel()
		for _, c := range conns {
			c.c.Close()
		}
		<-done
		err = ctx.Err()
	}
	s.cancel()
	s.mu.Lock()
	if s.unlock != nil {
		s.unlock()
		s.unlock = nil
	}
	stopped := s.stopped
	s.mu.Unlock()
	s.stopOnce.Do(func() { close(stopped) })
	return err
}

// Close shuts down gracefully, waiting at most 10 seconds for in-flight
// requests.
func (s *Server) Close() error {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	return s.Shutdown(ctx)
}

func (s *Server) handle(sc *serverConn) {
	defer s.wg.Done()
	defer func() {
		sc.c.Close()
		s.mu.Lock()
		delete(s.conns, sc)
		s.mu.Unlock()
	}()

	peer := s.peerUID
	if peer == nil {
		peer = peerUID
	}
	uid, err := peer(sc.c)
	if err != nil && !errors.Is(err, errPeerUnsupported) {
		s.logf("rejecting connection: peer credentials: %v", err)
		writeResponse(sc.c, Response{Error: api.Errorf(api.CodeUnauthorized, "cannot verify peer credentials")})
		return
	}
	if err == nil && uid != os.Getuid() {
		s.logf("rejecting connection from uid %d", uid)
		writeResponse(sc.c, Response{Error: api.Errorf(api.CodeUnauthorized, "connections are only accepted from uid %d", os.Getuid())})
		return
	}

	ctx, cancel := context.WithCancel(s.base)
	defer cancel()
	lines := make(chan []byte, 8)
	go func() {
		defer close(lines)
		sc2 := bufio.NewScanner(sc.c)
		sc2.Buffer(make([]byte, 64<<10), MaxMessageSize)
		for sc2.Scan() {
			b := sc2.Bytes()
			if len(b) == 0 {
				continue
			}
			line := append([]byte(nil), b...)
			select {
			case lines <- line:
			case <-ctx.Done():
				return
			}
		}
		if errors.Is(sc2.Err(), bufio.ErrTooLong) {
			lines <- nil // signals an oversized message
			return
		}
		// The peer went away: abandon in-flight work. A read deadline set by
		// Shutdown is not a disconnect; the in-flight request may finish.
		if !(s.closing.Load() && errors.Is(sc2.Err(), os.ErrDeadlineExceeded)) {
			cancel()
		}
	}()

	for line := range lines {
		if s.closing.Load() {
			return
		}
		if line == nil {
			writeResponse(sc.c, Response{Error: api.Errorf(api.CodeInvalid, "message exceeds %d bytes", MaxMessageSize)})
			return
		}
		sc.busy.Store(true)
		resp := s.serveOne(ctx, line)
		err := writeResponse(sc.c, resp)
		sc.busy.Store(false)
		if err != nil {
			return
		}
	}
}

func writeResponse(c net.Conn, r Response) error {
	b, err := json.Marshal(r)
	if err != nil {
		b, _ = json.Marshal(Response{ID: r.ID, Error: api.Errorf(api.CodeInternal, "encode response: %v", err)})
	}
	if len(b) > MaxMessageSize {
		b, _ = json.Marshal(Response{ID: r.ID, Error: api.Errorf(api.CodeInternal, "response exceeds %d bytes", MaxMessageSize)})
	}
	_, err = c.Write(append(b, '\n'))
	return err
}

func (s *Server) serveOne(ctx context.Context, line []byte) (resp Response) {
	var req Request
	if err := json.Unmarshal(line, &req); err != nil {
		return Response{Error: api.Errorf(api.CodeInvalid, "malformed request: %v", err)}
	}
	resp.ID = req.ID
	defer func() {
		if p := recover(); p != nil {
			s.logf("panic in %s: %v\n%s", req.Method, p, debug.Stack())
			resp = Response{ID: req.ID, Error: api.Errorf(api.CodeInternal, "internal error in %s", req.Method)}
		}
	}()
	result, err := s.dispatch(ctx, req)
	if err != nil {
		return Response{ID: req.ID, Error: toAPIError(err)}
	}
	b, err := json.Marshal(result)
	if err != nil {
		return Response{ID: req.ID, Error: api.Errorf(api.CodeInternal, "encode result: %v", err)}
	}
	resp.Result = b
	return resp
}

func toAPIError(err error) *api.Error {
	var ae *api.Error
	if errors.As(err, &ae) {
		return ae
	}
	return &api.Error{Code: api.CodeInternal, Message: err.Error()}
}

func decodeParams(raw json.RawMessage, v any) error {
	if len(raw) == 0 || string(raw) == "null" {
		return nil
	}
	if err := json.Unmarshal(raw, v); err != nil {
		return api.Errorf(api.CodeInvalid, "invalid params: %v", err)
	}
	return nil
}

func (s *Server) dispatch(ctx context.Context, req Request) (any, error) {
	svc, cred := s.Service, req.Cred
	switch req.Method {
	case MethodReport:
		var p api.ReportRequest
		if err := decodeParams(req.Params, &p); err != nil {
			return nil, err
		}
		return svc.Report(ctx, cred, p)
	case MethodSnapshot:
		var p api.SnapshotRequest
		if err := decodeParams(req.Params, &p); err != nil {
			return nil, err
		}
		return svc.Snapshot(ctx, cred, p)
	case MethodEvents:
		var p api.EventsRequest
		if err := decodeParams(req.Params, &p); err != nil {
			return nil, err
		}
		return svc.Events(ctx, cred, p)
	case MethodAck:
		var p api.AckRequest
		if err := decodeParams(req.Params, &p); err != nil {
			return nil, err
		}
		return svc.Ack(ctx, cred, p)
	case MethodView:
		var p api.ViewRequest
		if err := decodeParams(req.Params, &p); err != nil {
			return nil, err
		}
		v, err := svc.View(ctx, cred, p)
		if err != nil {
			return nil, err
		}
		if len(v) == 0 {
			v = json.RawMessage("null")
		}
		return v, nil
	case MethodListObjectives:
		return svc.ListObjectives(ctx, cred)
	case MethodGetRecord:
		var p api.GetRecordRequest
		if err := decodeParams(req.Params, &p); err != nil {
			return nil, err
		}
		return svc.GetRecord(ctx, cred, p)
	case MethodActivity:
		var p activityParams
		if err := decodeParams(req.Params, &p); err != nil {
			return nil, err
		}
		return svc.Activity(ctx, cred, p.ObjectiveID)
	case MethodPutArtifact:
		var p api.PutArtifactRequest
		if err := decodeParams(req.Params, &p); err != nil {
			return nil, err
		}
		return svc.PutArtifact(ctx, cred, p)
	case MethodGetArtifact:
		var p getArtifactParams
		if err := decodeParams(req.Params, &p); err != nil {
			return nil, err
		}
		return svc.GetArtifact(ctx, cred, p.SHA256)
	case MethodStatus:
		return svc.Status(ctx, cred)
	case MethodBackup:
		var p backupParams
		if err := decodeParams(req.Params, &p); err != nil {
			return nil, err
		}
		return svc.Backup(ctx, cred, p.DestDir)
	default:
		return nil, api.Errorf(api.CodeInvalid, "unknown method %q", req.Method)
	}
}
