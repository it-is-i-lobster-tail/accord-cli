package mcp

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/rpc/rpctest"
)

func fixture() *rpctest.Fake {
	f := rpctest.New()
	f.Put("obj_1", model.KindObjective, "obj_1", 5, model.ObjWaitingInput, model.Objective{Title: "Add login", RepoPath: "/r", Phase: model.PhaseDesign, Readiness: model.NotReady})
	f.Put("obj_2", model.KindObjective, "obj_2", 1, model.ObjCompleted, model.Objective{Title: "Old"})
	f.Put("crit_1", model.KindCriterion, "obj_1", 2, model.CritActive, model.Criterion{Text: "login works", Required: true, Check: model.CheckSystem})
	f.Put("q_1", model.KindQuestion, "obj_1", 1, model.QuestionOpen, model.Question{Title: "Which DB?", Options: []model.Option{{Key: "pg", Label: "Postgres"}, {Key: "sqlite", Label: "SQLite"}}})
	f.Put("q_2", model.KindQuestion, "obj_1", 2, model.QuestionAnswered, model.Question{Title: "Done?"})
	f.Put("q_3", model.KindQuestion, "obj_2", 1, model.QuestionOpen, model.Question{Title: "Ignored (completed objective)"})
	f.Put("base_1", model.KindBaseline, "obj_1", 3, model.BaselineProposed, model.Baseline{Round: 1})
	f.Put("task_1", model.KindTask, "obj_1", 4, model.TaskInReview, model.Task{Title: "t", CandidateCommit: "abc123"})
	f.Put("find_1", model.KindFinding, "obj_1", 1, model.FindingOpen, model.Finding{Title: "bug"})
	f.EventLog = []model.Event{{Seq: 1, ObjectiveID: "obj_1"}, {Seq: 2, ObjectiveID: "obj_1"}}
	f.Artifacts["aaa"] = []byte("PASS: all good\n")
	f.Artifacts["bbb"] = []byte{0x89, 'P', 'N', 'G', 0, 0, 1, 2}
	f.Artifacts["ccc"] = bytes.Repeat([]byte("x"), 100<<10)
	return f
}

type harness struct {
	t  *testing.T
	f  *rpctest.Fake
	s  *Server
	ss *session
	id int
}

func newHarness(t *testing.T, version string) *harness {
	f := fixture()
	s := NewServer(f, "1.2.3")
	s.Logf = t.Logf
	return &harness{t: t, f: f, s: s, ss: newSession(version)}
}

func (h *harness) rpc(method string, params any) *message {
	h.t.Helper()
	h.id++
	b, _ := json.Marshal(map[string]any{"jsonrpc": "2.0", "id": h.id, "method": method, "params": params})
	out := h.s.handlePayload(context.Background(), h.ss, b)
	var m message
	if err := json.Unmarshal(out, &m); err != nil {
		h.t.Fatalf("bad response %s: %v", out, err)
	}
	return &m
}

type toolOut struct {
	Content []struct {
		Type string `json:"type"`
		Text string `json:"text"`
	} `json:"content"`
	StructuredContent json.RawMessage `json:"structuredContent"`
	IsError           bool            `json:"isError"`
}

func (h *harness) tool(name string, args any) (toolOut, map[string]any) {
	h.t.Helper()
	m := h.rpc("tools/call", map[string]any{"name": name, "arguments": args})
	if m.Error != nil {
		h.t.Fatalf("%s: rpc error %+v", name, m.Error)
	}
	var out toolOut
	if err := json.Unmarshal(m.Result, &out); err != nil {
		h.t.Fatal(err)
	}
	if len(out.Content) != 1 || out.Content[0].Type != "text" {
		h.t.Fatalf("%s: content %s", name, m.Result)
	}
	var body map[string]any
	if err := json.Unmarshal([]byte(out.Content[0].Text), &body); err != nil {
		h.t.Fatalf("%s: text is not a JSON object: %s", name, out.Content[0].Text)
	}
	return out, body
}

func (h *harness) ok(name string, args any) map[string]any {
	h.t.Helper()
	out, body := h.tool(name, args)
	if out.IsError {
		h.t.Fatalf("%s: unexpected error %v", name, body)
	}
	return body
}

func (h *harness) lastReport() api.ReportRequest {
	h.t.Helper()
	c, ok := h.f.Last("report")
	if !ok {
		h.t.Fatal("no report")
	}
	return c.Params.(api.ReportRequest)
}

func TestInitializeNegotiation(t *testing.T) {
	for _, tc := range []struct{ req, want string }{
		{Version20250618, Version20250618}, {Version20250326, Version20250326},
		{Version20241105, Version20241105}, {"1999-01-01", LatestProtocolVersion},
	} {
		h := newHarness(t, LatestProtocolVersion)
		m := h.rpc("initialize", map[string]any{"protocolVersion": tc.req, "capabilities": map[string]any{}, "clientInfo": map[string]any{"name": "test", "version": "1"}})
		var res struct {
			ProtocolVersion string         `json:"protocolVersion"`
			Capabilities    map[string]any `json:"capabilities"`
			ServerInfo      map[string]any `json:"serverInfo"`
			Instructions    string         `json:"instructions"`
		}
		json.Unmarshal(m.Result, &res)
		if res.ProtocolVersion != tc.want || res.Capabilities["tools"] == nil || res.ServerInfo["name"] != "accord" || res.ServerInfo["version"] != "1.2.3" || res.Instructions == "" {
			t.Errorf("%s: %s", tc.req, m.Result)
		}
		if h.ss.protocolVersion() != tc.want {
			t.Errorf("session version %s", h.ss.protocolVersion())
		}
	}
}

func TestProtocolErrors(t *testing.T) {
	h := newHarness(t, LatestProtocolVersion)
	if m := h.rpc("nope/nope", nil); m.Error == nil || m.Error.Code != codeMethodNotFound {
		t.Fatalf("%+v", m)
	}
	if m := h.rpc("tools/call", map[string]any{"name": "no_such_tool"}); m.Error == nil || m.Error.Code != codeInvalidParams {
		t.Fatalf("%+v", m)
	}
	if m := h.rpc("ping", nil); m.Error != nil || string(m.Result) != "{}" {
		t.Fatalf("ping %+v", m)
	}
	out := h.s.handlePayload(context.Background(), h.ss, []byte(`{not json`))
	if !strings.Contains(string(out), "-32700") {
		t.Fatalf("parse error: %s", out)
	}
	if out := h.s.handlePayload(context.Background(), h.ss, []byte(`{"jsonrpc":"2.0","method":"notifications/initialized"}`)); out != nil {
		t.Fatalf("notification answered: %s", out)
	}
	batch := h.s.handlePayload(context.Background(), h.ss, []byte(`[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/initialized"},{"jsonrpc":"2.0","id":2,"method":"ping"}]`))
	var arr []message
	if json.Unmarshal(batch, &arr); len(arr) != 2 {
		t.Fatalf("batch: %s", batch)
	}
}

func TestToolsListSchemas(t *testing.T) {
	h := newHarness(t, LatestProtocolVersion)
	m := h.rpc("tools/list", map[string]any{})
	var res struct {
		Tools []struct {
			Name        string         `json:"name"`
			Title       string         `json:"title"`
			Description string         `json:"description"`
			InputSchema map[string]any `json:"inputSchema"`
			Annotations map[string]any `json:"annotations"`
		} `json:"tools"`
	}
	if err := json.Unmarshal(m.Result, &res); err != nil {
		t.Fatal(err)
	}
	want := []string{"accord_status", "accord_list_objectives", "accord_start_objective", "accord_board", "accord_snapshot", "accord_questions",
		"accord_answer_question", "accord_add_criterion", "accord_update_criterion", "accord_remove_criterion", "accord_decide",
		"accord_accept_exception", "accord_report_finding", "accord_dismiss_finding", "accord_resolve_finding", "accord_control",
		"accord_events", "accord_ack", "accord_record", "accord_activity", "accord_evidence", "accord_report"}
	seen := map[string]bool{}
	readOnly := map[string]bool{"accord_status": true, "accord_list_objectives": true, "accord_board": true, "accord_snapshot": true,
		"accord_questions": true, "accord_events": true, "accord_record": true, "accord_activity": true, "accord_evidence": true}
	for _, tl := range res.Tools {
		seen[tl.Name] = true
		if tl.Description == "" || tl.Title == "" {
			t.Errorf("%s: missing description/title", tl.Name)
		}
		sc := tl.InputSchema
		if sc["type"] != "object" {
			t.Errorf("%s: schema type %v", tl.Name, sc["type"])
		}
		p, ok := sc["properties"].(map[string]any)
		if !ok {
			t.Errorf("%s: no properties", tl.Name)
		}
		if req, ok := sc["required"].([]any); ok {
			for _, r := range req {
				if _, ok := p[r.(string)]; !ok {
					t.Errorf("%s: required %v not in properties", tl.Name, r)
				}
			}
		}
		for k, v := range p {
			pm := v.(map[string]any)
			if pm["type"] == nil || (pm["description"] == nil && k != "") {
				t.Errorf("%s.%s: property needs type and description", tl.Name, k)
			}
		}
		if ro, _ := tl.Annotations["readOnlyHint"].(bool); ro != readOnly[tl.Name] {
			t.Errorf("%s: readOnlyHint=%v", tl.Name, ro)
		}
		if !readOnly[tl.Name] && tl.Name != "accord_ack" {
			if _, ok := p["request_id"]; !ok {
				t.Errorf("%s: mutating tool lacks request_id", tl.Name)
			}
		}
	}
	for _, n := range want {
		if !seen[n] {
			t.Errorf("missing tool %s", n)
		}
	}
	if len(res.Tools) != len(want) {
		t.Errorf("got %d tools, want %d", len(res.Tools), len(want))
	}
	// Older protocol: no annotations/title fields.
	h2 := newHarness(t, Version20241105)
	m2 := h2.rpc("tools/list", nil)
	if strings.Contains(string(m2.Result), "readOnlyHint") {
		t.Error("annotations sent to 2024-11-05 client")
	}
}

func TestReadTools(t *testing.T) {
	h := newHarness(t, Version20250618)
	if b := h.ok("accord_status", nil); b["instance"] != "inst_1" {
		t.Errorf("status %v", b)
	}
	b := h.ok("accord_list_objectives", map[string]any{})
	objs := b["objectives"].([]any)
	if len(objs) != 2 || objs[0].(map[string]any)["title"] != "Add login" {
		t.Errorf("objectives %v", b)
	}
	h.ok("accord_board", map[string]any{"objective_id": "obj_1", "view": "work"})
	if c, _ := h.f.Last("view"); c.Params.(api.ViewRequest) != (api.ViewRequest{ObjectiveID: "obj_1", View: "work"}) {
		t.Errorf("view call %+v", c.Params)
	}
	h.ok("accord_board", map[string]any{"objective_id": "obj_1"})
	if c, _ := h.f.Last("view"); c.Params.(api.ViewRequest).View != "overview" {
		t.Error("default view")
	}
	if out, _ := h.tool("accord_board", map[string]any{"objective_id": "obj_1", "view": "bogus"}); !out.IsError {
		t.Error("bad view accepted")
	}

	b = h.ok("accord_questions", nil)
	qs := b["questions"].([]any)
	if len(qs) != 1 || qs[0].(map[string]any)["id"] != "q_1" || qs[0].(map[string]any)["objective_title"] != "Add login" {
		t.Errorf("questions %v", b)
	}
	b = h.ok("accord_questions", map[string]any{"objective_id": "obj_1", "include_closed": true})
	if len(b["questions"].([]any)) != 2 {
		t.Errorf("closed questions %v", b)
	}

	b = h.ok("accord_snapshot", map[string]any{"objective_id": "obj_1", "kinds": []string{"task"}})
	if len(b["records"].([]any)) != 1 {
		t.Errorf("snapshot %v", b)
	}
	b = h.ok("accord_events", map[string]any{"consumer": "app", "limit": 1})
	if b["next_seq"].(float64) != 1 || b["more"] != true {
		t.Errorf("events %v", b)
	}
	if c, _ := h.f.Last("ack"); c.Method != "" {
		t.Error("events must not ack")
	}
	b = h.ok("accord_ack", map[string]any{"consumer": "app", "seq": 1})
	if b["cursor"].(float64) != 1 {
		t.Errorf("ack %v", b)
	}
	b = h.ok("accord_record", map[string]any{"id": "crit_1", "history": true})
	if c, _ := h.f.Last("get_record"); !c.Params.(api.GetRecordRequest).History {
		t.Error("history flag")
	}
	h.ok("accord_activity", map[string]any{"objective_id": "obj_1"})

	b = h.ok("accord_evidence", map[string]any{"sha256": "aaa"})
	if b["text"] != "PASS: all good\n" {
		t.Errorf("evidence text %v", b)
	}
	b = h.ok("accord_evidence", map[string]any{"sha256": "bbb"})
	if b["binary"] != true || b["text"] != nil {
		t.Errorf("binary %v", b)
	}
	b = h.ok("accord_evidence", map[string]any{"sha256": "ccc"})
	if b["truncated"] != true || len(b["preview"].(string)) != 2048 || b["size"].(float64) != 100<<10 {
		t.Errorf("large %v", b["note"])
	}
}

func TestMutationTools(t *testing.T) {
	h := newHarness(t, Version20250618)

	b := h.ok("accord_start_objective", map[string]any{"title": "New", "description": "d", "repo_path": "/repo",
		"criteria": []any{map[string]any{"text": "it builds"}, map[string]any{"text": "docs", "required": false, "check": "manual"}}})
	r := h.lastReport()
	if b["objective_id"] != "obj_new" || !strings.HasPrefix(b["request_id"].(string), "req_") || r.RequestID != b["request_id"] {
		t.Errorf("start %v", b)
	}
	var oc api.ObjectiveCreate
	json.Unmarshal(r.Changes[0].Data, &oc)
	if r.Changes[0].Op != api.OpObjectiveCreate || len(oc.Criteria) != 2 || !oc.Criteria[0].Required || oc.Criteria[0].Check != "system" || oc.Criteria[1].Required || oc.Criteria[1].Check != "manual" {
		t.Errorf("create payload %+v", oc)
	}

	b = h.ok("accord_answer_question", map[string]any{"question_id": "q_1", "option_key": "pg", "request_id": "my-rid"})
	r = h.lastReport()
	if b["request_id"] != "my-rid" || r.RequestID != "my-rid" || r.ObjectiveID != "obj_1" || r.Changes[0].Op != api.OpQuestionAnswer ||
		r.Changes[0].ID != "q_1" || *r.Changes[0].ExpectedRev != 1 || string(r.Changes[0].Data) != `{"option_key":"pg"}` {
		t.Errorf("answer %+v", r)
	}
	if out, body := h.tool("accord_answer_question", map[string]any{"question_id": "q_1", "option_key": "mongo"}); !out.IsError || !strings.Contains(body["error"].(map[string]any)["message"].(string), "pg, sqlite") {
		t.Errorf("bad option accepted: %v", body)
	}

	h.ok("accord_add_criterion", map[string]any{"objective_id": "obj_1", "text": "fast"})
	r = h.lastReport()
	if r.Changes[0].Op != api.OpCriterionAdd || string(r.Changes[0].Data) != `{"text":"fast","required":true,"check":"system"}` {
		t.Errorf("add %s", r.Changes[0].Data)
	}

	h.ok("accord_update_criterion", map[string]any{"criterion_id": "crit_1", "required": false})
	r = h.lastReport()
	if r.Changes[0].Op != api.OpCriterionUpdate || *r.Changes[0].ExpectedRev != 2 || string(r.Changes[0].Data) != `{"text":"login works","required":false,"check":"system"}` {
		t.Errorf("update %s", r.Changes[0].Data)
	}

	h.ok("accord_remove_criterion", map[string]any{"criterion_id": "crit_1", "reason": "dup"})
	if r = h.lastReport(); r.Changes[0].Op != api.OpCriterionRemove || string(r.Changes[0].Data) != `{"reason":"dup"}` {
		t.Errorf("remove %+v", r)
	}

	h.ok("accord_decide", map[string]any{"target_id": "task_1", "target_rev": 4, "verdict": "approve", "rationale": "lgtm"})
	r = h.lastReport()
	var as api.ApprovalSubmit
	json.Unmarshal(r.Changes[0].Data, &as)
	if r.Changes[0].Op != api.OpApprovalSubmit || as.Target != (model.Ref{ID: "task_1", Rev: 4}) || as.CandidateCommit != "abc123" || r.Expected["task_1"] != 4 {
		t.Errorf("decide %+v %+v", r, as)
	}
	n := len(h.f.Reports())
	out, body := h.tool("accord_decide", map[string]any{"target_id": "base_1", "target_rev": 2, "verdict": "challenge", "rationale": "no"})
	if !out.IsError || body["error"].(map[string]any)["code"] != api.CodeConflict || len(h.f.Reports()) != n {
		t.Errorf("stale decide: %v", body)
	}

	h.ok("accord_accept_exception", map[string]any{"objective_id": "obj_1", "criteria": []string{"crit_1"}, "rationale": "later"})
	if r = h.lastReport(); r.Changes[0].Op != api.OpExceptionAccept || string(r.Changes[0].Data) != `{"criteria":["crit_1"],"rationale":"later"}` {
		t.Errorf("exception %s", r.Changes[0].Data)
	}

	h.ok("accord_report_finding", map[string]any{"objective_id": "obj_1", "title": "crash", "detail": "on save", "route": "code"})
	r = h.lastReport()
	var fo api.FindingOpen
	json.Unmarshal(r.Changes[0].Data, &fo)
	if r.Changes[0].Op != api.OpFindingOpen || fo.Severity != model.SeverityBlocking || fo.Route != "code" {
		t.Errorf("finding %+v", fo)
	}
	h.ok("accord_dismiss_finding", map[string]any{"finding_id": "find_1", "reason": "not a bug"})
	if r = h.lastReport(); r.Changes[0].Op != api.OpFindingDismiss || *r.Changes[0].ExpectedRev != 1 {
		t.Errorf("dismiss %+v", r)
	}
	h.ok("accord_resolve_finding", map[string]any{"finding_id": "find_1", "expected_rev": 1})
	if r = h.lastReport(); r.Changes[0].Op != api.OpFindingResolve {
		t.Errorf("resolve %+v", r)
	}

	for action, op := range map[string]string{"pause": api.OpObjectivePause, "resume": api.OpObjectiveResume, "cancel": api.OpObjectiveCancel} {
		h.ok("accord_control", map[string]any{"objective_id": "obj_1", "action": action})
		if r = h.lastReport(); r.Changes[0].Op != op || r.Changes[0].ID != "obj_1" || *r.Changes[0].ExpectedRev != 5 {
			t.Errorf("%s: %+v", action, r)
		}
	}
	h.ok("accord_control", map[string]any{"objective_id": "obj_1", "action": "retry_job", "job_id": "job_9"})
	if r = h.lastReport(); r.Changes[0].Op != api.OpJobRetry || string(r.Changes[0].Data) != `{"job_id":"job_9"}` || r.ObjectiveID != "obj_1" {
		t.Errorf("retry %+v", r)
	}

	b = h.ok("accord_report", map[string]any{"objective_id": "obj_1", "changes": []any{map[string]any{"op": "objective.update", "id": "obj_1", "data": map[string]any{"title": "X"}}}})
	if r = h.lastReport(); r.Changes[0].Op != "objective.update" || r.RequestID == "" || b["request_id"] != r.RequestID {
		t.Errorf("raw report %+v", r)
	}
}

func TestErrorMapping(t *testing.T) {
	h := newHarness(t, Version20250618)
	// Conflict from an explicit stale expected_rev.
	out, body := h.tool("accord_update_criterion", map[string]any{"criterion_id": "crit_1", "text": "x", "expected_rev": 1, "request_id": "r-1"})
	if !out.IsError || out.StructuredContent != nil {
		t.Fatalf("want isError: %v", body)
	}
	e := body["error"].(map[string]any)
	if e["code"] != api.CodeConflict || !strings.Contains(body["hint"].(string), "NEW request_id") || body["request_id"] != "r-1" || e["details"] == nil {
		t.Errorf("conflict body %v", body)
	}
	// Missing args.
	out, body = h.tool("accord_add_criterion", map[string]any{"objective_id": "obj_1"})
	if !out.IsError || body["error"].(map[string]any)["code"] != "invalid_arguments" {
		t.Errorf("args %v", body)
	}
	out, body = h.tool("accord_decide", map[string]any{"target_id": "task_1", "target_rev": "four", "verdict": "approve", "rationale": "x"})
	if !out.IsError || !strings.Contains(body["error"].(map[string]any)["message"].(string), "target_rev") {
		t.Errorf("type error %v", body)
	}
	// Not found and transport errors.
	out, body = h.tool("accord_record", map[string]any{"id": "zzz"})
	if !out.IsError || body["error"].(map[string]any)["code"] != api.CodeNotFound {
		t.Errorf("not found %v", body)
	}
	h.f.Errors = map[string]error{"status": errors.New("dial unix: connection refused")}
	out, body = h.tool("accord_status", nil)
	if !out.IsError || body["error"].(map[string]any)["code"] != "unavailable" {
		t.Errorf("transport %v", body)
	}
	h.f.Errors = map[string]error{"report": api.Errorf(api.CodeGate, "design is not open")}
	out, body = h.tool("accord_add_criterion", map[string]any{"objective_id": "obj_1", "text": "t"})
	if !out.IsError || body["error"].(map[string]any)["code"] != api.CodeGate || body["request_id"] == nil {
		t.Errorf("gate %v", body)
	}
}

func TestStructuredContentByVersion(t *testing.T) {
	h := newHarness(t, Version20250618)
	out, _ := h.tool("accord_status", nil)
	if out.StructuredContent == nil {
		t.Error("2025-06-18 should get structuredContent")
	}
	h2 := newHarness(t, Version20250326)
	out, _ = h2.tool("accord_status", nil)
	if out.StructuredContent != nil {
		t.Error("2025-03-26 must not get structuredContent")
	}
	// Non-object results are wrapped.
	h.f.ViewJSON = json.RawMessage(`[1,2]`)
	out, body := h.tool("accord_board", map[string]any{"objective_id": "obj_1"})
	if body["result"] == nil || !bytes.HasPrefix(out.StructuredContent, []byte("{")) {
		t.Errorf("wrap %v", body)
	}
}

// ---------------------------------------------------------------- stdio

func TestStdioTransport(t *testing.T) {
	f := fixture()
	s := NewServer(f, "t")
	inR, inW := io.Pipe()
	outR, outW := io.Pipe()
	done := make(chan error, 1)
	go func() { done <- s.ServeStdio(context.Background(), inR, outW); outW.Close() }()
	dec := bufio.NewScanner(outR)
	dec.Buffer(nil, 1<<20)
	send := func(s string) { inW.Write([]byte(s + "\n")) }
	recv := func() map[string]any {
		t.Helper()
		if !dec.Scan() {
			t.Fatal("no response", dec.Err())
		}
		var m map[string]any
		if err := json.Unmarshal(dec.Bytes(), &m); err != nil {
			t.Fatal(err)
		}
		return m
	}
	send(`{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"claude","version":"1"}}}`)
	m := recv()
	if m["result"].(map[string]any)["protocolVersion"] != "2025-03-26" {
		t.Fatalf("init %v", m)
	}
	send(`{"jsonrpc":"2.0","method":"notifications/initialized"}`)
	send(`{"jsonrpc":"2.0","id":2,"method":"tools/list"}`)
	m = recv()
	if m["id"].(float64) != 2 || len(m["result"].(map[string]any)["tools"].([]any)) < 20 {
		t.Fatalf("list %v", m)
	}
	send(`{"jsonrpc":"2.0","id":"c3","method":"tools/call","params":{"name":"accord_answer_question","arguments":{"question_id":"q_1","text":"use postgres"}}}`)
	m = recv()
	if m["id"] != "c3" || m["result"].(map[string]any)["isError"] == true {
		t.Fatalf("call %v", m)
	}
	if _, ok := f.Last("report"); !ok {
		t.Fatal("no report made")
	}

	// Cancellation: a slow call is cancelled and gets no response; ping still answers.
	f.Delay = 5 * time.Second
	send(`{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"accord_status"}}`)
	time.Sleep(50 * time.Millisecond)
	send(`{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":4}}`)
	send(`{"jsonrpc":"2.0","id":5,"method":"ping"}`)
	m = recv()
	if m["id"].(float64) != 5 {
		t.Fatalf("expected ping response, got %v", m)
	}
	inW.Close()
	select {
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("ServeStdio did not return after cancel+EOF")
	}
}

// ---------------------------------------------------------------- HTTP

func httpPost(t *testing.T, url string, hdr map[string]string, body string) *http.Response {
	t.Helper()
	req, _ := http.NewRequest("POST", url, strings.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json, text/event-stream")
	for k, v := range hdr {
		if k == "Host" {
			req.Host = v
			continue
		}
		req.Header.Set(k, v)
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { resp.Body.Close() })
	return resp
}

const initBody = `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"x","version":"1"}}}`

func TestHTTPTransport(t *testing.T) {
	f := fixture()
	s := NewServer(f, "t")
	ts := httptest.NewServer(s.HTTPHandler(HTTPOptions{Token: "sekrit", AllowedOrigins: []string{"https://claude.ai"}, AllowedHosts: []string{"accord.example.net"}}))
	defer ts.Close()
	u := ts.URL + "/mcp"
	auth := map[string]string{"Authorization": "Bearer sekrit"}

	if r := httpPost(t, u, nil, initBody); r.StatusCode != 401 || r.Header.Get("WWW-Authenticate") == "" {
		t.Fatalf("no token: %d", r.StatusCode)
	}
	if r := httpPost(t, u, map[string]string{"Authorization": "Bearer wrong"}, initBody); r.StatusCode != 401 {
		t.Fatalf("bad token: %d", r.StatusCode)
	}
	r := httpPost(t, u, auth, initBody)
	sid := r.Header.Get("Mcp-Session-Id")
	var init map[string]any
	json.NewDecoder(r.Body).Decode(&init)
	if r.StatusCode != 200 || sid == "" || r.Header.Get("Content-Type") != "application/json" || init["result"].(map[string]any)["protocolVersion"] != "2025-06-18" {
		t.Fatalf("init: %d %q %v", r.StatusCode, sid, init)
	}
	sess := map[string]string{"Authorization": "Bearer sekrit", "Mcp-Session-Id": sid, "MCP-Protocol-Version": "2025-06-18"}
	if r := httpPost(t, u, sess, `{"jsonrpc":"2.0","method":"notifications/initialized"}`); r.StatusCode != 202 {
		t.Fatalf("notification: %d", r.StatusCode)
	}
	r = httpPost(t, u, sess, `{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"accord_status","arguments":{}}}`)
	var call map[string]any
	json.NewDecoder(r.Body).Decode(&call)
	res := call["result"].(map[string]any)
	if r.StatusCode != 200 || res["structuredContent"] == nil || res["isError"] == true {
		t.Fatalf("call: %d %v", r.StatusCode, call)
	}
	// Stateless request (no session) with an explicit older protocol header.
	r = httpPost(t, u, map[string]string{"Authorization": "Bearer sekrit", "MCP-Protocol-Version": "2025-03-26"}, `{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"accord_status"}}`)
	json.NewDecoder(r.Body).Decode(&call)
	if r.StatusCode != 200 || call["result"].(map[string]any)["structuredContent"] != nil {
		t.Fatalf("stateless: %d %v", r.StatusCode, call)
	}
	if r := httpPost(t, u, map[string]string{"Authorization": "Bearer sekrit", "MCP-Protocol-Version": "1990-01-01"}, `{"jsonrpc":"2.0","id":3,"method":"ping"}`); r.StatusCode != 400 {
		t.Fatalf("bad version: %d", r.StatusCode)
	}
	if r := httpPost(t, u, map[string]string{"Authorization": "Bearer sekrit", "Mcp-Session-Id": "nope"}, `{"jsonrpc":"2.0","id":3,"method":"ping"}`); r.StatusCode != 404 {
		t.Fatalf("unknown session: %d", r.StatusCode)
	}

	// Origin and Host validation.
	if r := httpPost(t, u, map[string]string{"Authorization": "Bearer sekrit", "Origin": "https://evil.example"}, initBody); r.StatusCode != 403 {
		t.Fatalf("evil origin: %d", r.StatusCode)
	}
	if r := httpPost(t, u, map[string]string{"Authorization": "Bearer sekrit", "Origin": "null"}, initBody); r.StatusCode != 403 {
		t.Fatalf("null origin: %d", r.StatusCode)
	}
	if r := httpPost(t, u, map[string]string{"Authorization": "Bearer sekrit", "Origin": "https://claude.ai"}, initBody); r.StatusCode != 200 || r.Header.Get("Access-Control-Allow-Origin") != "https://claude.ai" {
		t.Fatalf("allowed origin: %d", r.StatusCode)
	}
	if r := httpPost(t, u, map[string]string{"Authorization": "Bearer sekrit", "Origin": "http://localhost:6274"}, initBody); r.StatusCode != 200 {
		t.Fatalf("loopback origin: %d", r.StatusCode)
	}
	if r := httpPost(t, u, map[string]string{"Authorization": "Bearer sekrit", "Host": "rebind.attacker.com"}, initBody); r.StatusCode != 403 {
		t.Fatalf("rebinding host: %d", r.StatusCode)
	}
	if r := httpPost(t, u, map[string]string{"Authorization": "Bearer sekrit", "Host": "accord.example.net"}, initBody); r.StatusCode != 200 {
		t.Fatalf("tunnel host: %d", r.StatusCode)
	}

	// GET -> 405, wrong path -> 404, DELETE ends the session.
	req, _ := http.NewRequest("GET", u, nil)
	req.Header.Set("Authorization", "Bearer sekrit")
	if r, _ := http.DefaultClient.Do(req); r.StatusCode != 405 || !strings.Contains(r.Header.Get("Allow"), "POST") {
		t.Fatalf("GET: %d", r.StatusCode)
	}
	if r := httpPost(t, ts.URL+"/other", auth, initBody); r.StatusCode != 404 {
		t.Fatalf("path: %d", r.StatusCode)
	}
	req, _ = http.NewRequest("DELETE", u, nil)
	req.Header.Set("Authorization", "Bearer sekrit")
	req.Header.Set("Mcp-Session-Id", sid)
	if r, _ := http.DefaultClient.Do(req); r.StatusCode != 204 {
		t.Fatalf("DELETE: %d", r.StatusCode)
	}
	if r := httpPost(t, u, sess, `{"jsonrpc":"2.0","id":9,"method":"ping"}`); r.StatusCode != 404 {
		t.Fatalf("deleted session: %d", r.StatusCode)
	}
}

func TestHTTPNoTokenAndLoopbackOnly(t *testing.T) {
	s := NewServer(fixture(), "t")
	ts := httptest.NewServer(s.HTTPHandler(HTTPOptions{}))
	defer ts.Close()
	if r := httpPost(t, ts.URL+"/mcp", nil, `{"jsonrpc":"2.0","id":1,"method":"ping"}`); r.StatusCode != 200 {
		t.Fatalf("no-token ping: %d", r.StatusCode)
	}
	if _, err := ListenLoopback("0.0.0.0:0"); err == nil {
		t.Fatal("non-loopback listen allowed")
	}
	ln, err := ListenLoopback("127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() { done <- s.ServeHTTP(ctx, ln, HTTPOptions{}) }()
	r := httpPost(t, "http://"+ln.Addr().String()+"/mcp", nil, `{"jsonrpc":"2.0","id":1,"method":"ping"}`)
	if r.StatusCode != 200 {
		t.Fatalf("served ping: %d", r.StatusCode)
	}
	cancel()
	if err := <-done; err != nil {
		t.Fatal(err)
	}
}

func TestSnake(t *testing.T) {
	for in, want := range map[string]string{"TargetRev": "target_rev", "TargetID": "target_id", "Criteria.Text": "criteria.text", "SHA256": "sha256"} {
		if got := snake(in); got != want {
			t.Errorf("snake(%s)=%s want %s", in, got, want)
		}
	}
}
