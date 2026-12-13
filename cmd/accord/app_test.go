package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/rpc"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/rpc/rpctest"
)

func fixture() *rpctest.Fake {
	f := rpctest.New()
	f.Put("obj_1", model.KindObjective, "obj_1", 5, model.ObjActive, model.Objective{Title: "Login", Phase: model.PhaseDesign})
	f.Put("crit_1", model.KindCriterion, "obj_1", 2, model.CritActive, model.Criterion{Text: "works", Required: true, Check: "system"})
	f.Put("q_1", model.KindQuestion, "obj_1", 1, model.QuestionOpen, model.Question{Title: "Which DB?", Options: []model.Option{{Key: "pg", Label: "Postgres"}}})
	f.Put("plan_1", model.KindPlan, "obj_1", 3, model.PlanProposed, model.Plan{Round: 1})
	f.Put("find_1", model.KindFinding, "obj_1", 1, model.FindingOpen, model.Finding{Title: "bug"})
	f.Put("exc_1", model.KindException, "obj_1", 1, model.ExceptionAccepted, model.Exception{Rationale: "x"})
	f.EventLog = []model.Event{{Seq: 1, ObjectiveID: "obj_1", Type: "record.created"}, {Seq: 2, ObjectiveID: "obj_1", Type: "job.queued"}}
	return f
}

type result struct {
	code           int
	stdout, stderr string
}

func run(t *testing.T, f *rpctest.Fake, stdin string, args ...string) result {
	t.Helper()
	var out, errb bytes.Buffer
	a := NewApp(strings.NewReader(stdin), &out, &errb)
	a.Connect = func(string) (api.Service, error) {
		if f == nil {
			return nil, &rpc.NotRunningError{Path: "/x.sock", Err: syscall.ECONNREFUSED}
		}
		return f, nil
	}
	code := a.Run(context.Background(), args)
	return result{code, out.String(), errb.String()}
}

func lastReport(t *testing.T, f *rpctest.Fake) api.ReportRequest {
	t.Helper()
	c, ok := f.Last("report")
	if !ok {
		t.Fatal("no report")
	}
	return c.Params.(api.ReportRequest)
}

func TestStatusAndNotRunning(t *testing.T) {
	f := fixture()
	r := run(t, f, "", "status")
	if r.code != 0 || !strings.Contains(r.stdout, `"instance":"inst_1"`) {
		t.Fatalf("%+v", r)
	}
	r = run(t, f, "", "--pretty", "status")
	if !strings.Contains(r.stdout, "scheduler") {
		t.Fatalf("pretty %q", r.stdout)
	}
	r = run(t, nil, "", "status")
	if r.code != exitNotRunning || !strings.Contains(r.stderr, "accordd is not running") || !strings.Contains(r.stderr, "accord service install") {
		t.Fatalf("not running: %+v", r)
	}
}

func TestObjectiveCommands(t *testing.T) {
	f := fixture()
	repo := t.TempDir()
	r := run(t, f, "", "objective", "create", "--title", "T", "--description", "D", "--repo", repo,
		"--criterion", "it works", "--criterion", "optional:manual:docs updated", "--base-branch", "main", "--request-id", "rid-1")
	if r.code != 0 {
		t.Fatalf("%+v", r)
	}
	rep := lastReport(t, f)
	var oc api.ObjectiveCreate
	json.Unmarshal(rep.Changes[0].Data, &oc)
	if rep.RequestID != "rid-1" || oc.RepoPath != repo || oc.BaseBranch != "main" || len(oc.Criteria) != 2 ||
		!oc.Criteria[0].Required || oc.Criteria[1].Required || oc.Criteria[1].Check != model.CheckManual || oc.Criteria[1].Text != "docs updated" {
		t.Fatalf("create: %+v", oc)
	}
	var res struct {
		RequestID string       `json:"request_id"`
		Receipt   *api.Receipt `json:"receipt"`
	}
	json.Unmarshal([]byte(r.stdout), &res)
	if res.RequestID != "rid-1" || res.Receipt == nil {
		t.Fatalf("output %s", r.stdout)
	}

	// Generated request ID is printed.
	r = run(t, f, "", "objective", "pause", "obj_1", "--reason", "lunch")
	json.Unmarshal([]byte(r.stdout), &res)
	rep = lastReport(t, f)
	if r.code != 0 || !strings.HasPrefix(res.RequestID, "req_") || rep.RequestID != res.RequestID || rep.Changes[0].Op != api.OpObjectivePause || *rep.Changes[0].ExpectedRev != 5 {
		t.Fatalf("pause: %+v %+v", r, rep)
	}
	run(t, f, "", "objective", "resume", "obj_1")
	if lastReport(t, f).Changes[0].Op != api.OpObjectiveResume {
		t.Fatal("resume")
	}
	run(t, f, "", "objective", "cancel", "obj_1", "--expected-rev", "5")
	if lastReport(t, f).Changes[0].Op != api.OpObjectiveCancel {
		t.Fatal("cancel")
	}

	r = run(t, f, "", "objective", "list")
	if r.code != 0 || !strings.Contains(r.stdout, `"title":"Login"`) {
		t.Fatalf("list %+v", r)
	}
	r = run(t, f, "", "objective", "list", "--pretty")
	if !strings.Contains(r.stdout, "TITLE") || !strings.Contains(r.stdout, "Login") {
		t.Fatalf("table %q", r.stdout)
	}

	r = run(t, f, "", "objective", "create", "--title", "T")
	if r.code != exitUsage {
		t.Fatalf("usage: %+v", r)
	}
}

func TestReadCommands(t *testing.T) {
	f := fixture()
	f.ViewJSON = json.RawMessage(`{"view":"work","tasks":[]}`)
	r := run(t, f, "", "board", "obj_1", "work")
	if r.code != 0 || strings.TrimSpace(r.stdout) != `{"view":"work","tasks":[]}` {
		t.Fatalf("board %+v", r)
	}
	if c, _ := f.Last("view"); c.Params.(api.ViewRequest).View != "work" {
		t.Fatal("view name")
	}
	r = run(t, f, "", "board", "obj_1", "--pretty")
	if !strings.Contains(r.stdout, "\n  \"view\"") {
		t.Fatalf("pretty board %q", r.stdout)
	}
	r = run(t, f, "", "questions")
	if r.code != 0 || !strings.Contains(r.stdout, `"id":"q_1"`) {
		t.Fatalf("questions %+v", r)
	}
	r = run(t, f, "", "questions", "obj_1", "--pretty")
	if !strings.Contains(r.stdout, "pg: Postgres") {
		t.Fatalf("pretty questions %q", r.stdout)
	}
	r = run(t, f, "", "record", "crit_1", "--history")
	if r.code != 0 || !strings.Contains(r.stdout, `"id":"crit_1"`) {
		t.Fatalf("record %+v", r)
	}
	if c, _ := f.Last("get_record"); !c.Params.(api.GetRecordRequest).History {
		t.Fatal("history")
	}
	if r = run(t, f, "", "activity", "obj_1"); r.code != 0 {
		t.Fatalf("activity %+v", r)
	}
	if r = run(t, f, "", "snapshot", "obj_1", "--kind", "question"); r.code != 0 || !strings.Contains(r.stdout, "q_1") || strings.Contains(r.stdout, "crit_1") {
		t.Fatalf("snapshot %+v", r)
	}

	r = run(t, f, "", "events", "--consumer", "cli", "--limit", "1")
	if r.code != 0 || !strings.Contains(r.stdout, `"next_seq":1`) {
		t.Fatalf("events %+v", r)
	}
	if _, ok := f.Last("ack"); ok {
		t.Fatal("events acked without --ack")
	}
	r = run(t, f, "", "events", "--consumer", "cli", "--ack")
	if c, ok := f.Last("ack"); !ok || c.Params.(api.AckRequest).Seq != 2 {
		t.Fatalf("--ack: %+v", r)
	}
	r = run(t, f, "", "ack", "--consumer", "cli", "--seq", "2")
	if r.code != 0 || !strings.Contains(r.stdout, `"cursor":2`) {
		t.Fatalf("ack %+v", r)
	}
}

func TestDecisionCommands(t *testing.T) {
	f := fixture()
	if r := run(t, f, "", "answer", "q_1", "--option", "pg"); r.code != 0 {
		t.Fatalf("answer %+v", r)
	}
	rep := lastReport(t, f)
	if rep.Changes[0].Op != api.OpQuestionAnswer || rep.Changes[0].ID != "q_1" || string(rep.Changes[0].Data) != `{"option_key":"pg"}` {
		t.Fatalf("answer %+v", rep)
	}

	run(t, f, "", "criterion", "add", "--objective", "obj_1", "--text", "fast", "--optional", "--check", "unit")
	if rep = lastReport(t, f); string(rep.Changes[0].Data) != `{"text":"fast","required":false,"check":"unit"}` {
		t.Fatalf("criterion add %s", rep.Changes[0].Data)
	}
	run(t, f, "", "criterion", "update", "crit_1", "--required=false")
	if rep = lastReport(t, f); rep.Changes[0].Op != api.OpCriterionUpdate || string(rep.Changes[0].Data) != `{"text":"works","required":false,"check":"system"}` {
		t.Fatalf("criterion update %s", rep.Changes[0].Data)
	}
	run(t, f, "", "criterion", "remove", "crit_1", "--reason", "dup")
	if rep = lastReport(t, f); rep.Changes[0].Op != api.OpCriterionRemove {
		t.Fatal("remove")
	}

	r := run(t, f, "", "decide", "plan_1", "--rev", "3", "--verdict", "challenge", "--rationale", "split task 2", "--condition", "c1")
	rep = lastReport(t, f)
	var as api.ApprovalSubmit
	json.Unmarshal(rep.Changes[0].Data, &as)
	if r.code != 0 || as.Target != (model.Ref{ID: "plan_1", Rev: 3}) || as.Verdict != "challenge" || len(as.Conditions) != 1 {
		t.Fatalf("decide %+v %+v", r, as)
	}

	run(t, f, "", "exception", "accept", "--objective", "obj_1", "--criterion", "crit_1", "--finding", "find_1", "--rationale", "ok")
	if rep = lastReport(t, f); string(rep.Changes[0].Data) != `{"criteria":["crit_1"],"findings":["find_1"],"rationale":"ok"}` {
		t.Fatalf("exception %s", rep.Changes[0].Data)
	}
	run(t, f, "", "exception", "revoke", "exc_1", "--reason", "no")
	if rep = lastReport(t, f); rep.Changes[0].Op != api.OpExceptionRevoke {
		t.Fatal("revoke")
	}

	run(t, f, "", "finding", "open", "--objective", "obj_1", "--title", "crash", "--route", "code", "--criterion", "crit_1")
	if rep = lastReport(t, f); rep.Changes[0].Op != api.OpFindingOpen {
		t.Fatal("finding open")
	}
	if r := run(t, f, "", "finding", "dismiss", "find_1"); r.code != exitUsage {
		t.Fatal("dismiss without reason accepted")
	}
	run(t, f, "", "finding", "dismiss", "find_1", "--reason", "nah")
	if rep = lastReport(t, f); rep.Changes[0].Op != api.OpFindingDismiss {
		t.Fatal("dismiss")
	}
	run(t, f, "", "finding", "resolve", "find_1")
	if rep = lastReport(t, f); rep.Changes[0].Op != api.OpFindingResolve {
		t.Fatal("resolve")
	}
	run(t, f, "", "retry", "job_7", "--objective", "obj_1")
	if rep = lastReport(t, f); rep.Changes[0].Op != api.OpJobRetry || string(rep.Changes[0].Data) != `{"job_id":"job_7"}` {
		t.Fatal("retry")
	}

	raw := `{"request_id":"raw-1","objective_id":"obj_1","changes":[{"op":"objective.update","id":"obj_1","data":{"title":"New"}}]}`
	if r := run(t, f, raw, "report", "--file", "-"); r.code != 0 || lastReport(t, f).RequestID != "raw-1" {
		t.Fatalf("report %+v", r)
	}
}

func TestAPIErrorExit(t *testing.T) {
	f := fixture()
	r := run(t, f, "", "criterion", "update", "crit_1", "--text", "x", "--expected-rev", "1", "--request-id", "r9")
	if r.code != exitError || !strings.Contains(r.stderr, "conflict:") || !strings.Contains(r.stderr, "request_id: r9") || !strings.Contains(r.stderr, "new --request-id") {
		t.Fatalf("%+v", r)
	}
	f.Errors = map[string]error{"view": api.Errorf(api.CodeNotFound, "no objective obj_x")}
	r = run(t, f, "", "board", "obj_x")
	if r.code != exitError || !strings.Contains(r.stderr, "not_found: no objective obj_x") {
		t.Fatalf("%+v", r)
	}
	f.Errors = map[string]error{"status": errors.New("boom")}
	if r = run(t, f, "", "status"); r.code != exitError || !strings.Contains(r.stderr, "boom") {
		t.Fatalf("%+v", r)
	}
	if r = run(t, f, "", "frobnicate"); r.code != exitUsage {
		t.Fatalf("%+v", r)
	}
}

func TestArtifactAndBackup(t *testing.T) {
	f := fixture()
	dir := t.TempDir()
	in := filepath.Join(dir, "log.txt")
	os.WriteFile(in, []byte("hello log"), 0o600)
	r := run(t, f, "", "artifact", "put", in)
	var ref model.ArtifactRef
	if json.Unmarshal([]byte(r.stdout), &ref); r.code != 0 || ref.Size != 9 || ref.Name != "log.txt" || !strings.HasPrefix(ref.MediaType, "text/plain") {
		t.Fatalf("put %+v", r)
	}
	r = run(t, f, "", "artifact", "get", ref.SHA256)
	if r.stdout != "hello log" {
		t.Fatalf("get %q", r.stdout)
	}
	out := filepath.Join(dir, "out.txt")
	if r = run(t, f, "", "artifact", "get", ref.SHA256, "-o", out); r.code != 0 {
		t.Fatal(r)
	}
	if b, _ := os.ReadFile(out); string(b) != "hello log" {
		t.Fatal("file")
	}
	r = run(t, f, "", "backup", filepath.Join(dir, "bk"))
	if c, _ := f.Last("backup"); r.code != 0 || c.Params.(string) != filepath.Join(dir, "bk") {
		t.Fatalf("backup %+v", r)
	}
}

func TestConfigCommands(t *testing.T) {
	home := t.TempDir()
	r := run(t, nil, "", "--home", home, "config", "path")
	if r.code != 0 || !strings.Contains(r.stdout, filepath.Join(home, "config.json")) || !strings.Contains(r.stdout, "accord.sock") {
		t.Fatalf("path %+v", r)
	}
	if r = run(t, nil, "", "config", "validate", "--home", home); r.code != 0 {
		t.Fatalf("validate defaults %+v", r)
	}
	if r = run(t, nil, "", "config", "show", "--home", home); r.code != 0 || !strings.Contains(r.stdout, `"max_design_rounds": 4`) {
		t.Fatalf("show %+v", r)
	}
	os.WriteFile(filepath.Join(home, "config.json"), []byte(`{"limits":{"max_concurrent_jobs":0}}`), 0o600)
	if r = run(t, nil, "", "--home", home, "config", "validate"); r.code != exitError || !strings.Contains(r.stderr, "max_concurrent_jobs") {
		t.Fatalf("invalid %+v", r)
	}
}

func TestServicePlist(t *testing.T) {
	home := t.TempDir()
	bin := filepath.Join(home, "accordd")
	os.WriteFile(bin, []byte("#!/bin/sh\n"), 0o755)
	r := run(t, nil, "", "--home", home, "service", "plist", "--accordd", bin)
	if r.code != 0 || !strings.Contains(r.stdout, "<key>KeepAlive</key>") || !strings.Contains(r.stdout, bin) {
		t.Fatalf("%+v", r)
	}
}

func TestMCPStdio(t *testing.T) {
	f := fixture()
	in := `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"accord_list_objectives","arguments":{}}}
`
	r := run(t, f, in, "mcp")
	lines := strings.Split(strings.TrimSpace(r.stdout), "\n")
	if r.code != 0 || len(lines) != 2 || !strings.Contains(lines[0], `"protocolVersion":"2025-06-18"`) || !strings.Contains(lines[1], "Login") {
		t.Fatalf("%+v", r)
	}
	// Not running: the server still starts and tools report unavailable.
	r = run(t, nil, in, "mcp")
	lines = strings.Split(strings.TrimSpace(r.stdout), "\n")
	if r.code != 0 || len(lines) != 2 || !strings.Contains(lines[1], `"isError":true`) || !strings.Contains(lines[1], "unavailable") {
		t.Fatalf("lazy %+v", r)
	}
}

func TestParseCriterion(t *testing.T) {
	c := parseCriterion("optional:unit: fast enough")
	if c.Required || c.Check != model.CheckUnit || c.Text != "fast enough" {
		t.Fatalf("%+v", c)
	}
	c = parseCriterion("plain: with colon")
	if !c.Required || c.Check != model.CheckSystem || c.Text != "plain: with colon" {
		t.Fatalf("%+v", c)
	}
}

func TestEndToEndOverSocket(t *testing.T) {
	dir, err := os.MkdirTemp("", "acli")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(dir)
	sock := filepath.Join(dir, "accord.sock")
	f := fixture()
	srv := &rpc.Server{Service: f}
	if err := srv.Listen(sock); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	go srv.Serve(ctx)
	t.Setenv(rpc.EnvAssignment, "")
	var out, errb bytes.Buffer
	a := NewApp(strings.NewReader(""), &out, &errb)
	if code := a.Run(context.Background(), []string{"--socket", sock, "answer", "q_1", "--text", "use pg"}); code != 0 {
		t.Fatalf("code %d: %s", code, errb.String())
	}
	if rep := lastReport(t, f); rep.Changes[0].ID != "q_1" || rep.ObjectiveID != "obj_1" {
		t.Fatalf("%+v", rep)
	}
	out.Reset()
	errb.Reset()
	a = NewApp(strings.NewReader(""), &out, &errb)
	if code := a.Run(context.Background(), []string{"--socket", filepath.Join(dir, "none.sock"), "status"}); code != exitNotRunning {
		t.Fatalf("code %d: %s", code, errb.String())
	}
}
