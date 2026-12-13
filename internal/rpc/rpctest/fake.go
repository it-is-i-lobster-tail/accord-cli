// Package rpctest provides an in-memory fake api.Service for transport and
// client tests. It records every call and keeps a tiny record store so that
// expected-revision conflicts and reads behave plausibly.
package rpctest

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"sort"
	"sync"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// Call is one recorded Service invocation.
type Call struct {
	Method string
	Cred   api.Credential
	Params any // the typed request (e.g. api.ReportRequest, string objective ID)
}

// Fake is a goroutine-safe in-memory api.Service.
type Fake struct {
	mu        sync.Mutex
	calls     []Call
	Records   map[string]model.Record
	Revisions map[string][]model.Revision
	Artifacts map[string][]byte
	Cursors   map[string]int64
	EventLog  []model.Event
	ViewJSON  json.RawMessage
	Act       api.Activity
	StatusV   api.Status
	// Errors injects an error per method name (rpc method names, e.g. "report").
	Errors map[string]error
	// ReportFunc overrides the default Report behaviour when set.
	ReportFunc func(ctx context.Context, cred api.Credential, req api.ReportRequest) (*api.Receipt, error)
	// Delay is applied to every call (honours ctx cancellation).
	Delay time.Duration
}

// New returns an empty Fake.
func New() *Fake {
	return &Fake{
		Records: map[string]model.Record{}, Revisions: map[string][]model.Revision{},
		Artifacts: map[string][]byte{}, Cursors: map[string]int64{},
		ViewJSON: json.RawMessage(`{"view":"overview"}`),
		StatusV:  api.Status{Version: "test", Instance: "inst_1", SchedulerOn: true},
	}
}

// Put stores a record (data is marshalled).
func (f *Fake) Put(id string, kind model.Kind, objectiveID string, rev int, state string, data any) {
	b, _ := json.Marshal(data)
	f.mu.Lock()
	defer f.mu.Unlock()
	f.Records[id] = model.Record{ID: id, Kind: kind, ObjectiveID: objectiveID, Rev: rev, State: state, Data: b}
}

// Calls returns a copy of the recorded calls.
func (f *Fake) Calls() []Call {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]Call(nil), f.calls...)
}

// Last returns the last recorded call with the given method.
func (f *Fake) Last(method string) (Call, bool) {
	f.mu.Lock()
	defer f.mu.Unlock()
	for i := len(f.calls) - 1; i >= 0; i-- {
		if f.calls[i].Method == method {
			return f.calls[i], true
		}
	}
	return Call{}, false
}

// Reports returns every recorded report request.
func (f *Fake) Reports() []api.ReportRequest {
	var out []api.ReportRequest
	for _, c := range f.Calls() {
		if c.Method == "report" {
			out = append(out, c.Params.(api.ReportRequest))
		}
	}
	return out
}

func (f *Fake) begin(ctx context.Context, method string, cred api.Credential, params any) error {
	f.mu.Lock()
	f.calls = append(f.calls, Call{Method: method, Cred: cred, Params: params})
	err := f.Errors[method]
	d := f.Delay
	f.mu.Unlock()
	if d > 0 {
		select {
		case <-time.After(d):
		case <-ctx.Done():
			return ctx.Err()
		}
	}
	return err
}

func (f *Fake) Report(ctx context.Context, cred api.Credential, req api.ReportRequest) (*api.Receipt, error) {
	if err := f.begin(ctx, "report", cred, req); err != nil {
		return nil, err
	}
	if f.ReportFunc != nil {
		return f.ReportFunc(ctx, cred, req)
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	if req.RequestID == "" {
		return nil, api.Errorf(api.CodeInvalid, "request_id is required")
	}
	conflicts := map[string]map[string]int{}
	check := func(id string, want int) {
		if r, ok := f.Records[id]; ok && r.Rev != want {
			conflicts[id] = map[string]int{"expected": want, "actual": r.Rev}
		}
	}
	for id, rev := range req.Expected {
		check(id, rev)
	}
	for _, c := range req.Changes {
		if c.ExpectedRev != nil && c.ID != "" {
			check(c.ID, *c.ExpectedRev)
		}
	}
	if len(conflicts) > 0 {
		d, _ := json.Marshal(conflicts)
		return nil, &api.Error{Code: api.CodeConflict, Message: "expected revision mismatch", Details: d}
	}
	obj := req.ObjectiveID
	if obj == "" {
		obj = "obj_new"
	}
	rc := &api.Receipt{RequestID: req.RequestID, ObjectiveID: obj, Accepted: true, FirstSeq: 1, LastSeq: 2}
	for i, c := range req.Changes {
		id := c.ID
		if id == "" {
			id = fmt.Sprintf("rec_%d", i)
		}
		rc.Records = append(rc.Records, model.Ref{ID: id, Rev: 1})
	}
	return rc, nil
}

func (f *Fake) Snapshot(ctx context.Context, cred api.Credential, req api.SnapshotRequest) (*api.Snapshot, error) {
	if err := f.begin(ctx, "snapshot", cred, req); err != nil {
		return nil, err
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	kinds := map[model.Kind]bool{}
	for _, k := range req.Kinds {
		kinds[k] = true
	}
	s := &api.Snapshot{ObjectiveID: req.ObjectiveID, Cursor: int64(len(f.EventLog)), Records: []model.Record{}}
	for _, r := range f.sorted() {
		if r.ObjectiveID == req.ObjectiveID && (len(kinds) == 0 || kinds[r.Kind]) {
			s.Records = append(s.Records, r)
		}
	}
	return s, nil
}

func (f *Fake) Events(ctx context.Context, cred api.Credential, req api.EventsRequest) (*api.EventsPage, error) {
	if err := f.begin(ctx, "events", cred, req); err != nil {
		return nil, err
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	cur := f.Cursors[req.Consumer]
	after := cur
	if req.After != nil {
		after = *req.After
	}
	limit := req.Limit
	if limit <= 0 {
		limit = 100
	}
	p := &api.EventsPage{Events: []model.Event{}, Cursor: cur, NextSeq: after}
	for _, e := range f.EventLog {
		if e.Seq <= after || (req.ObjectiveID != "" && e.ObjectiveID != req.ObjectiveID) {
			continue
		}
		if len(p.Events) == limit {
			p.More = true
			break
		}
		p.Events = append(p.Events, e)
		p.NextSeq = e.Seq
	}
	return p, nil
}

func (f *Fake) Ack(ctx context.Context, cred api.Credential, req api.AckRequest) (*api.AckResponse, error) {
	if err := f.begin(ctx, "ack", cred, req); err != nil {
		return nil, err
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	if req.Seq > f.Cursors[req.Consumer] {
		f.Cursors[req.Consumer] = req.Seq
	}
	return &api.AckResponse{Cursor: f.Cursors[req.Consumer]}, nil
}

func (f *Fake) View(ctx context.Context, cred api.Credential, req api.ViewRequest) (json.RawMessage, error) {
	if err := f.begin(ctx, "view", cred, req); err != nil {
		return nil, err
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.ViewJSON, nil
}

func (f *Fake) ListObjectives(ctx context.Context, cred api.Credential) ([]model.Record, error) {
	if err := f.begin(ctx, "list_objectives", cred, nil); err != nil {
		return nil, err
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	out := []model.Record{}
	for _, r := range f.sorted() {
		if r.Kind == model.KindObjective {
			out = append(out, r)
		}
	}
	return out, nil
}

func (f *Fake) GetRecord(ctx context.Context, cred api.Credential, req api.GetRecordRequest) (*api.RecordWithHistory, error) {
	if err := f.begin(ctx, "get_record", cred, req); err != nil {
		return nil, err
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	r, ok := f.Records[req.ID]
	if !ok {
		return nil, api.Errorf(api.CodeNotFound, "record %s not found", req.ID)
	}
	out := &api.RecordWithHistory{Record: r}
	if req.History {
		out.Revisions = f.Revisions[req.ID]
	}
	return out, nil
}

func (f *Fake) Activity(ctx context.Context, cred api.Credential, objectiveID string) (*api.Activity, error) {
	if err := f.begin(ctx, "activity", cred, objectiveID); err != nil {
		return nil, err
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	a := f.Act
	return &a, nil
}

func (f *Fake) PutArtifact(ctx context.Context, cred api.Credential, req api.PutArtifactRequest) (*model.ArtifactRef, error) {
	if err := f.begin(ctx, "put_artifact", cred, api.PutArtifactRequest{Name: req.Name, MediaType: req.MediaType}); err != nil {
		return nil, err
	}
	sum := sha256.Sum256(req.Content)
	h := hex.EncodeToString(sum[:])
	f.mu.Lock()
	f.Artifacts[h] = append([]byte(nil), req.Content...)
	f.mu.Unlock()
	return &model.ArtifactRef{SHA256: h, Name: req.Name, MediaType: req.MediaType, Size: int64(len(req.Content))}, nil
}

func (f *Fake) GetArtifact(ctx context.Context, cred api.Credential, sha string) ([]byte, error) {
	if err := f.begin(ctx, "get_artifact", cred, sha); err != nil {
		return nil, err
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	b, ok := f.Artifacts[sha]
	if !ok {
		return nil, api.Errorf(api.CodeNotFound, "artifact %s not found", sha)
	}
	return b, nil
}

func (f *Fake) Status(ctx context.Context, cred api.Credential) (*api.Status, error) {
	if err := f.begin(ctx, "status", cred, nil); err != nil {
		return nil, err
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	s := f.StatusV
	return &s, nil
}

func (f *Fake) Backup(ctx context.Context, cred api.Credential, destDir string) (*api.BackupResult, error) {
	if err := f.begin(ctx, "backup", cred, destDir); err != nil {
		return nil, err
	}
	return &api.BackupResult{Dir: destDir, DBBytes: 4096, Artifacts: len(f.Artifacts)}, nil
}

func (f *Fake) sorted() []model.Record {
	out := make([]model.Record, 0, len(f.Records))
	for _, r := range f.Records {
		out = append(out, r)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ID < out[j].ID })
	return out
}

var _ api.Service = (*Fake)(nil)
