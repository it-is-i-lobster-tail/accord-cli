package coord

import (
	"context"
	"encoding/json"
	"path/filepath"
	"strings"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// Events page limits.
const (
	defaultEventsLimit = 100
	maxEventsLimit     = 500
)

// read authenticates cred and runs fn in a read-only transaction.
func (c *Coordinator) read(ctx context.Context, cred api.Credential, fn func(tx *store.Tx, asg *model.Assignment) error) error {
	err := c.db.Read(ctx, func(tx *store.Tx) error {
		_, asg, err := authenticate(tx, cred)
		if err != nil {
			return err
		}
		return fn(tx, asg)
	})
	return mapErr(err)
}

func ownObjective(asg *model.Assignment, objectiveID string) error {
	if asg != nil && objectiveID != asg.ObjectiveID {
		return api.Errorf(api.CodeForbidden, "an agent may only read its own objective")
	}
	return nil
}

func requireObjective(tx *store.Tx, id string) (model.Record, error) {
	if id == "" {
		return model.Record{}, api.Errorf(api.CodeInvalid, "objective_id is required")
	}
	r, err := tx.GetRecord(id)
	if err != nil {
		return r, err
	}
	if r.Kind != model.KindObjective {
		return r, api.Errorf(api.CodeNotFound, "objective %s not found", id)
	}
	return r, nil
}

// Snapshot returns an objective's records, assignments and jobs with the
// matching event cursor, from one read transaction.
func (c *Coordinator) Snapshot(ctx context.Context, cred api.Credential, req api.SnapshotRequest) (*api.Snapshot, error) {
	var out *api.Snapshot
	err := c.read(ctx, cred, func(tx *store.Tx, asg *model.Assignment) error {
		if err := ownObjective(asg, req.ObjectiveID); err != nil {
			return err
		}
		if _, err := requireObjective(tx, req.ObjectiveID); err != nil {
			return err
		}
		recs, err := tx.ListRecords(req.ObjectiveID, req.Kinds...)
		if err != nil {
			return err
		}
		asgs, err := tx.ListAssignments(req.ObjectiveID)
		if err != nil {
			return err
		}
		jobs, err := tx.ListJobs(req.ObjectiveID)
		if err != nil {
			return err
		}
		seq, err := tx.MaxSeq()
		if err != nil {
			return err
		}
		out = &api.Snapshot{ObjectiveID: req.ObjectiveID, Cursor: seq, Records: recs, Assignments: asgs, Jobs: jobs}
		return nil
	})
	return out, err
}

// eventScope resolves the consumer and objective scope for Events/Ack.
func eventScope(asg *model.Assignment, consumer, objectiveID string) (string, string, error) {
	if asg != nil {
		if consumer != "" && consumer != asg.ID {
			return "", "", api.Errorf(api.CodeForbidden, "an agent may only use the consumer named by its assignment ID")
		}
		if objectiveID != "" && objectiveID != asg.ObjectiveID {
			return "", "", api.Errorf(api.CodeForbidden, "an agent may only read its own objective")
		}
		return asg.ID, asg.ObjectiveID, nil
	}
	if consumer == "" {
		return "", "", api.Errorf(api.CodeInvalid, "consumer is required")
	}
	return consumer, objectiveID, nil
}

// Events returns events after the consumer's cursor (or After) in a bounded
// page. It never writes; a cursor that does not exist yet reads as 0.
// Service-wide events (no objective) are visible only to unscoped consumers.
func (c *Coordinator) Events(ctx context.Context, cred api.Credential, req api.EventsRequest) (*api.EventsPage, error) {
	var out *api.EventsPage
	err := c.read(ctx, cred, func(tx *store.Tx, asg *model.Assignment) error {
		consumer, scope, err := eventScope(asg, req.Consumer, req.ObjectiveID)
		if err != nil {
			return err
		}
		curScope, last, found, err := tx.GetCursor(consumer)
		if err != nil {
			return err
		}
		if found && curScope != scope {
			return api.Errorf(api.CodeInvalid, "consumer %s has objective scope %q, not %q", consumer, curScope, scope)
		}
		if scope != "" {
			if _, err := requireObjective(tx, scope); err != nil {
				return err
			}
		}
		pos := last
		if req.After != nil {
			pos = max(*req.After, 0)
		}
		limit := req.Limit
		if limit <= 0 {
			limit = defaultEventsLimit
		}
		limit = min(limit, maxEventsLimit)
		evs, more, err := tx.EventsAfter(scope, pos, limit)
		if err != nil {
			return err
		}
		next := pos
		if len(evs) > 0 {
			next = evs[len(evs)-1].Seq
		}
		out = &api.EventsPage{Events: evs, Cursor: last, NextSeq: next, More: more}
		return nil
	})
	return out, err
}

// Ack advances the consumer's cursor (monotonic, clamped to the newest event).
func (c *Coordinator) Ack(ctx context.Context, cred api.Credential, req api.AckRequest) (*api.AckResponse, error) {
	var out *api.AckResponse
	err := c.db.Write(ctx, func(tx *store.Tx) error {
		_, asg, err := authenticate(tx, cred)
		if err != nil {
			return err
		}
		consumer, scope, err := eventScope(asg, req.Consumer, req.ObjectiveID)
		if err != nil {
			return err
		}
		if scope != "" {
			if _, err := requireObjective(tx, scope); err != nil {
				return err
			}
		}
		pos, err := tx.AdvanceCursor(consumer, scope, req.Seq)
		if err != nil {
			return err
		}
		out = &api.AckResponse{Cursor: pos}
		return nil
	})
	return out, mapErr(err)
}

// View renders one of the six board views as JSON.
func (c *Coordinator) View(ctx context.Context, cred api.Credential, req api.ViewRequest) (json.RawMessage, error) {
	var out json.RawMessage
	err := c.read(ctx, cred, func(tx *store.Tx, asg *model.Assignment) error {
		if err := ownObjective(asg, req.ObjectiveID); err != nil {
			return err
		}
		if _, err := requireObjective(tx, req.ObjectiveID); err != nil {
			return err
		}
		b, err := loadBoard(tx, c.cfg, req.ObjectiveID, true)
		if err != nil {
			return err
		}
		v, err := b.View(req.View)
		if err != nil {
			return err
		}
		out, err = json.Marshal(v)
		return err
	})
	return out, err
}

// ListObjectives lists objective records (an agent sees only its own).
func (c *Coordinator) ListObjectives(ctx context.Context, cred api.Credential) ([]model.Record, error) {
	var out []model.Record
	err := c.read(ctx, cred, func(tx *store.Tx, asg *model.Assignment) error {
		all, err := tx.ListObjectives()
		if err != nil {
			return err
		}
		out = []model.Record{}
		for _, r := range all {
			if asg == nil || r.ID == asg.ObjectiveID {
				out = append(out, r)
			}
		}
		return nil
	})
	return out, err
}

// GetRecord returns a record and optionally its revisions.
func (c *Coordinator) GetRecord(ctx context.Context, cred api.Credential, req api.GetRecordRequest) (*api.RecordWithHistory, error) {
	var out *api.RecordWithHistory
	err := c.read(ctx, cred, func(tx *store.Tx, asg *model.Assignment) error {
		r, err := tx.GetRecord(req.ID)
		if err != nil {
			return err
		}
		if err := ownObjective(asg, r.ObjectiveID); err != nil {
			return err
		}
		out = &api.RecordWithHistory{Record: r}
		if req.History {
			if out.Revisions, err = tx.Revisions(r.ID); err != nil {
				return err
			}
		}
		return nil
	})
	return out, err
}

// Activity lists an objective's assignments, jobs and attempts.
func (c *Coordinator) Activity(ctx context.Context, cred api.Credential, objectiveID string) (*api.Activity, error) {
	var out *api.Activity
	err := c.read(ctx, cred, func(tx *store.Tx, asg *model.Assignment) error {
		if err := ownObjective(asg, objectiveID); err != nil {
			return err
		}
		if _, err := requireObjective(tx, objectiveID); err != nil {
			return err
		}
		asgs, err := tx.ListAssignments(objectiveID)
		if err != nil {
			return err
		}
		jobs, err := tx.ListJobs(objectiveID)
		if err != nil {
			return err
		}
		atts := []model.Attempt{}
		for _, j := range jobs {
			as, err := tx.ListAttemptsByJob(j.ID)
			if err != nil {
				return err
			}
			atts = append(atts, as...)
		}
		out = &api.Activity{Assignments: asgs, Jobs: jobs, Attempts: atts}
		return nil
	})
	return out, err
}

// PutArtifact stores bytes content-addressed and indexes them.
func (c *Coordinator) PutArtifact(ctx context.Context, cred api.Credential, req api.PutArtifactRequest) (*model.ArtifactRef, error) {
	if err := c.read(ctx, cred, func(*store.Tx, *model.Assignment) error { return nil }); err != nil {
		return nil, err
	}
	if blank(req.Name) {
		return nil, api.Errorf(api.CodeInvalid, "artifact name is required")
	}
	ref, err := c.db.PutArtifact(ctx, req.Name, req.MediaType, req.Content)
	if err != nil {
		return nil, mapErr(err)
	}
	return &ref, nil
}

// GetArtifact returns an artifact's bytes.
func (c *Coordinator) GetArtifact(ctx context.Context, cred api.Credential, sha string) ([]byte, error) {
	if err := c.read(ctx, cred, func(tx *store.Tx, _ *model.Assignment) error {
		_, err := tx.GetArtifactMeta(sha)
		return err
	}); err != nil {
		return nil, err
	}
	b, err := c.db.Artifacts.Get(sha)
	if err != nil {
		return nil, mapErr(err)
	}
	return b, nil
}

// Status reports service health and counters.
func (c *Coordinator) Status(ctx context.Context, cred api.Credential) (*api.Status, error) {
	st := &api.Status{Version: c.version, Instance: c.instance, DataDir: c.db.Dir,
		StartedAt: c.started.UTC().Format("2006-01-02T15:04:05Z07:00")}
	c.mu.Lock()
	info := c.schedInfo
	c.mu.Unlock()
	hasInfo := info != nil
	if hasInfo {
		st.SchedulerOn, st.RunningJobs = info()
	}
	err := c.read(ctx, cred, func(tx *store.Tx, _ *model.Assignment) error {
		var err error
		if st.QueuedJobs, err = tx.CountJobs(model.JobQueued); err != nil {
			return err
		}
		if !hasInfo {
			if st.RunningJobs, err = tx.CountJobs(model.JobRunning); err != nil {
				return err
			}
		}
		qs, err := tx.ListRecords("", model.KindQuestion)
		if err != nil {
			return err
		}
		for _, q := range qs {
			if q.State == model.QuestionOpen {
				st.OpenQuestions++
			}
		}
		st.LastEventSeq, err = tx.MaxSeq()
		return err
	})
	if err != nil {
		return nil, err
	}
	return st, nil
}

// Backup writes a consistent snapshot into destDir (default
// <data>/backups/<timestamp>). Backups inside <data>/backups are pruned to
// Retention.KeepBackups (when > 0). User only.
func (c *Coordinator) Backup(ctx context.Context, cred api.Credential, destDir string) (*api.BackupResult, error) {
	if cred.AssignmentID != "" {
		return nil, api.Errorf(api.CodeForbidden, "backups are user only")
	}
	if err := c.read(ctx, cred, func(*store.Tx, *model.Assignment) error { return nil }); err != nil {
		return nil, err
	}
	parent := filepath.Join(c.db.Dir, "backups")
	if destDir == "" {
		destDir = filepath.Join(parent, store.BackupDirName(c.now()))
	}
	abs, err := filepath.Abs(destDir)
	if err != nil {
		return nil, api.Errorf(api.CodeInvalid, "%v", err)
	}
	n, arts, err := c.db.Backup(ctx, abs)
	if err != nil {
		return nil, api.Errorf(api.CodeInternal, "%v", err)
	}
	if rel, err := filepath.Rel(parent, abs); err == nil && rel != "." && !strings.HasPrefix(rel, "..") && c.cfg.Retention.KeepBackups > 0 {
		if _, err := store.PruneBackups(parent, c.cfg.Retention.KeepBackups); err != nil {
			c.log.Warn("coord: prune backups", "err", err)
		}
	}
	return &api.BackupResult{Dir: abs, DBBytes: n, Artifacts: arts}, nil
}
