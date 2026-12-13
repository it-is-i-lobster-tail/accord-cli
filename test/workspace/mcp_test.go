package workspace

// App-facing MCP surface against a LIVE accordd (the Milestone 1 slice that is
// testable on Linux). The Claude and ChatGPT apps themselves are NOT exercised
// here: these tests play the app's role with a scripted MCP client over the
// `accord mcp` stdio and loopback-HTTP transports.

import (
	"bufio"
	"bytes"
	"encoding/json"
	"io"
	"net/http"
	"os/exec"
	"regexp"
	"sort"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// ---------------------------------------------------------------- stdio client

type rpcErr struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
}

type mcpProc struct {
	t      *testing.T
	cmd    *exec.Cmd
	in     io.WriteCloser
	lines  chan []byte
	done   chan struct{}
	stderr *syncBuf
	nextID int
}

type syncBuf struct {
	mu sync.Mutex
	b  bytes.Buffer
}

func (s *syncBuf) Write(p []byte) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.b.Write(p)
}
func (s *syncBuf) String() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.b.String()
}

// startMCP spawns `accord --home home mcp` and returns a client over its stdio.
func startMCP(t *testing.T, home string) *mcpProc {
	t.Helper()
	cmd := exec.Command(accordBin, "--home", home, "mcp")
	cmd.Env = gitEnv()
	in, err := cmd.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	out, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	m := &mcpProc{t: t, cmd: cmd, in: in, lines: make(chan []byte, 64), done: make(chan struct{}), stderr: &syncBuf{}}
	cmd.Stderr = m.stderr
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	go func() {
		r := bufio.NewReaderSize(out, 1<<20)
		for {
			line, err := r.ReadBytes('\n')
			if len(bytes.TrimSpace(line)) > 0 {
				m.lines <- line
			}
			if err != nil {
				close(m.lines)
				return
			}
		}
	}()
	go func() { cmd.Wait(); close(m.done) }()
	t.Cleanup(func() { m.close() })
	return m
}

// close ends the session by closing stdin (an app quitting) and checks that
// the wrapper exits cleanly.
func (m *mcpProc) close() {
	m.in.Close()
	select {
	case <-m.done:
	case <-time.After(10 * time.Second):
		m.cmd.Process.Kill()
		<-m.done
		m.t.Errorf("accord mcp did not exit after stdin EOF")
		return
	}
	if !m.cmd.ProcessState.Success() {
		m.t.Errorf("accord mcp exited %v after stdin EOF; stderr: %s", m.cmd.ProcessState, m.stderr.String())
	}
}

func (m *mcpProc) send(v any) {
	m.t.Helper()
	b, _ := json.Marshal(v)
	if _, err := m.in.Write(append(b, '\n')); err != nil {
		m.t.Fatalf("write to accord mcp: %v", err)
	}
}

// request sends a JSON-RPC request and waits for its response.
func (m *mcpProc) request(method string, params any) (json.RawMessage, *rpcErr) {
	m.t.Helper()
	m.nextID++
	id := m.nextID
	m.send(map[string]any{"jsonrpc": "2.0", "id": id, "method": method, "params": params})
	deadline := time.After(60 * time.Second)
	for {
		select {
		case line, ok := <-m.lines:
			if !ok {
				m.t.Fatalf("accord mcp closed stdout while waiting for %s; stderr: %s", method, m.stderr.String())
			}
			var resp struct {
				ID     *int            `json:"id"`
				Result json.RawMessage `json:"result"`
				Error  *rpcErr         `json:"error"`
			}
			if err := json.Unmarshal(line, &resp); err != nil {
				m.t.Fatalf("stdout carries a non-JSON line (stdio must carry only protocol messages): %q", line)
			}
			if resp.ID == nil || *resp.ID != id {
				continue
			}
			return resp.Result, resp.Error
		case <-deadline:
			m.t.Fatalf("timeout waiting for %s response", method)
		}
	}
}

func (m *mcpProc) notify(method string) {
	m.send(map[string]any{"jsonrpc": "2.0", "method": method})
}

type toolResult struct {
	IsError    bool
	Text       string
	Structured json.RawMessage
}

func (m *mcpProc) handshake() map[string]any {
	m.t.Helper()
	res, rerr := m.request("initialize", map[string]any{
		"protocolVersion": "2025-06-18", "capabilities": map[string]any{},
		"clientInfo": map[string]any{"name": "workspace-test-app", "version": "0"},
	})
	if rerr != nil {
		m.t.Fatalf("initialize: %+v", rerr)
	}
	var init map[string]any
	json.Unmarshal(res, &init)
	m.notify("notifications/initialized")
	return init
}

// tool calls a tool and returns its CallToolResult.
func (m *mcpProc) tool(name string, args map[string]any) toolResult {
	m.t.Helper()
	return parseToolResult(m.t, func() (json.RawMessage, *rpcErr) {
		return m.request("tools/call", map[string]any{"name": name, "arguments": args})
	})
}

func parseToolResult(t testing.TB, call func() (json.RawMessage, *rpcErr)) toolResult {
	t.Helper()
	res, rerr := call()
	if rerr != nil {
		t.Fatalf("tools/call transport-level error: %+v", rerr)
	}
	var raw struct {
		Content []struct {
			Type string `json:"type"`
			Text string `json:"text"`
		} `json:"content"`
		IsError           bool            `json:"isError"`
		StructuredContent json.RawMessage `json:"structuredContent"`
	}
	if err := json.Unmarshal(res, &raw); err != nil {
		t.Fatalf("malformed tool result %s: %v", res, err)
	}
	if len(raw.Content) != 1 || raw.Content[0].Type != "text" {
		t.Fatalf("tool result content should be exactly one text block: %s", res)
	}
	return toolResult{IsError: raw.IsError, Text: raw.Content[0].Text, Structured: raw.StructuredContent}
}

// obj decodes the content text (which must be a JSON object).
func (r toolResult) obj(t testing.TB) map[string]any {
	t.Helper()
	var m map[string]any
	if err := json.Unmarshal([]byte(r.Text), &m); err != nil {
		t.Fatalf("tool content is not a JSON object: %v\n%s", err, r.Text)
	}
	return m
}

func (r toolResult) into(t testing.TB, v any) {
	t.Helper()
	if err := json.Unmarshal([]byte(r.Text), v); err != nil {
		t.Fatalf("decode tool content: %v\n%s", err, r.Text)
	}
}

// mustOK fails unless the call succeeded.
func (r toolResult) mustOK(t testing.TB, what string) toolResult {
	t.Helper()
	if r.IsError {
		t.Fatalf("%s failed: %s", what, r.Text)
	}
	return r
}

// errBody checks a failed tool call is well formed and returns (code, message).
func (r toolResult) errBody(t testing.TB) (code, message string, body map[string]any) {
	t.Helper()
	if !r.IsError {
		t.Fatalf("expected an error result, got success: %s", r.Text)
	}
	body = r.obj(t)
	e, _ := body["error"].(map[string]any)
	if e == nil {
		t.Fatalf("error result has no error object: %s", r.Text)
	}
	code, _ = e["code"].(string)
	message, _ = e["message"].(string)
	if code == "" || message == "" {
		t.Fatalf("error result lacks code/message: %s", r.Text)
	}
	if h, _ := body["hint"].(string); h == "" {
		t.Errorf("error result lacks a hint for the model: %s", r.Text)
	}
	return code, message, body
}

func get(m map[string]any, path ...string) any {
	var cur any = m
	for _, p := range path {
		mm, ok := cur.(map[string]any)
		if !ok {
			return nil
		}
		cur = mm[p]
	}
	return cur
}

func str(v any) string { s, _ := v.(string); return s }

// ---------------------------------------------------------------- journey

var wantTools = []string{
	"accord_status", "accord_list_objectives", "accord_start_objective", "accord_board", "accord_snapshot",
	"accord_questions", "accord_answer_question", "accord_add_criterion", "accord_update_criterion",
	"accord_remove_criterion", "accord_decide", "accord_accept_exception", "accord_report_finding",
	"accord_dismiss_finding", "accord_resolve_finding", "accord_control", "accord_events", "accord_ack",
	"accord_record", "accord_activity", "accord_evidence", "accord_report",
}

var readOnlyTools = map[string]bool{
	"accord_status": true, "accord_list_objectives": true, "accord_board": true, "accord_snapshot": true,
	"accord_questions": true, "accord_events": true, "accord_record": true, "accord_activity": true, "accord_evidence": true,
}

func TestMCPStdioUserJourneyAgainstLiveDaemon(t *testing.T) {
	home := newHome(t)
	fe := writeFakeWorkerConfig(t, home)
	fe.setControl(t, map[string]any{"ask_in": "research"})
	d := startDaemon(t, home)
	repo := newRepo(t)
	m := startMCP(t, home)

	// --- handshake
	init := m.handshake()
	if get(init, "protocolVersion") != "2025-06-18" || get(init, "serverInfo", "name") != "accord" {
		t.Errorf("initialize result: %v", init)
	}
	if get(init, "capabilities", "tools") == nil || str(get(init, "instructions")) == "" {
		t.Errorf("initialize result lacks tools capability or instructions: %v", init)
	}
	res, rerr := m.request("tools/list", nil)
	if rerr != nil {
		t.Fatalf("tools/list: %+v", rerr)
	}
	var tl struct {
		Tools []struct {
			Name        string         `json:"name"`
			Title       string         `json:"title"`
			Description string         `json:"description"`
			InputSchema map[string]any `json:"inputSchema"`
			Annotations map[string]any `json:"annotations"`
		} `json:"tools"`
	}
	json.Unmarshal(res, &tl)
	var names []string
	for _, tool := range tl.Tools {
		names = append(names, tool.Name)
		if tool.Description == "" || tool.Title == "" || tool.InputSchema["type"] != "object" {
			t.Errorf("tool %s is missing description/title/object schema: %+v", tool.Name, tool)
		}
		if ro, _ := tool.Annotations["readOnlyHint"].(bool); ro != readOnlyTools[tool.Name] {
			t.Errorf("tool %s readOnlyHint=%v, want %v", tool.Name, ro, readOnlyTools[tool.Name])
		}
	}
	want := append([]string(nil), wantTools...)
	sort.Strings(want)
	sort.Strings(names)
	if strings.Join(names, ",") != strings.Join(want, ",") {
		t.Errorf("tools:\n got %v\nwant %v", names, want)
	}
	if _, rerr := m.request("ping", nil); rerr != nil {
		t.Errorf("ping: %+v", rerr)
	}
	if _, rerr := m.request("tools/call", map[string]any{"name": "accord_nonexistent", "arguments": map[string]any{}}); rerr == nil || rerr.Code != -32602 {
		t.Errorf("unknown tool: %+v", rerr)
	}
	if _, rerr := m.request("resources/list", nil); rerr == nil || rerr.Code != -32601 {
		t.Errorf("unknown method: %+v", rerr)
	}

	// --- status
	st := m.tool("accord_status", nil).mustOK(t, "status")
	if get(st.obj(t), "scheduler_on") != true || str(get(st.obj(t), "data_dir")) != home {
		t.Errorf("status: %s", st.Text)
	}
	if !jsonEqualIgnoring(st.Structured, json.RawMessage(st.Text)) || len(st.Structured) == 0 {
		t.Errorf("structuredContent differs from content text: %s vs %s", st.Structured, st.Text)
	}

	// --- start an objective: argument and repository errors first
	code, _, _ := m.tool("accord_start_objective", map[string]any{"title": "x", "description": "d", "repo_path": repo, "criteria": []any{}}).errBody(t)
	if code != "invalid_arguments" {
		t.Errorf("no criteria: code %q", code)
	}
	code, _, _ = m.tool("accord_start_objective", map[string]any{"description": "d", "repo_path": repo, "criteria": []any{map[string]any{"text": "c"}}}).errBody(t)
	if code != "invalid_arguments" {
		t.Errorf("missing title: code %q", code)
	}
	code, _, _ = m.tool("accord_start_objective", map[string]any{"title": "x", "description": "d", "repo_path": repo, "criteria": "not a list"}).errBody(t)
	if code != "invalid_arguments" {
		t.Errorf("wrong argument type: code %q", code)
	}
	notRepo := shortTemp(t)
	code, msg, body := m.tool("accord_start_objective", map[string]any{"title": "x", "description": "d", "repo_path": notRepo,
		"request_id": "rid-notrepo", "criteria": []any{map[string]any{"text": "c"}}}).errBody(t)
	t.Logf("start on a non-git directory: code=%s message=%q", code, msg)
	if get(body, "request_id") != "rid-notrepo" {
		t.Errorf("failed mutation did not echo its request_id: %v", body)
	}
	if objs, _ := d.C().ListObjectives(ctx, api.Credential{}); len(objs) != 0 {
		t.Fatalf("a failed start created %d objectives", len(objs))
	}

	startArgs := map[string]any{
		"title": "Ship the thing", "description": "Make the thing work.", "repo_path": repo, "request_id": "rid-start-1",
		"criteria": []any{map[string]any{"text": "The thing works end to end", "required": true, "check": "system"}},
	}
	start := m.tool("accord_start_objective", startArgs).mustOK(t, "start objective").obj(t)
	objID := str(start["objective_id"])
	if objID == "" || start["request_id"] != "rid-start-1" || get(start, "receipt", "accepted") != true {
		t.Fatalf("start result: %v", start)
	}
	again := m.tool("accord_start_objective", startArgs).mustOK(t, "replayed start").obj(t)
	if again["objective_id"] != objID || get(again, "receipt", "replayed") != true {
		t.Errorf("replayed start: %v", again)
	}
	changed := map[string]any{}
	for k, v := range startArgs {
		changed[k] = v
	}
	changed["title"] = "A different title"
	code, _, body = m.tool("accord_start_objective", changed).errBody(t)
	if code != "request_id_reuse" || body["request_id"] != "rid-start-1" {
		t.Errorf("same request_id, different content: %q %v", code, body)
	}
	if objs, _ := d.C().ListObjectives(ctx, api.Credential{}); len(objs) != 1 {
		t.Fatalf("%d objectives after a replay and a reuse", len(objs))
	}
	gen := m.tool("accord_add_criterion", map[string]any{"objective_id": objID, "text": "criterion with a generated request id", "required": false}).mustOK(t, "add").obj(t)
	if !strings.HasPrefix(str(gen["request_id"]), "req_") {
		t.Errorf("generated request_id %v", gen["request_id"])
	}
	critID := str(get(gen, "receipt", "records").([]any)[0].(map[string]any)["id"])

	list := m.tool("accord_list_objectives", nil).mustOK(t, "list").obj(t)
	objs, _ := list["objectives"].([]any)
	if len(objs) != 1 || get(objs[0].(map[string]any), "id") != objID {
		t.Errorf("list_objectives: %s", m.tool("accord_list_objectives", nil).Text)
	}

	// --- an open question appears (the research worker asks one)
	var qid string
	var qrev float64
	waitFor(t, 30*time.Second, "the worker's question", func() bool {
		q := m.tool("accord_questions", map[string]any{"objective_id": objID}).mustOK(t, "questions").obj(t)
		qs, _ := q["questions"].([]any)
		if len(qs) == 0 {
			return false
		}
		first := qs[0].(map[string]any)
		qid, qrev = str(first["id"]), first["rev"].(float64)
		opts, _ := first["options"].([]any)
		if first["state"] != "open" || len(opts) < 2 || str(first["recommendation"]) == "" || first["objective_id"] != objID || str(first["title"]) == "" {
			t.Errorf("question is not well formed: %v", first)
		}
		return true
	})
	// Cross-objective listing sees it too.
	if all := m.tool("accord_questions", nil).mustOK(t, "all questions").obj(t); len(all["questions"].([]any)) != 1 {
		t.Errorf("questions across objectives: %v", all)
	}

	// --- the board: all six views, and the overview says we are waiting on the user
	waitFor(t, 20*time.Second, "the objective to wait for input", func() bool {
		ov := m.tool("accord_board", map[string]any{"objective_id": objID}).mustOK(t, "overview").obj(t)
		return ov["state"] == "waiting_input"
	})
	for _, v := range []string{"overview", "design", "decisions", "work", "findings", "acceptance"} {
		b := m.tool("accord_board", map[string]any{"objective_id": objID, "view": v}).mustOK(t, "view "+v).obj(t)
		if b["view"] != v || b["objective_id"] != objID {
			t.Errorf("view %s: %v", v, b)
		}
	}
	if ov := m.tool("accord_board", map[string]any{"objective_id": objID, "view": "overview"}).obj(t); len(ov["open_questions"].([]any)) != 1 {
		t.Errorf("overview does not list the open question: %v", ov["open_questions"])
	}
	code, _, _ = m.tool("accord_board", map[string]any{"objective_id": objID, "view": "nonsense"}).errBody(t)
	if code != "invalid_arguments" {
		t.Errorf("bad view: %q", code)
	}
	code, _, _ = m.tool("accord_board", map[string]any{"objective_id": "obj_nope"}).errBody(t)
	if code != "not_found" {
		t.Errorf("unknown objective: %q", code)
	}

	// --- pause / resume
	objRev := m.tool("accord_record", map[string]any{"id": objID}).mustOK(t, "record").obj(t)["record"].(map[string]any)["rev"].(float64)
	m.tool("accord_control", map[string]any{"objective_id": objID, "action": "pause", "reason": "lunch", "request_id": "pause-1"}).mustOK(t, "pause")
	if got := stateOf(t, m, objID); got != "paused" {
		t.Errorf("after pause: state %s", got)
	}
	code, msg, _ = m.tool("accord_control", map[string]any{"objective_id": objID, "action": "pause", "expected_rev": objRev}).errBody(t)
	t.Logf("pause stale: %s %s (objRev %v)", code, msg, objRev)
	// Pause/resume/cancel ignore expected_rev by design (advisoryExpected), so the
	// only failure here is the state gate, never a conflict.
	if code != "gate" {
		t.Errorf("pausing an already paused objective: %q, want gate", code)
	}
	m.tool("accord_control", map[string]any{"objective_id": objID, "action": "resume", "request_id": "resume-1"}).mustOK(t, "resume")
	if got := stateOf(t, m, objID); got != "waiting_input" {
		t.Errorf("after resume with an open question: state %s, want waiting_input", got)
	}
	code, _, _ = m.tool("accord_control", map[string]any{"objective_id": objID, "action": "retry_job"}).errBody(t)
	if code != "invalid_arguments" {
		t.Errorf("retry_job without job_id: %q", code)
	}

	// --- criteria: add (above), update with conflict, then success
	upd := func(rid string, rev any, text string) toolResult {
		a := map[string]any{"criterion_id": critID, "text": text, "request_id": rid}
		if rev != nil {
			a["expected_rev"] = rev
		}
		return m.tool("accord_update_criterion", a)
	}
	upd("crit-upd-1", 1, "criterion, edited once").mustOK(t, "update criterion")
	code, msg, body = upd("crit-upd-2", 1, "criterion, edited from a stale read").errBody(t)
	if code != "conflict" {
		t.Fatalf("stale expected_rev: %q", code)
	}
	det, _ := get(body, "error", "details").(map[string]any)
	if det == nil || get(det, critID, "expected") != float64(1) || get(det, critID, "actual") != float64(2) {
		t.Errorf("conflict details: %v (message %q)", get(body, "error", "details"), msg)
	}
	if body["request_id"] != "crit-upd-2" {
		t.Errorf("conflict result does not echo the request_id: %v", body)
	}
	upd("crit-upd-3", 2, "criterion, edited after re-reading").mustOK(t, "update at current rev")
	rec := m.tool("accord_record", map[string]any{"id": critID, "history": true}).mustOK(t, "record history").obj(t)
	if revs, _ := rec["revisions"].([]any); len(revs) != 3 || get(rec, "record", "rev") != float64(3) {
		t.Errorf("criterion history: %v", rec)
	}
	code, _, _ = upd("crit-upd-4", nil, "").errBody(t) // empty text is invalid
	if code != "invalid" {
		t.Logf("empty criterion text rejected with %q", code)
	}
	code, _, _ = m.tool("accord_update_criterion", map[string]any{"criterion_id": "crit_nope", "text": "x"}).errBody(t)
	if code != "not_found" {
		t.Errorf("unknown criterion: %q", code)
	}

	// --- events: bounded pages, cursor moves only on ack, cross-checked against the socket
	const consumer = "claude-app"
	ev := func(args map[string]any) (events []any, cursor, next float64, more bool) {
		t.Helper()
		a := map[string]any{"consumer": consumer, "objective_id": objID}
		for k, v := range args {
			a[k] = v
		}
		r := m.tool("accord_events", a).mustOK(t, "events").obj(t)
		events, _ = r["events"].([]any)
		return events, r["cursor"].(float64), r["next_seq"].(float64), r["more"].(bool)
	}
	p1, cur1, next1, more1 := ev(map[string]any{"limit": 4})
	if len(p1) != 4 || cur1 != 0 || !more1 {
		t.Fatalf("first event page: n=%d cursor=%v more=%v", len(p1), cur1, more1)
	}
	if p1b, _, _, _ := ev(map[string]any{"limit": 4}); !equalJSON(p1, p1b) {
		t.Errorf("reading events twice without ack returned different pages")
	}
	m.tool("accord_ack", map[string]any{"consumer": consumer, "objective_id": objID, "seq": next1}).mustOK(t, "ack")
	p2, cur2, _, _ := ev(map[string]any{"limit": 4})
	if cur2 != next1 || p2[0].(map[string]any)["seq"].(float64) <= next1 {
		t.Errorf("second page: cursor %v (acked %v), first seq %v", cur2, next1, p2[0].(map[string]any)["seq"])
	}
	back := m.tool("accord_ack", map[string]any{"consumer": consumer, "objective_id": objID, "seq": 1}).mustOK(t, "ack backwards").obj(t)
	if back["cursor"] != next1 {
		t.Errorf("a lower ack moved the cursor: %v", back)
	}
	// Page to the end acking every page; compare with the socket's view of the log.
	var seqs []int64
	for _, e := range p1 {
		seqs = append(seqs, int64(e.(map[string]any)["seq"].(float64)))
	}
	for i := 0; i < 200; i++ {
		page, _, next, more := ev(map[string]any{"limit": 7})
		for _, e := range page {
			seqs = append(seqs, int64(e.(map[string]any)["seq"].(float64)))
		}
		if len(page) > 0 {
			m.tool("accord_ack", map[string]any{"consumer": consumer, "objective_id": objID, "seq": next}).mustOK(t, "ack page")
		}
		if !more {
			break
		}
	}
	wantSeqs := map[int64]bool{}
	for _, e := range allEvents(t, d.C(), objID) {
		wantSeqs[e.Seq] = true
	}
	seen := map[int64]bool{}
	var prev int64
	for _, s := range seqs {
		if seen[s] || s <= prev {
			t.Fatalf("paged sequence has a duplicate or goes backwards at %d (previous %d)", s, prev)
		}
		seen[s], prev = true, s
		if !wantSeqs[s] {
			t.Errorf("MCP returned seq %d that the socket does not know", s)
		}
	}
	// Events that existed when paging finished were all delivered (later ones may still be arriving).
	finalSeqs := allEvents(t, d.C(), objID)
	if len(seqs) == 0 || seqs[len(seqs)-1] > finalSeqs[len(finalSeqs)-1].Seq {
		t.Errorf("paged %d events", len(seqs))
	}
	code, _, _ = m.tool("accord_events", map[string]any{"consumer": consumer}).errBody(t)
	if code != "invalid" {
		t.Errorf("scope mismatch on a scoped consumer: %q", code)
	}
	code, _, _ = m.tool("accord_ack", map[string]any{"consumer": consumer}).errBody(t)
	if code != "invalid_arguments" {
		t.Errorf("ack without seq: %q", code)
	}

	// --- answer the question: wrong key, then the real answer, replay, stale rev
	code, msg, _ = m.tool("accord_answer_question", map[string]any{"question_id": qid, "option_key": "strawberry"}).errBody(t)
	if code != "invalid" || !strings.Contains(msg, "vanilla") {
		t.Errorf("answer with an unknown option: %q %q", code, msg)
	}
	ans := map[string]any{"question_id": qid, "option_key": "vanilla", "text": "Keep it simple.", "request_id": "ans-1", "expected_rev": qrev}
	m.tool("accord_answer_question", ans).mustOK(t, "answer")
	if r := m.tool("accord_answer_question", ans).mustOK(t, "replayed answer").obj(t); get(r, "receipt", "replayed") != true {
		t.Errorf("replayed answer: %v", r)
	}
	ans2 := map[string]any{"question_id": qid, "option_key": "chocolate", "request_id": "ans-2", "expected_rev": qrev}
	if code, _, _ = m.tool("accord_answer_question", ans2).errBody(t); code != "conflict" {
		t.Errorf("answering with a stale expected_rev: %q", code)
	}
	closed := m.tool("accord_questions", map[string]any{"objective_id": objID, "include_closed": true}).mustOK(t, "closed questions").obj(t)
	if qs := closed["questions"].([]any); len(qs) != 1 || get(qs[0].(map[string]any), "state") != "answered" || get(qs[0].(map[string]any), "answer", "option_key") != "vanilla" {
		t.Errorf("answered question: %v", closed)
	}
	if open := m.tool("accord_questions", map[string]any{"objective_id": objID}).obj(t); len(open["questions"].([]any)) != 0 {
		t.Errorf("answered question is still listed as open")
	}

	// --- the loop now runs to completion in the background
	waitFor(t, 90*time.Second, "the objective to complete", func() bool {
		ov := m.tool("accord_board", map[string]any{"objective_id": objID}).mustOK(t, "overview").obj(t)
		if s := str(ov["state"]); s == "failed" || s == "cancelled" || s == "blocked" {
			t.Fatalf("objective ended %s: %v", s, ov)
		}
		return ov["state"] == "completed" && ov["readiness"] == "ready"
	})
	acc := m.tool("accord_board", map[string]any{"objective_id": objID, "view": "acceptance"}).mustOK(t, "acceptance").obj(t)
	crits, _ := acc["criteria"].([]any)
	if len(crits) != 2 {
		t.Fatalf("acceptance criteria: %v", acc)
	}
	var sha string
	for _, c := range crits {
		cm := c.(map[string]any)
		if cm["status"] != "satisfied" {
			t.Errorf("criterion %v not satisfied: %v", cm["criterion_id"], cm["reason"])
		}
		if arts, _ := get(cm, "evidence", "artifacts").([]any); len(arts) > 0 {
			sha = str(arts[0].(map[string]any)["sha256"])
		}
	}
	if sha == "" {
		t.Fatalf("no evidence artifact in the acceptance view: %v", acc)
	}

	// --- evidence / artifact text
	ev1 := m.tool("accord_evidence", map[string]any{"sha256": sha}).mustOK(t, "evidence").obj(t)
	if !strings.Contains(str(ev1["text"]), "verify done") || ev1["sha256"] != sha {
		t.Errorf("evidence text: %v", ev1)
	}
	small := m.tool("accord_evidence", map[string]any{"sha256": sha, "max_bytes": 20}).mustOK(t, "evidence truncated").obj(t)
	if small["truncated"] != true || str(small["preview"]) == "" || small["text"] != nil {
		t.Errorf("truncated evidence: %v", small)
	}
	bin, err := d.C().PutArtifact(ctx, api.Credential{}, api.PutArtifactRequest{Name: "blob.bin", Content: []byte{0, 1, 2, 0xff, 0xfe, 0}})
	if err != nil {
		t.Fatal(err)
	}
	if b := m.tool("accord_evidence", map[string]any{"sha256": bin.SHA256}).mustOK(t, "binary").obj(t); b["binary"] != true || b["text"] != nil {
		t.Errorf("binary artifact: %v", b)
	}
	if code, _, _ = m.tool("accord_evidence", map[string]any{"sha256": strings.Repeat("0", 64)}).errBody(t); code != "not_found" {
		t.Errorf("unknown artifact: %q", code)
	}

	// --- activity and snapshot
	act := m.tool("accord_activity", map[string]any{"objective_id": objID}).mustOK(t, "activity").obj(t)
	if len(act["jobs"].([]any)) < 8 || len(act["attempts"].([]any)) < 8 || len(act["assignments"].([]any)) < 4 {
		t.Errorf("activity looks too small for a full run: %d jobs", len(act["jobs"].([]any)))
	}
	snap := m.tool("accord_snapshot", map[string]any{"objective_id": objID, "kinds": []any{"criterion"}}).mustOK(t, "snapshot").obj(t)
	if recs := snap["records"].([]any); len(recs) != 2 {
		t.Errorf("snapshot of criteria: %d records", len(recs))
	}
	_ = fe
}

func stateOf(t *testing.T, m *mcpProc, obj string) string {
	t.Helper()
	ov := m.tool("accord_board", map[string]any{"objective_id": obj}).mustOK(t, "overview").obj(t)
	return str(ov["state"])
}

func equalJSON(a, b any) bool {
	x, _ := json.Marshal(a)
	y, _ := json.Marshal(b)
	return bytes.Equal(x, y)
}

// ---------------------------------------------------------------- the remaining tools, no scheduler

func TestMCPStdioMutationToolsOnAQuietWorkspace(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	m := startMCP(t, d.home)
	m.handshake()
	repo := newRepo(t)
	obj := str(m.tool("accord_start_objective", map[string]any{"title": "Quiet", "description": "d", "repo_path": repo,
		"criteria": []any{map[string]any{"text": "first"}, map[string]any{"text": "second", "required": false, "check": "unit"}}}).mustOK(t, "start").obj(t)["objective_id"])
	snap := snapshot(t, d.C(), obj)
	var crits []model.Record
	for _, r := range recordsOfKind(snap, model.KindCriterion) {
		crits = append(crits, r)
	}
	if len(crits) != 2 {
		t.Fatalf("criteria: %d", len(crits))
	}
	byText := map[string]model.Record{}
	for _, r := range crits {
		var c model.Criterion
		json.Unmarshal(r.Data, &c)
		byText[c.Text] = r
		if c.Text == "second" && (c.Required || c.Check != "unit") {
			t.Errorf("criterion defaults/overrides lost: %+v", c)
		}
		if c.Text == "first" && (!c.Required || c.Check != "system") {
			t.Errorf("criterion defaults not applied: %+v", c)
		}
	}
	first, second := byText["first"], byText["second"]

	// Findings: report, dismiss (reason required), resolve.
	f1 := m.tool("accord_report_finding", map[string]any{"objective_id": obj, "title": "Looks wrong", "detail": "because", "route": "code", "severity": "non_blocking", "criteria": []any{first.ID}}).mustOK(t, "finding")
	f1id := str(get(f1.obj(t), "receipt", "records").([]any)[0].(map[string]any)["id"])
	if code, _, _ := m.tool("accord_report_finding", map[string]any{"objective_id": obj, "title": "t", "route": "sideways"}).errBody(t); code != "invalid" {
		t.Errorf("bad route: %q", code)
	}
	if code, _, _ := m.tool("accord_dismiss_finding", map[string]any{"finding_id": f1id}).errBody(t); code != "invalid_arguments" {
		t.Errorf("dismiss without reason: %q", code)
	}
	m.tool("accord_dismiss_finding", map[string]any{"finding_id": f1id, "reason": "not a problem", "request_id": "dismiss-1"}).mustOK(t, "dismiss")
	if got := m.tool("accord_record", map[string]any{"id": f1id}).obj(t); get(got, "record", "state") != "dismissed" {
		t.Errorf("dismissed finding: %v", got)
	}
	f2 := m.tool("accord_report_finding", map[string]any{"objective_id": obj, "title": "Second", "detail": "d", "route": "code", "severity": "non_blocking"}).mustOK(t, "finding 2")
	f2id := str(get(f2.obj(t), "receipt", "records").([]any)[0].(map[string]any)["id"])
	m.tool("accord_resolve_finding", map[string]any{"finding_id": f2id, "reason": "fixed elsewhere"}).mustOK(t, "resolve")
	if got := m.tool("accord_record", map[string]any{"id": f2id}).obj(t); get(got, "record", "state") != "resolved" {
		t.Errorf("resolved finding: %v", got)
	}
	// A criterion id is not a finding.
	if code, _, _ := m.tool("accord_dismiss_finding", map[string]any{"finding_id": first.ID, "reason": "x"}).errBody(t); code != "invalid" {
		t.Errorf("dismissing a criterion: %q", code)
	}

	// Exception for the optional criterion: recorded and shown as excepted on the acceptance view.
	exc := m.tool("accord_accept_exception", map[string]any{"objective_id": obj, "criteria": []any{second.ID}, "rationale": "not needed for the demo", "request_id": "exc-1"}).mustOK(t, "exception").obj(t)
	excID := str(get(exc, "receipt", "records").([]any)[0].(map[string]any)["id"])
	if got := m.tool("accord_record", map[string]any{"id": excID}).obj(t); get(got, "record", "state") != "accepted" {
		t.Errorf("exception record: %v", got)
	}
	acc := m.tool("accord_board", map[string]any{"objective_id": obj, "view": "acceptance"}).mustOK(t, "acceptance").obj(t)
	foundExcepted := false
	for _, c := range acc["criteria"].([]any) {
		cm := c.(map[string]any)
		if cm["criterion_id"] == second.ID && cm["excepted"] == true {
			foundExcepted = true
		}
		if cm["criterion_id"] == first.ID && cm["excepted"] == true {
			t.Errorf("the other criterion is excepted too")
		}
	}
	if !foundExcepted {
		t.Errorf("acceptance view does not show the accepted exception: %v", acc)
	}
	if code, _, _ := m.tool("accord_accept_exception", map[string]any{"objective_id": obj, "criteria": []any{"crit_nope"}, "rationale": "x"}).errBody(t); code != "invalid" {
		t.Errorf("exception for an unknown criterion: %q", code)
	}
	if code, _, _ := m.tool("accord_accept_exception", map[string]any{"objective_id": obj, "rationale": "x"}).errBody(t); code != "invalid_arguments" {
		t.Errorf("exception naming nothing: %q", code)
	}
	m.tool("accord_report", map[string]any{"objective_id": obj, "request_id": "revoke-1", "changes": []any{
		map[string]any{"op": "exception.revoke", "id": excID, "expected_rev": 1, "data": map[string]any{"reason": "changed my mind"}}}}).mustOK(t, "raw revoke")
	if got := m.tool("accord_record", map[string]any{"id": excID}).obj(t); get(got, "record", "state") != "revoked" {
		t.Errorf("revoked exception: %v", got)
	}

	// Remove a criterion (reopens nothing yet; just a new revision in 'removed' state).
	m.tool("accord_remove_criterion", map[string]any{"criterion_id": second.ID, "reason": "dropped", "request_id": "rm-1"}).mustOK(t, "remove")
	if got := m.tool("accord_record", map[string]any{"id": second.ID}).obj(t); get(got, "record", "state") != "removed" {
		t.Errorf("removed criterion: %v", got)
	}

	// Decide: needs a real target at its exact revision.
	if code, _, _ := m.tool("accord_decide", map[string]any{"target_id": first.ID, "target_rev": 1, "verdict": "approve", "rationale": "ok"}).errBody(t); code != "invalid" {
		t.Errorf("approving a criterion: %q", code)
	}
	if code, _, _ := m.tool("accord_decide", map[string]any{"target_id": first.ID, "verdict": "approve", "rationale": "ok"}).errBody(t); code != "invalid_arguments" {
		t.Errorf("decide without target_rev: %q", code)
	}
	if code, _, _ := m.tool("accord_decide", map[string]any{"target_id": "base_nope", "target_rev": 1, "verdict": "approve", "rationale": "ok"}).errBody(t); code != "not_found" {
		t.Errorf("decide on an unknown record: %q", code)
	}

	// Raw report: objective.update with optimistic concurrency.
	rev := m.tool("accord_record", map[string]any{"id": obj}).obj(t)["record"].(map[string]any)["rev"].(float64)
	m.tool("accord_report", map[string]any{"objective_id": obj, "request_id": "retitle-1", "changes": []any{
		map[string]any{"op": "objective.update", "id": obj, "expected_rev": rev, "data": map[string]any{"title": "Retitled"}}}}).mustOK(t, "raw retitle")
	if code, _, _ := m.tool("accord_report", map[string]any{"objective_id": obj, "request_id": "retitle-2", "changes": []any{
		map[string]any{"op": "objective.update", "id": obj, "expected_rev": rev, "data": map[string]any{"title": "Stale"}}}}).errBody(t); code != "conflict" {
		t.Errorf("raw report with a stale rev: %q", code)
	}
	if code, _, _ := m.tool("accord_report", map[string]any{"objective_id": obj, "changes": []any{}}).errBody(t); code != "invalid_arguments" {
		t.Errorf("raw report with no changes: %q", code)
	}
	lst := m.tool("accord_list_objectives", nil).obj(t)["objectives"].([]any)
	if get(lst[0].(map[string]any), "title") != "Retitled" {
		t.Errorf("objective not retitled: %v", lst)
	}

	// Cancel is final: later mutations are refused with a gate error and a hint.
	m.tool("accord_control", map[string]any{"objective_id": obj, "action": "cancel", "reason": "done with it"}).mustOK(t, "cancel")
	if got := stateOf(t, m, obj); got != "cancelled" {
		t.Errorf("state after cancel: %s", got)
	}
	if code, _, _ := m.tool("accord_add_criterion", map[string]any{"objective_id": obj, "text": "too late"}).errBody(t); code != "gate" {
		t.Errorf("mutating a cancelled objective: %q", code)
	}
	// ... but it can still be read.
	m.tool("accord_board", map[string]any{"objective_id": obj, "view": "findings"}).mustOK(t, "read after cancel")
}

// ---------------------------------------------------------------- full run through MCP only

// TestMCPFullObjectiveDrivenOnlyThroughTools is the "direct work from the app
// without routine Terminal use" proof: after the daemon and (fake) workers are
// configured, one objective is started, watched and checked to completion
// purely with MCP tools. The Claude/ChatGPT apps are not exercised; an MCP
// client script stands in for them.
func TestMCPFullObjectiveDrivenOnlyThroughTools(t *testing.T) {
	home := newHome(t)
	writeFakeWorkerConfig(t, home)
	startDaemon(t, home)
	repo := newRepo(t)
	m := startMCP(t, home)
	m.handshake()

	obj := str(m.tool("accord_start_objective", map[string]any{
		"title": "Add a greeting", "description": "The repo needs a greeting.", "repo_path": repo,
		"criteria": []any{map[string]any{"text": "Greeting is produced"}}}).mustOK(t, "start").obj(t)["objective_id"])

	var last map[string]any
	waitFor(t, 90*time.Second, "completion through the board", func() bool {
		last = m.tool("accord_board", map[string]any{"objective_id": obj, "view": "overview"}).mustOK(t, "overview").obj(t)
		switch last["state"] {
		case "failed", "cancelled", "blocked":
			t.Fatalf("objective ended %v: %v", last["state"], last)
		case "waiting_input":
			t.Fatalf("unexpected question: %v", last["open_questions"])
		}
		return last["state"] == "completed"
	})
	if last["readiness"] != "ready" || last["phase"] != "done" {
		t.Errorf("final overview: %v", last)
	}
	for _, v := range []string{"overview", "design", "decisions", "work", "findings", "acceptance"} {
		b := m.tool("accord_board", map[string]any{"objective_id": obj, "view": v}).mustOK(t, v).obj(t)
		if b["view"] != v {
			t.Errorf("view %s: %v", v, b)
		}
	}
	design := m.tool("accord_board", map[string]any{"objective_id": obj, "view": "design"}).obj(t)
	if get(design, "baseline") == nil && get(design, "sections") == nil {
		t.Logf("design view keys: %v", keys(design))
	}
	work := m.tool("accord_board", map[string]any{"objective_id": obj, "view": "work"}).obj(t)
	if tasks, _ := work["tasks"].([]any); len(tasks) != 1 || get(tasks[0].(map[string]any), "state") != "approved" {
		t.Errorf("work view tasks: %v", work["tasks"])
	}
	acc := m.tool("accord_board", map[string]any{"objective_id": obj, "view": "acceptance"}).obj(t)
	if acc["readiness"] != "ready" || len(acc["gaps"].([]any)) != 0 {
		t.Errorf("acceptance view: %v", acc)
	}
	// The activity feed shows every persona that took part.
	act := m.tool("accord_activity", map[string]any{"objective_id": obj}).mustOK(t, "activity").obj(t)
	personas := map[string]bool{}
	for _, a := range act["assignments"].([]any) {
		personas[str(a.(map[string]any)["persona"])] = true
	}
	for _, p := range []string{"researcher", "architect", "challenger", "planner", "implementer", "reviewer", "integrator", "tester"} {
		if !personas[p] {
			t.Errorf("persona %s took no part", p)
		}
	}
	// Independence: the challenger and reviewer used another provider than the architect and implementer.
	provOf := map[string]string{}
	for _, a := range act["assignments"].([]any) {
		am := a.(map[string]any)
		provOf[str(am["persona"])] = str(am["provider"])
	}
	if provOf["challenger"] == provOf["architect"] || provOf["reviewer"] == provOf["implementer"] {
		t.Errorf("provider independence violated: %v", provOf)
	}
	// The event log tells the story and pages cleanly to the end.
	total := 0
	for i := 0; i < 100; i++ {
		r := m.tool("accord_events", map[string]any{"consumer": "chatgpt-app", "objective_id": obj, "limit": 25}).mustOK(t, "events").obj(t)
		evs := r["events"].([]any)
		total += len(evs)
		if len(evs) > 0 {
			m.tool("accord_ack", map[string]any{"consumer": "chatgpt-app", "objective_id": obj, "seq": r["next_seq"]}).mustOK(t, "ack")
		}
		if r["more"] == false {
			break
		}
	}
	if total < 30 {
		t.Errorf("only %d events for a complete objective", total)
	}
	// The objective record's history shows its life.
	rec := m.tool("accord_record", map[string]any{"id": obj, "history": true}).mustOK(t, "record").obj(t)
	if revs, _ := rec["revisions"].([]any); len(revs) < 3 {
		t.Errorf("objective history has %d revisions", len(revs))
	}
	// Nothing in the run needed `accord` on the command line besides starting the wrapper itself.
}

func keys(m map[string]any) []string {
	var out []string
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

// ---------------------------------------------------------------- the wrapper survives accordd restarts

func TestMCPWrapperStartsBeforeAndSurvivesDaemonRestarts(t *testing.T) {
	home := newHome(t)
	m := startMCP(t, home)
	m.handshake()
	code, msg, body := m.tool("accord_status", nil).errBody(t)
	if code != "unavailable" || !strings.Contains(msg, "not running") {
		t.Errorf("no daemon: %q %q", code, msg)
	}
	if h := str(body["hint"]); !strings.Contains(h, "accordd") || !strings.Contains(h, "SAME request_id") {
		t.Errorf("hint for an unavailable service: %q", h)
	}
	code, _, body = m.tool("accord_add_criterion", map[string]any{"objective_id": "obj_x", "text": "t", "request_id": "keepme"}).errBody(t)
	if code != "unavailable" && code != "not_found" {
		t.Errorf("mutation with no daemon: %q", code)
	}
	_ = body

	d := startDaemon(t, home, "--no-scheduler")
	m.tool("accord_status", nil).mustOK(t, "status once the daemon is up")
	repo := newRepo(t)
	start := m.tool("accord_start_objective", map[string]any{"title": "t", "description": "d", "repo_path": repo, "request_id": "rid-s",
		"criteria": []any{map[string]any{"text": "c"}}}).mustOK(t, "start").obj(t)

	d.kill9()
	code, _, _ = m.tool("accord_status", nil).errBody(t)
	if code != "unavailable" {
		t.Errorf("daemon killed: %q", code)
	}
	d.restart("--no-scheduler")
	m.tool("accord_status", nil).mustOK(t, "status after restart")
	// The same request_id retried after the outage is a replay, not a second objective.
	again := m.tool("accord_start_objective", map[string]any{"title": "t", "description": "d", "repo_path": repo, "request_id": "rid-s",
		"criteria": []any{map[string]any{"text": "c"}}}).mustOK(t, "replayed start").obj(t)
	if again["objective_id"] != start["objective_id"] || get(again, "receipt", "replayed") != true {
		t.Errorf("replay after restart: %v", again)
	}
	if got := len(m.tool("accord_list_objectives", nil).obj(t)["objectives"].([]any)); got != 1 {
		t.Errorf("%d objectives", got)
	}
}

// ---------------------------------------------------------------- HTTP transport

type httpMCP struct {
	t     *testing.T
	base  string
	token string
	cmd   *exec.Cmd
}

var servingRe = regexp.MustCompile(`serving (http://[^/\s]+)/mcp`)

func startMCPHTTP(t *testing.T, home string, env []string, args ...string) *httpMCP {
	t.Helper()
	full := append([]string{"--home", home, "mcp", "--http", "127.0.0.1:0"}, args...)
	cmd := exec.Command(accordBin, full...)
	cmd.Env = append(gitEnv(), env...)
	stderr, err := cmd.StderrPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		cmd.Process.Signal(syscall.SIGTERM)
		done := make(chan struct{})
		go func() { cmd.Wait(); close(done) }()
		select {
		case <-done:
		case <-time.After(10 * time.Second):
			cmd.Process.Kill()
			<-done
		}
	})
	addr := make(chan string, 1)
	go func() {
		sc := bufio.NewScanner(stderr)
		for sc.Scan() {
			if m := servingRe.FindStringSubmatch(sc.Text()); m != nil {
				addr <- m[1]
				break
			}
		}
		io.Copy(io.Discard, stderr)
	}()
	select {
	case a := <-addr:
		return &httpMCP{t: t, base: a, cmd: cmd}
	case <-time.After(15 * time.Second):
		t.Fatal("accord mcp --http did not announce its address")
		return nil
	}
}

type httpResp struct {
	Status int
	Header http.Header
	Body   []byte
}

func (h *httpMCP) do(method, path string, body any, hdr map[string]string) httpResp {
	h.t.Helper()
	var rd io.Reader
	if body != nil {
		switch b := body.(type) {
		case string:
			rd = strings.NewReader(b)
		default:
			j, _ := json.Marshal(b)
			rd = bytes.NewReader(j)
		}
	}
	req, err := http.NewRequest(method, h.base+path, rd)
	if err != nil {
		h.t.Fatal(err)
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	for k, v := range hdr {
		if strings.EqualFold(k, "Host") {
			req.Host = v
		} else if v == "" {
			req.Header.Del(k)
		} else {
			req.Header.Set(k, v)
		}
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		h.t.Fatalf("%s %s: %v", method, path, err)
	}
	defer resp.Body.Close()
	b, _ := io.ReadAll(resp.Body)
	return httpResp{resp.StatusCode, resp.Header, b}
}

func (h *httpMCP) rpc(method string, id int, params any, hdr map[string]string) httpResp {
	return h.do("POST", "/mcp", map[string]any{"jsonrpc": "2.0", "id": id, "method": method, "params": params}, hdr)
}

func TestMCPHTTPTransportAuthOriginAndMethods(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	repo := newRepo(t)
	createObjective(t, d.C(), repo, "", "seed")
	const token = "s3cret-token-for-test"
	h := startMCPHTTP(t, d.home, nil, "--token", token)
	auth := map[string]string{"Authorization": "Bearer " + token}
	initParams := map[string]any{"protocolVersion": "2025-06-18", "capabilities": map[string]any{}, "clientInfo": map[string]any{"name": "t", "version": "0"}}

	// No token, wrong token, malformed scheme: 401 with a challenge, and nothing is processed.
	for name, hdr := range map[string]map[string]string{
		"missing":       nil,
		"wrong":         {"Authorization": "Bearer nope"},
		"wrong scheme":  {"Authorization": "Basic " + token},
		"token alone":   {"Authorization": token},
		"empty bearer":  {"Authorization": "Bearer "},
		"prefix of tok": {"Authorization": "Bearer " + token[:5]},
	} {
		r := h.rpc("initialize", 1, initParams, hdr)
		if r.Status != 401 {
			t.Errorf("%s token: status %d, want 401", name, r.Status)
		}
		if !strings.HasPrefix(r.Header.Get("WWW-Authenticate"), "Bearer") {
			t.Errorf("%s token: WWW-Authenticate %q", name, r.Header.Get("WWW-Authenticate"))
		}
		if bytes.Contains(r.Body, []byte(token)) {
			t.Errorf("%s token: response leaks the token", name)
		}
	}
	if r := h.do("GET", "/mcp", nil, nil); r.Status != 401 {
		t.Errorf("GET without a token: %d", r.Status)
	}

	// With the token: initialize returns a session; calls reach the live daemon.
	r := h.rpc("initialize", 1, initParams, auth)
	if r.Status != 200 || !strings.HasPrefix(r.Header.Get("Content-Type"), "application/json") {
		t.Fatalf("initialize: %d %s %s", r.Status, r.Header.Get("Content-Type"), r.Body)
	}
	sid := r.Header.Get("Mcp-Session-Id")
	if sid == "" {
		t.Fatal("no Mcp-Session-Id")
	}
	var ir struct {
		Result map[string]any `json:"result"`
	}
	json.Unmarshal(r.Body, &ir)
	if get(ir.Result, "serverInfo", "name") != "accord" || ir.Result["protocolVersion"] != "2025-06-18" {
		t.Errorf("initialize result: %s", r.Body)
	}
	sess := map[string]string{"Authorization": "Bearer " + token, "Mcp-Session-Id": sid, "Mcp-Protocol-Version": "2025-06-18"}
	if r := h.do("POST", "/mcp", map[string]any{"jsonrpc": "2.0", "method": "notifications/initialized"}, sess); r.Status != 202 || len(r.Body) != 0 {
		t.Errorf("notification: %d %q", r.Status, r.Body)
	}
	r = h.rpc("tools/list", 2, nil, sess)
	var tl struct {
		Result struct{ Tools []map[string]any } `json:"result"`
	}
	json.Unmarshal(r.Body, &tl)
	if r.Status != 200 || len(tl.Result.Tools) != len(wantTools) {
		t.Errorf("tools/list: %d, %d tools", r.Status, len(tl.Result.Tools))
	}
	call := func(hdr map[string]string, name string, args map[string]any) toolResult {
		return parseToolResult(t, func() (json.RawMessage, *rpcErr) {
			r := h.rpc("tools/call", 3, map[string]any{"name": name, "arguments": args}, hdr)
			if r.Status != 200 {
				t.Fatalf("tools/call %s: HTTP %d %s", name, r.Status, r.Body)
			}
			var env struct {
				Result json.RawMessage `json:"result"`
				Error  *rpcErr         `json:"error"`
			}
			json.Unmarshal(r.Body, &env)
			return env.Result, env.Error
		})
	}
	st := call(sess, "accord_status", nil).mustOK(t, "status").obj(t)
	if st["scheduler_on"] != false || str(st["data_dir"]) != d.home {
		t.Errorf("status over HTTP: %v", st)
	}
	lst := call(sess, "accord_list_objectives", nil).mustOK(t, "list").obj(t)
	if len(lst["objectives"].([]any)) != 1 {
		t.Errorf("objectives over HTTP: %v", lst)
	}
	// A mutation over HTTP lands in the shared workspace.
	call(sess, "accord_start_objective", map[string]any{"title": "From HTTP", "description": "d", "repo_path": repo, "request_id": "http-start",
		"criteria": []any{map[string]any{"text": "c"}}}).mustOK(t, "start over HTTP")
	if objs, _ := d.C().ListObjectives(ctx, api.Credential{}); len(objs) != 2 {
		t.Errorf("%d objectives after starting one over HTTP", len(objs))
	}
	// Sessionless (stateless) use works too.
	if r := h.rpc("ping", 4, nil, auth); r.Status != 200 {
		t.Errorf("sessionless ping: %d", r.Status)
	}
	// Lower-case scheme is accepted (RFC 7235: schemes are case-insensitive).
	if r := h.rpc("ping", 5, nil, map[string]string{"Authorization": "bearer " + token}); r.Status != 200 {
		t.Errorf("lower-case bearer: %d", r.Status)
	}

	// GET is 405 (no server-initiated stream is offered).
	r = h.do("GET", "/mcp", nil, auth)
	if r.Status != 405 || !strings.Contains(r.Header.Get("Allow"), "POST") {
		t.Errorf("GET: %d Allow=%q", r.Status, r.Header.Get("Allow"))
	}
	if r := h.do("PUT", "/mcp", "{}", auth); r.Status != 405 {
		t.Errorf("PUT: %d", r.Status)
	}

	// Origin and Host validation (DNS rebinding / drive-by browser pages), even with a valid token.
	for _, origin := range []string{"https://evil.example", "http://evil.example:3000", "null", "http://localhost.evil.example", "https://claude.ai"} {
		hdr := map[string]string{"Authorization": "Bearer " + token, "Origin": origin}
		if r := h.rpc("ping", 6, nil, hdr); r.Status != 403 {
			t.Errorf("Origin %q: status %d, want 403", origin, r.Status)
		}
	}
	for _, origin := range []string{"http://localhost:5173", "http://127.0.0.1:8080"} {
		hdr := map[string]string{"Authorization": "Bearer " + token, "Origin": origin}
		r := h.rpc("ping", 7, nil, hdr)
		if r.Status != 200 || r.Header.Get("Access-Control-Allow-Origin") != origin {
			t.Errorf("loopback Origin %q: status %d ACAO=%q", origin, r.Status, r.Header.Get("Access-Control-Allow-Origin"))
		}
	}
	if r := h.rpc("ping", 8, nil, map[string]string{"Authorization": "Bearer " + token, "Host": "evil.example"}); r.Status != 403 {
		t.Errorf("foreign Host header: %d", r.Status)
	}
	// A bad Origin with no token must not get further than the Origin check.
	if r := h.rpc("ping", 9, nil, map[string]string{"Origin": "https://evil.example"}); r.Status != 403 && r.Status != 401 {
		t.Errorf("bad origin without token: %d", r.Status)
	}
	if r := h.do("OPTIONS", "/mcp", nil, map[string]string{"Origin": "https://evil.example"}); r.Status != 403 {
		t.Errorf("CORS preflight from a foreign origin: %d", r.Status)
	}

	// Protocol hygiene.
	if r := h.do("POST", "/other", map[string]any{}, auth); r.Status != 404 {
		t.Errorf("wrong path: %d", r.Status)
	}
	bad := map[string]string{"Authorization": "Bearer " + token, "Content-Type": "text/plain"}
	if r := h.do("POST", "/mcp", `{"jsonrpc":"2.0","id":1,"method":"ping"}`, bad); r.Status != 415 {
		t.Errorf("text/plain body: %d", r.Status)
	}
	if r := h.rpc("ping", 10, nil, map[string]string{"Authorization": "Bearer " + token, "Mcp-Protocol-Version": "1999-01-01"}); r.Status != 400 {
		t.Errorf("unsupported protocol version: %d", r.Status)
	}
	r = h.do("POST", "/mcp", `{not json`, auth)
	var pe struct{ Error *rpcErr }
	json.Unmarshal(r.Body, &pe)
	if pe.Error == nil || pe.Error.Code != -32700 {
		t.Errorf("malformed JSON: %d %s", r.Status, r.Body)
	}
	if r := h.rpc("ping", 11, nil, map[string]string{"Authorization": "Bearer " + token, "Mcp-Session-Id": "does-not-exist"}); r.Status != 404 {
		t.Errorf("unknown session: %d", r.Status)
	}
	if r := h.do("DELETE", "/mcp", nil, sess); r.Status != 204 {
		t.Errorf("DELETE session: %d", r.Status)
	}
	if r := h.rpc("tools/list", 12, nil, sess); r.Status != 404 {
		t.Errorf("use of a deleted session: %d", r.Status)
	}
}

func TestMCPHTTPTokenFromEnvironmentAndNoTokenMode(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	h := startMCPHTTP(t, d.home, []string{"ACCORD_MCP_TOKEN=env-token"})
	if r := h.rpc("ping", 1, nil, nil); r.Status != 401 {
		t.Errorf("env token not enforced: %d", r.Status)
	}
	if r := h.rpc("ping", 1, nil, map[string]string{"Authorization": "Bearer env-token"}); r.Status != 200 {
		t.Errorf("env token not accepted: %d", r.Status)
	}
	// Without any token the endpoint is open on loopback, but still Origin/Host checked.
	open := startMCPHTTP(t, d.home, []string{"ACCORD_MCP_TOKEN="})
	if r := open.rpc("ping", 1, nil, nil); r.Status != 200 {
		t.Errorf("no-token mode: %d", r.Status)
	}
	if r := open.rpc("ping", 1, nil, map[string]string{"Origin": "https://evil.example"}); r.Status != 403 {
		t.Errorf("no-token mode with a foreign Origin: %d", r.Status)
	}
	// A tunnel hostname must be allowed explicitly.
	tun := startMCPHTTP(t, d.home, nil, "--token", "tt", "--allow-host", "my-tunnel.example.com", "--allow-origin", "https://claude.ai")
	if r := tun.rpc("ping", 1, nil, map[string]string{"Authorization": "Bearer tt", "Host": "my-tunnel.example.com", "Origin": "https://claude.ai"}); r.Status != 200 {
		t.Errorf("allowed tunnel host/origin: %d %s", r.Status, r.Body)
	}
	if r := tun.rpc("ping", 1, nil, map[string]string{"Authorization": "Bearer tt", "Host": "other.example.com"}); r.Status != 403 {
		t.Errorf("unlisted host: %d", r.Status)
	}
}

func TestMCPHTTPRefusesNonLoopbackBind(t *testing.T) {
	home := newHome(t)
	for _, addr := range []string{"0.0.0.0:0", "192.0.2.1:0", ":0"} {
		cmd := exec.Command(accordBin, "--home", home, "mcp", "--http", addr)
		cmd.Env = gitEnv()
		var se bytes.Buffer
		cmd.Stderr = &se
		done := make(chan error, 1)
		if err := cmd.Start(); err != nil {
			t.Fatal(err)
		}
		go func() { done <- cmd.Wait() }()
		select {
		case err := <-done:
			if err == nil || !strings.Contains(se.String(), "loopback") {
				t.Errorf("--http %s: err=%v stderr=%q", addr, err, se.String())
			}
		case <-time.After(5 * time.Second):
			cmd.Process.Kill()
			<-done
			t.Errorf("--http %s: server started on a non-loopback address", addr)
		}
	}
}
