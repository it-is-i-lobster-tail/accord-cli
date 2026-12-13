package rpc

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// Environment variables carrying an agent identity. When both are set,
// Dial uses them as the client's default credential.
const (
	EnvAssignment = "ACCORD_ASSIGNMENT"
	EnvToken      = "ACCORD_TOKEN"
)

// NotRunningError reports that no server answered on the socket.
type NotRunningError struct {
	Path string
	Err  error
}

func (e *NotRunningError) Error() string {
	return fmt.Sprintf("accordd is not running (no service on %s): %v", e.Path, e.Err)
}
func (e *NotRunningError) Unwrap() error { return e.Err }

// IsNotRunning reports whether err means the service socket is absent or
// refusing connections.
func IsNotRunning(err error) bool {
	var nr *NotRunningError
	return errors.As(err, &nr)
}

// Client implements api.Service over the socket. It is safe for concurrent
// use: each in-flight call uses its own pooled connection.
type Client struct {
	cred api.Credential
	p    *pool
}

type pool struct {
	path    string
	mu      sync.Mutex
	idle    []*clientConn
	closed  bool
	nextID  atomic.Uint64
	maxIdle int
}

type clientConn struct {
	c net.Conn
	r *bufio.Reader
}

// Dial connects to the server at path (verifying it answers) and returns a
// client. The default credential comes from ACCORD_ASSIGNMENT/ACCORD_TOKEN
// when set, else it is the user (empty credential).
func Dial(path string) (*Client, error) {
	p := &pool{path: path, maxIdle: 8}
	cc, err := p.dial(context.Background())
	if err != nil {
		return nil, err
	}
	p.put(cc)
	c := &Client{p: p}
	if a, t := os.Getenv(EnvAssignment), os.Getenv(EnvToken); a != "" {
		c.cred = api.Credential{AssignmentID: a, Token: t}
	}
	return c, nil
}

// WithCredential returns a client sharing this client's connections whose
// default credential is cred.
func (c *Client) WithCredential(cred api.Credential) *Client {
	return &Client{cred: cred, p: c.p}
}

// Credential returns the default credential.
func (c *Client) Credential() api.Credential { return c.cred }

// Close closes all idle connections; it affects every client derived with
// WithCredential. Calls after Close fail.
func (c *Client) Close() error {
	c.p.mu.Lock()
	defer c.p.mu.Unlock()
	c.p.closed = true
	for _, cc := range c.p.idle {
		cc.c.Close()
	}
	c.p.idle = nil
	return nil
}

func (p *pool) dial(ctx context.Context) (*clientConn, error) {
	var d net.Dialer
	d.Timeout = 5 * time.Second
	c, err := d.DialContext(ctx, "unix", p.path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) || errors.Is(err, syscall.ECONNREFUSED) || errors.Is(err, syscall.ENOENT) {
			return nil, &NotRunningError{Path: p.path, Err: err}
		}
		return nil, fmt.Errorf("rpc: dial %s: %w", p.path, err)
	}
	return &clientConn{c: c, r: bufio.NewReaderSize(c, 64<<10)}, nil
}

func (p *pool) get(ctx context.Context) (*clientConn, bool, error) {
	p.mu.Lock()
	if p.closed {
		p.mu.Unlock()
		return nil, false, errors.New("rpc: client is closed")
	}
	if n := len(p.idle); n > 0 {
		cc := p.idle[n-1]
		p.idle = p.idle[:n-1]
		p.mu.Unlock()
		return cc, true, nil
	}
	p.mu.Unlock()
	cc, err := p.dial(ctx)
	return cc, false, err
}

func (p *pool) put(cc *clientConn) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.closed || len(p.idle) >= p.maxIdle {
		cc.c.Close()
		return
	}
	p.idle = append(p.idle, cc)
}

// errNoResponse marks a failure before any response byte arrived on a
// reused connection (the server closed an idle connection); safe to retry.
type errNoResponse struct{ err error }

func (e errNoResponse) Error() string { return e.err.Error() }
func (e errNoResponse) Unwrap() error { return e.err }

func (cc *clientConn) roundTrip(ctx context.Context, line []byte) (*Response, error) {
	stop := context.AfterFunc(ctx, func() { cc.c.SetDeadline(time.Unix(1, 0)) })
	defer stop()
	if _, werr := cc.c.Write(line); werr != nil {
		// The server may have rejected the connection before reading (e.g.
		// the peer check); surface its error response if one is buffered.
		cc.c.SetReadDeadline(time.Now().Add(200 * time.Millisecond))
		if b, err := readLine(cc.r, MaxMessageSize); err == nil {
			var resp Response
			if json.Unmarshal(b, &resp) == nil && resp.Error != nil {
				return &resp, nil
			}
		}
		return nil, errNoResponse{werr}
	}
	b, err := readLine(cc.r, MaxMessageSize)
	if err != nil {
		if len(b) == 0 && (errors.Is(err, io.EOF) || errors.Is(err, syscall.ECONNRESET)) {
			return nil, errNoResponse{err}
		}
		return nil, err
	}
	var resp Response
	if err := json.Unmarshal(b, &resp); err != nil {
		return nil, fmt.Errorf("rpc: malformed response: %w", err)
	}
	return &resp, nil
}

func readLine(r *bufio.Reader, max int) ([]byte, error) {
	var buf []byte
	for {
		frag, err := r.ReadSlice('\n')
		buf = append(buf, frag...)
		if len(buf) > max {
			return buf, fmt.Errorf("rpc: response exceeds %d bytes", max)
		}
		if err == nil {
			return bytes.TrimRight(buf, "\r\n"), nil
		}
		if err != bufio.ErrBufferFull {
			return buf, err
		}
	}
}

func (c *Client) call(ctx context.Context, method string, cred api.Credential, params, out any) error {
	if cred == (api.Credential{}) {
		cred = c.cred
	}
	var raw json.RawMessage
	if params != nil {
		b, err := json.Marshal(params)
		if err != nil {
			return api.Errorf(api.CodeInvalid, "encode params: %v", err)
		}
		raw = b
	}
	id := c.p.nextID.Add(1)
	line, err := json.Marshal(Request{ID: id, Method: method, Cred: cred, Params: raw})
	if err != nil {
		return err
	}
	if len(line) > MaxMessageSize {
		return api.Errorf(api.CodeInvalid, "request exceeds %d bytes", MaxMessageSize)
	}
	line = append(line, '\n')
	for attempt := 0; ; attempt++ {
		cc, reused, err := c.p.get(ctx)
		if err != nil {
			return err
		}
		resp, err := cc.roundTrip(ctx, line)
		if err != nil {
			cc.c.Close()
			if ctx.Err() != nil {
				return ctx.Err()
			}
			var nr errNoResponse
			if reused && attempt == 0 && errors.As(err, &nr) {
				continue // stale pooled connection; every method is idempotent or keyed by request ID
			}
			return fmt.Errorf("rpc: %s: %w", method, err)
		}
		if resp.ID != id && resp.ID != 0 {
			cc.c.Close()
			return fmt.Errorf("rpc: %s: response id %d does not match request id %d", method, resp.ID, id)
		}
		if resp.ID == 0 && resp.Error != nil {
			// Connection-level rejection (e.g. peer check); do not reuse.
			cc.c.Close()
			return resp.Error
		}
		c.p.put(cc)
		if resp.Error != nil {
			return resp.Error
		}
		if out != nil {
			if err := json.Unmarshal(resp.Result, out); err != nil {
				return fmt.Errorf("rpc: %s: decode result: %w", method, err)
			}
		}
		return nil
	}
}

func (c *Client) Report(ctx context.Context, cred api.Credential, req api.ReportRequest) (*api.Receipt, error) {
	var out api.Receipt
	if err := c.call(ctx, MethodReport, cred, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) Snapshot(ctx context.Context, cred api.Credential, req api.SnapshotRequest) (*api.Snapshot, error) {
	var out api.Snapshot
	if err := c.call(ctx, MethodSnapshot, cred, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) Events(ctx context.Context, cred api.Credential, req api.EventsRequest) (*api.EventsPage, error) {
	var out api.EventsPage
	if err := c.call(ctx, MethodEvents, cred, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) Ack(ctx context.Context, cred api.Credential, req api.AckRequest) (*api.AckResponse, error) {
	var out api.AckResponse
	if err := c.call(ctx, MethodAck, cred, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) View(ctx context.Context, cred api.Credential, req api.ViewRequest) (json.RawMessage, error) {
	var out json.RawMessage
	if err := c.call(ctx, MethodView, cred, req, &out); err != nil {
		return nil, err
	}
	return out, nil
}

func (c *Client) ListObjectives(ctx context.Context, cred api.Credential) ([]model.Record, error) {
	var out []model.Record
	if err := c.call(ctx, MethodListObjectives, cred, nil, &out); err != nil {
		return nil, err
	}
	return out, nil
}

func (c *Client) GetRecord(ctx context.Context, cred api.Credential, req api.GetRecordRequest) (*api.RecordWithHistory, error) {
	var out api.RecordWithHistory
	if err := c.call(ctx, MethodGetRecord, cred, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) Activity(ctx context.Context, cred api.Credential, objectiveID string) (*api.Activity, error) {
	var out api.Activity
	if err := c.call(ctx, MethodActivity, cred, activityParams{ObjectiveID: objectiveID}, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) PutArtifact(ctx context.Context, cred api.Credential, req api.PutArtifactRequest) (*model.ArtifactRef, error) {
	if len(req.Content) > MaxArtifactSize {
		return nil, api.Errorf(api.CodeInvalid, "artifact is %d bytes; the limit is %d", len(req.Content), MaxArtifactSize)
	}
	var out model.ArtifactRef
	if err := c.call(ctx, MethodPutArtifact, cred, req, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) GetArtifact(ctx context.Context, cred api.Credential, sha256 string) ([]byte, error) {
	var out []byte
	if err := c.call(ctx, MethodGetArtifact, cred, getArtifactParams{SHA256: sha256}, &out); err != nil {
		return nil, err
	}
	return out, nil
}

func (c *Client) Status(ctx context.Context, cred api.Credential) (*api.Status, error) {
	var out api.Status
	if err := c.call(ctx, MethodStatus, cred, nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *Client) Backup(ctx context.Context, cred api.Credential, destDir string) (*api.BackupResult, error) {
	var out api.BackupResult
	if err := c.call(ctx, MethodBackup, cred, backupParams{DestDir: destDir}, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

var _ api.Service = (*Client)(nil)
