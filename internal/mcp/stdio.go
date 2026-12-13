package mcp

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"sync"
)

// maxMessage bounds one inbound JSON-RPC message.
const maxMessage = 64 << 20

// ServeStdio serves one MCP session over newline-delimited JSON-RPC on in/out
// (the stdio transport). It returns nil when in reaches EOF, after in-flight
// tool calls finish, or ctx.Err() when ctx is cancelled. tools/call requests
// run concurrently so ping and other requests stay responsive;
// notifications/cancelled cancels the matching in-flight call. Nothing but
// protocol messages is written to out.
func (s *Server) ServeStdio(ctx context.Context, in io.Reader, out io.Writer) error {
	s.init()
	ss := newSession(LatestProtocolVersion)
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()

	var wmu sync.Mutex
	write := func(b []byte) {
		if b == nil {
			return
		}
		wmu.Lock()
		defer wmu.Unlock()
		out.Write(append(b, '\n'))
	}

	var (
		mu       sync.Mutex
		inflight = map[string]context.CancelFunc{}
		wg       sync.WaitGroup
	)

	lines := make(chan []byte)
	readErr := make(chan error, 1)
	go func() {
		r := bufio.NewReaderSize(in, 64<<10)
		for {
			line, err := readLimited(r, maxMessage)
			if len(bytes.TrimSpace(line)) > 0 {
				select {
				case lines <- line:
				case <-ctx.Done():
					return
				}
			}
			if err != nil {
				if errors.Is(err, io.EOF) {
					err = nil
				}
				readErr <- err
				return
			}
		}
	}()

	for {
		select {
		case <-ctx.Done():
			wg.Wait()
			return ctx.Err()
		case err := <-readErr:
			wg.Wait()
			return err
		case line := <-lines:
			if bytes.Equal(line, oversized) {
				write(mustMarshal(errorResponse(nil, codeInvalidRequest, "message too large")))
				continue
			}
			line = bytes.TrimSpace(line)
			if line[0] == '[' {
				// Batches are rare; handle them synchronously.
				write(s.handlePayload(ctx, ss, line))
				continue
			}
			var m message
			if err := json.Unmarshal(line, &m); err != nil {
				write(mustMarshal(errorResponse(nil, codeParseError, "parse error: "+err.Error())))
				continue
			}
			if m.isNotification() && m.Method == "notifications/cancelled" {
				var p struct {
					RequestID json.RawMessage `json:"requestId"`
				}
				_ = json.Unmarshal(m.Params, &p)
				mu.Lock()
				if c, ok := inflight[string(p.RequestID)]; ok {
					c()
				}
				mu.Unlock()
				continue
			}
			if m.isRequest() && m.Method == "tools/call" {
				cctx, ccancel := context.WithCancel(ctx)
				key := string(m.ID)
				mu.Lock()
				inflight[key] = ccancel
				mu.Unlock()
				wg.Add(1)
				go func(m message) {
					defer wg.Done()
					resp := s.handleMessage(cctx, ss, &m)
					mu.Lock()
					delete(inflight, key)
					mu.Unlock()
					cancelled := cctx.Err() != nil && ctx.Err() == nil
					ccancel()
					if cancelled {
						return // the client cancelled; the spec says not to respond
					}
					write(mustMarshal(resp))
				}(m)
				continue
			}
			if resp := s.handleMessage(ctx, ss, &m); resp != nil {
				write(mustMarshal(resp))
			}
		}
	}
}

var oversized = []byte("\x00oversized")

func readLimited(r *bufio.Reader, max int) ([]byte, error) {
	var buf []byte
	for {
		frag, err := r.ReadSlice('\n')
		if len(buf)+len(frag) > max {
			// Discard the rest of the oversized line.
			for err == bufio.ErrBufferFull {
				_, err = r.ReadSlice('\n')
			}
			return oversized, err
		}
		buf = append(buf, frag...)
		if err != bufio.ErrBufferFull {
			return buf, err
		}
	}
}
