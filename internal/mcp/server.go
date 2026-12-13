// Package mcp is a hand-rolled Model Context Protocol server exposing
// Accord's tool contract (api.Service, normally an rpc.Client) to apps such
// as Claude Desktop, Claude Code and ChatGPT.
//
// It speaks JSON-RPC 2.0 and implements initialize,
// notifications/initialized, ping, tools/list and tools/call, negotiating
// protocol versions 2025-06-18, 2025-03-26 and 2024-11-05. Two transports
// are provided: stdio (newline-delimited JSON-RPC) and Streamable HTTP on
// loopback (POST /mcp answered with application/json).
package mcp

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"log"
	"runtime/debug"
	"sync"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
)

// Protocol versions, newest first.
const (
	Version20250618 = "2025-06-18"
	Version20250326 = "2025-03-26"
	Version20241105 = "2024-11-05"

	LatestProtocolVersion = Version20250618
	// DefaultHTTPProtocolVersion is assumed for HTTP requests that carry no
	// MCP-Protocol-Version header and no session (per the 2025-06-18 spec).
	DefaultHTTPProtocolVersion = Version20250326
)

// SupportedProtocolVersions lists the versions this server speaks.
var SupportedProtocolVersions = []string{Version20250618, Version20250326, Version20241105}

func supported(v string) bool {
	for _, s := range SupportedProtocolVersions {
		if s == v {
			return true
		}
	}
	return false
}

// JSON-RPC error codes.
const (
	codeParseError     = -32700
	codeInvalidRequest = -32600
	codeMethodNotFound = -32601
	codeInvalidParams  = -32602
	codeInternalError  = -32603
)

// DefaultInstructions is sent in the initialize result.
const DefaultInstructions = `Accord coordinates AI coding agents (researcher, architect, challenger, planner, implementers, reviewers, integrator, tester) working in the user's local Git repositories toward objectives with explicit acceptance criteria. You act for the user: start objectives, inspect the board, answer the agents' questions, approve or challenge designs, plans and tasks at exact revisions, manage criteria and findings, accept named exceptions, and pause/resume/cancel work.
Guidance:
- Start with accord_list_objectives, then accord_board (view "overview") and accord_questions. Reading never changes anything and never schedules work.
- Every change is submitted as a report with a request_id. Omit request_id and one is generated and returned. Reuse the SAME request_id only to retry the identical call after a timeout or transport error; any new or changed action needs a NEW request_id.
- Updates pin the revision you read. If a tool returns a conflict, re-read the record, tell the user what changed if it matters, and retry with a new request_id.
- Decisions (approve/challenge), answers, criterion changes, exceptions and cancellations are the user's choices: confirm with the user before making them; do not decide on their behalf.
- An objective is done only when accord_board view "acceptance" or "overview" reports readiness "ready" (or "ready_with_accepted_exceptions"). Agent agreement never overrides a failing check.`

// Server is an MCP server over an api.Service.
type Server struct {
	Service      api.Service
	Cred         api.Credential // credential for every call; zero = the user
	Name         string         // serverInfo.name (default "accord")
	Version      string         // serverInfo.version
	Instructions string         // default DefaultInstructions
	// Logf receives diagnostics (never written to stdout).
	Logf func(format string, args ...any)

	once   sync.Once
	tools  []*tool
	byName map[string]*tool
}

// NewServer returns a server over svc acting as the user.
func NewServer(svc api.Service, version string) *Server {
	return &Server{Service: svc, Version: version}
}

func (s *Server) init() {
	s.once.Do(func() {
		s.tools = s.buildTools()
		s.byName = map[string]*tool{}
		for _, t := range s.tools {
			s.byName[t.Name] = t
		}
	})
}

func (s *Server) logf(format string, args ...any) {
	if s.Logf != nil {
		s.Logf(format, args...)
	} else {
		log.Printf("mcp: "+format, args...)
	}
}

func (s *Server) ops() Ops { return Ops{Service: s.Service, Cred: s.Cred} }

// session is per-connection protocol state.
type session struct {
	mu          sync.Mutex
	version     string
	initialized bool
	client      string
}

func newSession(defaultVersion string) *session { return &session{version: defaultVersion} }

func (ss *session) protocolVersion() string {
	ss.mu.Lock()
	defer ss.mu.Unlock()
	return ss.version
}

type message struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id,omitempty"`
	Method  string          `json:"method,omitempty"`
	Params  json.RawMessage `json:"params,omitempty"`
	Result  json.RawMessage `json:"result,omitempty"`
	Error   *rpcError       `json:"error,omitempty"`
}

type rpcError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
	Data    any    `json:"data,omitempty"`
}

func (m *message) isNotification() bool { return m.Method != "" && m.ID == nil }
func (m *message) isRequest() bool      { return m.Method != "" && m.ID != nil }

func errorResponse(id json.RawMessage, code int, msg string) *message {
	if id == nil {
		id = json.RawMessage("null")
	}
	return &message{JSONRPC: "2.0", ID: id, Error: &rpcError{Code: code, Message: msg}}
}

func resultResponse(id json.RawMessage, v any) *message {
	b, err := json.Marshal(v)
	if err != nil {
		return errorResponse(id, codeInternalError, "encode result: "+err.Error())
	}
	return &message{JSONRPC: "2.0", ID: id, Result: b}
}

// handlePayload processes one transport payload (a single message or a
// batch array) and returns the encoded reply, or nil when nothing needs a
// reply (only notifications/responses).
func (s *Server) handlePayload(ctx context.Context, ss *session, payload []byte) []byte {
	payload = bytes.TrimSpace(payload)
	if len(payload) == 0 {
		return nil
	}
	if payload[0] == '[' {
		var raws []json.RawMessage
		if err := json.Unmarshal(payload, &raws); err != nil {
			return mustMarshal(errorResponse(nil, codeParseError, "parse error: "+err.Error()))
		}
		if len(raws) == 0 {
			return mustMarshal(errorResponse(nil, codeInvalidRequest, "empty batch"))
		}
		var out []*message
		for _, r := range raws {
			if m := s.handleRaw(ctx, ss, r); m != nil {
				out = append(out, m)
			}
		}
		if len(out) == 0 {
			return nil
		}
		return mustMarshal(out)
	}
	if m := s.handleRaw(ctx, ss, payload); m != nil {
		return mustMarshal(m)
	}
	return nil
}

func mustMarshal(v any) []byte {
	b, err := json.Marshal(v)
	if err != nil {
		b, _ = json.Marshal(errorResponse(nil, codeInternalError, err.Error()))
	}
	return b
}

func (s *Server) handleRaw(ctx context.Context, ss *session, raw []byte) *message {
	var m message
	if err := json.Unmarshal(raw, &m); err != nil {
		return errorResponse(nil, codeParseError, "parse error: "+err.Error())
	}
	return s.handleMessage(ctx, ss, &m)
}

// handleMessage dispatches one decoded message. Returns nil for
// notifications and for responses sent to us.
func (s *Server) handleMessage(ctx context.Context, ss *session, m *message) (resp *message) {
	s.init()
	if m.Method == "" {
		if m.Result != nil || m.Error != nil {
			return nil // a response to a server request; we send none
		}
		return errorResponse(m.ID, codeInvalidRequest, "invalid request: missing method")
	}
	if m.JSONRPC != "2.0" {
		if m.isNotification() {
			return nil
		}
		return errorResponse(m.ID, codeInvalidRequest, `invalid request: jsonrpc must be "2.0"`)
	}
	if m.isNotification() {
		switch m.Method {
		case "notifications/initialized":
			ss.mu.Lock()
			ss.initialized = true
			ss.mu.Unlock()
		}
		return nil // other notifications (cancelled, progress, ...) need no reply
	}
	if string(m.ID) == "null" {
		return errorResponse(nil, codeInvalidRequest, "invalid request: id must not be null")
	}
	defer func() {
		if p := recover(); p != nil {
			s.logf("panic in %s: %v\n%s", m.Method, p, debug.Stack())
			resp = errorResponse(m.ID, codeInternalError, fmt.Sprintf("internal error in %s", m.Method))
		}
	}()
	switch m.Method {
	case "initialize":
		return s.initialize(ss, m)
	case "ping":
		return resultResponse(m.ID, struct{}{})
	case "tools/list":
		return resultResponse(m.ID, map[string]any{"tools": s.listTools(ss.protocolVersion())})
	case "tools/call":
		return s.callTool(ctx, ss, m)
	default:
		return errorResponse(m.ID, codeMethodNotFound, "method not found: "+m.Method)
	}
}

type initializeParams struct {
	ProtocolVersion string `json:"protocolVersion"`
	ClientInfo      struct {
		Name    string `json:"name"`
		Version string `json:"version"`
	} `json:"clientInfo"`
}

func (s *Server) initialize(ss *session, m *message) *message {
	var p initializeParams
	if len(m.Params) > 0 {
		if err := json.Unmarshal(m.Params, &p); err != nil {
			return errorResponse(m.ID, codeInvalidParams, "invalid initialize params: "+err.Error())
		}
	}
	v := p.ProtocolVersion
	if !supported(v) {
		v = LatestProtocolVersion
	}
	ss.mu.Lock()
	ss.version = v
	ss.client = p.ClientInfo.Name
	ss.mu.Unlock()
	name := s.Name
	if name == "" {
		name = "accord"
	}
	instr := s.Instructions
	if instr == "" {
		instr = DefaultInstructions
	}
	ver := s.Version
	if ver == "" {
		ver = "dev"
	}
	info := map[string]any{"name": name, "version": ver}
	if v >= Version20250618 {
		info["title"] = "Accord"
	}
	return resultResponse(m.ID, map[string]any{
		"protocolVersion": v,
		"capabilities":    map[string]any{"tools": map[string]any{"listChanged": false}},
		"serverInfo":      info,
		"instructions":    instr,
	})
}
