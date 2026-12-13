package rpc

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/rpc/rpctest"
)

// shortDir returns a temp dir with a short path (socket path limits).
func shortDir(t *testing.T) string {
	d, err := os.MkdirTemp("", "arpc")
	if err != nil {
		t.Fatal(err)
	}
	os.Chmod(d, 0o700)
	t.Cleanup(func() { os.RemoveAll(d) })
	return d
}

func start(t *testing.T, svc api.Service) (*Server, *Client, string) {
	t.Helper()
	path := filepath.Join(shortDir(t), "s", "accord.sock")
	srv := &Server{Service: svc, Logf: t.Logf}
	if err := srv.Listen(path); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() { done <- srv.Serve(ctx) }()
	t.Cleanup(func() {
		cancel()
		select {
		case err := <-done:
			if err != nil {
				t.Errorf("Serve: %v", err)
			}
		case <-time.After(15 * time.Second):
			t.Error("Serve did not return")
		}
	})
	t.Setenv(EnvAssignment, "")
	t.Setenv(EnvToken, "")
	c, err := Dial(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { c.Close() })
	return srv, c, path
}

func TestRoundTripEveryMethod(t *testing.T) {
	f := rpctest.New()
	f.Put("obj_1", model.KindObjective, "obj_1", 3, model.ObjActive, model.Objective{Title: "T"})
	f.Put("crit_1", model.KindCriterion, "obj_1", 1, model.CritActive, model.Criterion{Text: "works"})
	f.Revisions["crit_1"] = []model.Revision{{RecordID: "crit_1", Rev: 1}}
	f.EventLog = []model.Event{{Seq: 1, ObjectiveID: "obj_1", Type: model.EvRecordCreated}, {Seq: 2, ObjectiveID: "obj_1", Type: model.EvJobQueued}}
	f.ViewJSON = json.RawMessage(`{"view":"design","sections":[]}`)
	f.Act = api.Activity{Jobs: []model.Job{{ID: "job_1", Kind: model.JobDesign}}}
	_, c, _ := start(t, f)
	ctx := context.Background()
	agent := api.Credential{AssignmentID: "asg_1", Token: "tok"}

	rev := 3
	rc, err := c.Report(ctx, agent, api.ReportRequest{RequestID: "r1", ObjectiveID: "obj_1",
		Changes: []api.Change{{Op: api.OpObjectivePause, ID: "obj_1", ExpectedRev: &rev, Data: json.RawMessage(`{"reason":"x"}`)}}})
	if err != nil || rc.RequestID != "r1" || !rc.Accepted || len(rc.Records) != 1 {
		t.Fatalf("report: %+v %v", rc, err)
	}
	call, _ := f.Last("report")
	if call.Cred != agent || string(call.Params.(api.ReportRequest).Changes[0].Data) != `{"reason":"x"}` {
		t.Fatalf("report call: %+v", call)
	}

	snap, err := c.Snapshot(ctx, api.Credential{}, api.SnapshotRequest{ObjectiveID: "obj_1", Kinds: []model.Kind{model.KindCriterion}})
	if err != nil || len(snap.Records) != 1 || snap.Records[0].ID != "crit_1" {
		t.Fatalf("snapshot %+v %v", snap, err)
	}
	pg, err := c.Events(ctx, api.Credential{}, api.EventsRequest{Consumer: "me", Limit: 1})
	if err != nil || len(pg.Events) != 1 || !pg.More || pg.NextSeq != 1 {
		t.Fatalf("events %+v %v", pg, err)
	}
	ack, err := c.Ack(ctx, api.Credential{}, api.AckRequest{Consumer: "me", Seq: 1})
	if err != nil || ack.Cursor != 1 {
		t.Fatalf("ack %+v %v", ack, err)
	}
	v, err := c.View(ctx, api.Credential{}, api.ViewRequest{ObjectiveID: "obj_1", View: api.ViewDesign})
	if err != nil || string(v) != `{"view":"design","sections":[]}` {
		t.Fatalf("view %s %v", v, err)
	}
	objs, err := c.ListObjectives(ctx, api.Credential{})
	if err != nil || len(objs) != 1 || objs[0].Rev != 3 {
		t.Fatalf("list %+v %v", objs, err)
	}
	rh, err := c.GetRecord(ctx, api.Credential{}, api.GetRecordRequest{ID: "crit_1", History: true})
	if err != nil || rh.Record.ID != "crit_1" || len(rh.Revisions) != 1 {
		t.Fatalf("get %+v %v", rh, err)
	}
	act, err := c.Activity(ctx, api.Credential{}, "obj_1")
	if err != nil || len(act.Jobs) != 1 {
		t.Fatalf("activity %+v %v", act, err)
	}
	if call, _ := f.Last("activity"); call.Params.(string) != "obj_1" {
		t.Fatal("activity param")
	}
	ref, err := c.PutArtifact(ctx, api.Credential{}, api.PutArtifactRequest{Name: "log.txt", MediaType: "text/plain", Content: []byte("hello")})
	if err != nil || ref.Size != 5 || ref.Name != "log.txt" {
		t.Fatalf("put %+v %v", ref, err)
	}
	b, err := c.GetArtifact(ctx, api.Credential{}, ref.SHA256)
	if err != nil || string(b) != "hello" {
		t.Fatalf("get artifact %q %v", b, err)
	}
	st, err := c.Status(ctx, api.Credential{})
	if err != nil || st.Instance != "inst_1" {
		t.Fatalf("status %+v %v", st, err)
	}
	br, err := c.Backup(ctx, api.Credential{}, "/tmp/bk")
	if err != nil || br.Dir != "/tmp/bk" {
		t.Fatalf("backup %+v %v", br, err)
	}
	if call, _ := f.Last("backup"); call.Params.(string) != "/tmp/bk" {
		t.Fatal("backup param")
	}
}

func TestErrorPropagation(t *testing.T) {
	f := rpctest.New()
	f.Put("crit_1", model.KindCriterion, "obj_1", 2, model.CritActive, model.Criterion{})
	_, c, _ := start(t, f)
	ctx := context.Background()
	one := 1
	_, err := c.Report(ctx, api.Credential{}, api.ReportRequest{RequestID: "r", ObjectiveID: "obj_1",
		Changes: []api.Change{{Op: api.OpCriterionUpdate, ID: "crit_1", ExpectedRev: &one}}})
	if api.CodeOf(err) != api.CodeConflict {
		t.Fatalf("want conflict, got %v", err)
	}
	var ae *api.Error
	if !errors.As(err, &ae) || !strings.Contains(string(ae.Details), `"actual":2`) {
		t.Fatalf("details lost: %+v", ae)
	}
	_, err = c.GetRecord(ctx, api.Credential{}, api.GetRecordRequest{ID: "nope"})
	if api.CodeOf(err) != api.CodeNotFound {
		t.Fatalf("want not_found, got %v", err)
	}
	f.Errors = map[string]error{"status": errors.New("disk on fire"), "view": api.Errorf(api.CodeGate, "not yet")}
	_, err = c.Status(ctx, api.Credential{})
	if api.CodeOf(err) != api.CodeInternal || !strings.Contains(err.Error(), "disk on fire") {
		t.Fatalf("got %v", err)
	}
	_, err = c.View(ctx, api.Credential{}, api.ViewRequest{})
	if api.CodeOf(err) != api.CodeGate {
		t.Fatalf("got %v", err)
	}
	// Connection still usable after errors.
	f.Errors = nil
	if _, err := c.Status(ctx, api.Credential{}); err != nil {
		t.Fatal(err)
	}
}

func TestUnknownMethodAndMalformed(t *testing.T) {
	_, _, path := start(t, rpctest.New())
	conn, err := net.Dial("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	conn.Write([]byte("{\"id\":7,\"method\":\"frobnicate\"}\nnot json\n{\"id\":8,\"method\":\"status\"}\n"))
	buf := make([]byte, 0, 4096)
	tmp := make([]byte, 4096)
	conn.SetReadDeadline(time.Now().Add(5 * time.Second))
	for bytes.Count(buf, []byte("\n")) < 3 {
		n, err := conn.Read(tmp)
		if err != nil {
			t.Fatal(err, string(buf))
		}
		buf = append(buf, tmp[:n]...)
	}
	lines := strings.Split(strings.TrimSpace(string(buf)), "\n")
	var r1, r2, r3 Response
	json.Unmarshal([]byte(lines[0]), &r1)
	json.Unmarshal([]byte(lines[1]), &r2)
	json.Unmarshal([]byte(lines[2]), &r3)
	if r1.ID != 7 || r1.Error == nil || r1.Error.Code != api.CodeInvalid {
		t.Fatalf("r1 %s", lines[0])
	}
	if r2.Error == nil || r2.Error.Code != api.CodeInvalid {
		t.Fatalf("r2 %s", lines[1])
	}
	if r3.ID != 8 || r3.Error != nil {
		t.Fatalf("r3 %s", lines[2])
	}
}

func TestLargeArtifact(t *testing.T) {
	f := rpctest.New()
	_, c, _ := start(t, f)
	big := bytes.Repeat([]byte("0123456789abcdef"), (12<<20)/16) // 12 MiB
	ref, err := c.PutArtifact(context.Background(), api.Credential{}, api.PutArtifactRequest{Name: "big", Content: big})
	if err != nil {
		t.Fatal(err)
	}
	got, err := c.GetArtifact(context.Background(), api.Credential{}, ref.SHA256)
	if err != nil || !bytes.Equal(got, big) {
		t.Fatalf("large artifact mismatch (%d bytes) %v", len(got), err)
	}
	_, err = c.PutArtifact(context.Background(), api.Credential{}, api.PutArtifactRequest{Content: make([]byte, MaxArtifactSize+1)})
	if api.CodeOf(err) != api.CodeInvalid {
		t.Fatalf("oversize: %v", err)
	}
}

func TestConcurrentClients(t *testing.T) {
	f := rpctest.New()
	f.Delay = 20 * time.Millisecond
	_, c, path := start(t, f)
	c2, err := Dial(path)
	if err != nil {
		t.Fatal(err)
	}
	defer c2.Close()
	var wg sync.WaitGroup
	errs := make(chan error, 64)
	startT := time.Now()
	for i := 0; i < 32; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			cl := c
			if i%2 == 1 {
				cl = c2
			}
			rid := "r" + string(rune('a'+i))
			rc, err := cl.Report(context.Background(), api.Credential{}, api.ReportRequest{RequestID: rid, Changes: []api.Change{{Op: api.OpObjectiveCreate}}})
			if err != nil {
				errs <- err
				return
			}
			if rc.RequestID != rid {
				errs <- errors.New("crossed responses: " + rc.RequestID + " != " + rid)
			}
		}(i)
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Error(err)
	}
	if el := time.Since(startT); el > 400*time.Millisecond {
		t.Errorf("calls were serialized: %v", el)
	}
}

func TestContextCancelPropagates(t *testing.T) {
	f := rpctest.New()
	f.Delay = 10 * time.Second
	_, c, _ := start(t, f)
	ctx, cancel := context.WithTimeout(context.Background(), 100*time.Millisecond)
	defer cancel()
	t0 := time.Now()
	_, err := c.Status(ctx, api.Credential{})
	if !errors.Is(err, context.DeadlineExceeded) || time.Since(t0) > 2*time.Second {
		t.Fatalf("got %v after %v", err, time.Since(t0))
	}
	// The server-side call context is cancelled when the connection drops,
	// so the fake returns early and the server can shut down promptly.
}

func TestStaleSocketTakeoverAndSecondServerRefused(t *testing.T) {
	dir := shortDir(t)
	path := filepath.Join(dir, "accord.sock")
	// Stale socket: bound but nobody listening.
	l, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		t.Fatal(err)
	}
	l.SetUnlinkOnClose(false)
	l.Close()
	if _, err := os.Lstat(path); err != nil {
		t.Fatal("stale socket should exist", err)
	}
	s1 := &Server{Service: rpctest.New()}
	if err := s1.Listen(path); err != nil {
		t.Fatalf("takeover: %v", err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() { done <- s1.Serve(ctx) }()

	s2 := &Server{Service: rpctest.New()}
	if err := s2.Listen(path); !errors.Is(err, ErrAlreadyRunning) {
		t.Fatalf("second server: %v", err)
	}
	// Still serving after the refused attempt.
	c, err := Dial(path)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := c.Status(context.Background(), api.Credential{}); err != nil {
		t.Fatal(err)
	}
	c.Close()
	cancel()
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	if _, err := os.Lstat(path); !os.IsNotExist(err) {
		t.Fatalf("socket not removed on close: %v", err)
	}
	// Not a socket: refuse to delete.
	os.WriteFile(path, []byte("x"), 0o600)
	if err := (&Server{Service: rpctest.New()}).Listen(path); err == nil || !strings.Contains(err.Error(), "not a socket") {
		t.Fatalf("regular file: %v", err)
	}
}

func TestSocketModeAndDir(t *testing.T) {
	base := shortDir(t)
	os.Chmod(base, 0o755)
	path := filepath.Join(base, "accord.sock")
	s := &Server{Service: rpctest.New()}
	if err := s.Listen(path); err != nil {
		t.Fatal(err)
	}
	defer s.Close()
	fi, err := os.Lstat(path)
	if err != nil {
		t.Fatal(err)
	}
	if fi.Mode()&os.ModeSocket == 0 || fi.Mode().Perm() != 0o600 {
		t.Fatalf("socket mode %v", fi.Mode())
	}
	di, _ := os.Stat(base)
	if di.Mode().Perm() != 0o700 {
		t.Fatalf("dir mode %v", di.Mode())
	}
}

func TestPeerUIDCheck(t *testing.T) {
	path := filepath.Join(shortDir(t), "accord.sock")
	s := &Server{Service: rpctest.New(), Logf: t.Logf}
	s.peerUID = func(*net.UnixConn) (int, error) { return os.Getuid() + 1, nil }
	if err := s.Listen(path); err != nil {
		t.Fatal(err)
	}
	go s.Serve(context.Background())
	defer s.Close()
	p := &pool{path: path, maxIdle: 1}
	c := &Client{p: p}
	_, err := c.Status(context.Background(), api.Credential{})
	if api.CodeOf(err) != api.CodeUnauthorized {
		t.Fatalf("want unauthorized, got %v", err)
	}
}

func TestRealPeerUID(t *testing.T) {
	path := filepath.Join(shortDir(t), "p.sock")
	ln, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	go func() {
		c, err := net.Dial("unix", path)
		if err == nil {
			time.Sleep(200 * time.Millisecond)
			c.Close()
		}
	}()
	c, err := ln.AcceptUnix()
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	uid, err := peerUID(c)
	if err != nil || uid != os.Getuid() {
		t.Fatalf("peerUID = %d, %v", uid, err)
	}
}

func TestEnvCredentialAndWithCredential(t *testing.T) {
	f := rpctest.New()
	_, _, path := start(t, f)
	t.Setenv(EnvAssignment, "asg_9")
	t.Setenv(EnvToken, "secret")
	c, err := Dial(path)
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	c.Status(context.Background(), api.Credential{})
	call, _ := f.Last("status")
	if call.Cred != (api.Credential{AssignmentID: "asg_9", Token: "secret"}) {
		t.Fatalf("env cred not used: %+v", call.Cred)
	}
	c.WithCredential(api.Credential{AssignmentID: "asg_2", Token: "t2"}).Status(context.Background(), api.Credential{})
	call, _ = f.Last("status")
	if call.Cred.AssignmentID != "asg_2" {
		t.Fatalf("WithCredential: %+v", call.Cred)
	}
	explicit := api.Credential{AssignmentID: "asg_3", Token: "t3"}
	c.Status(context.Background(), explicit)
	call, _ = f.Last("status")
	if !reflect.DeepEqual(call.Cred, explicit) {
		t.Fatal("explicit cred not used")
	}
}

func TestNotRunning(t *testing.T) {
	_, err := Dial(filepath.Join(shortDir(t), "none.sock"))
	if !IsNotRunning(err) {
		t.Fatalf("got %v", err)
	}
}

func TestServerRestartClientReconnects(t *testing.T) {
	path := filepath.Join(shortDir(t), "accord.sock")
	s1 := &Server{Service: rpctest.New()}
	if err := s1.Listen(path); err != nil {
		t.Fatal(err)
	}
	go s1.Serve(context.Background())
	c, err := Dial(path)
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	if _, err := c.Status(context.Background(), api.Credential{}); err != nil {
		t.Fatal(err)
	}
	s1.Close()
	s2 := &Server{Service: rpctest.New()}
	if err := s2.Listen(path); err != nil {
		t.Fatal(err)
	}
	go s2.Serve(context.Background())
	defer s2.Close()
	// The pooled connection is dead; the client must transparently redial.
	if _, err := c.Status(context.Background(), api.Credential{}); err != nil {
		t.Fatalf("after restart: %v", err)
	}
}

func TestGracefulShutdownFinishesInFlight(t *testing.T) {
	f := rpctest.New()
	f.Delay = 300 * time.Millisecond
	path := filepath.Join(shortDir(t), "accord.sock")
	s := &Server{Service: f}
	if err := s.Listen(path); err != nil {
		t.Fatal(err)
	}
	go s.Serve(context.Background())
	c, err := Dial(path)
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	res := make(chan error, 1)
	go func() {
		_, err := c.Status(context.Background(), api.Credential{})
		res <- err
	}()
	time.Sleep(100 * time.Millisecond)
	if err := s.Close(); err != nil {
		t.Fatal(err)
	}
	if err := <-res; err != nil {
		t.Fatalf("in-flight request failed: %v", err)
	}
}
