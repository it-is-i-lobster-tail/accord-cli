package sched

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/provider"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// maxLogBytes caps the stored worker log; larger logs keep head and tail.
const maxLogBytes = 8 << 20

// userCred is the zero credential: the in-process user identity, used for
// reads and artifact storage (never for reports).
var userCred = api.Credential{}

// execute runs one claimed attempt end to end and returns its outcome, or
// nil when the context was cancelled (shutdown or lost lease): the attempt
// is then left running for recovery.
func (s *Scheduler) execute(ctx context.Context, c claimed) *AttemptOutcome {
	log := s.log.With("job", c.job.ID, "kind", c.job.Kind, "attempt", c.attempt.ID)
	// Until a worker actually runs, report the assignment's existing session:
	// a fresh ID that was never used must not be resumed later.
	out := &AttemptOutcome{AttemptID: c.attempt.ID, SessionID: c.asg.SessionID}
	finish := func(kind OutcomeKind, code string, format string, a ...any) *AttemptOutcome {
		if ctx.Err() != nil {
			return nil
		}
		out.Kind = kind
		out.ErrorCode = code
		if format != "" {
			out.Error = fmt.Sprintf(format, a...)
		}
		return out
	}
	persona, ok := model.JobPersona[c.job.Kind]
	if !ok {
		return finish(OutcomeFailed, "", "unknown job kind %q", c.job.Kind)
	}

	// 1. Context.
	snap, err := s.o.Runtime.Snapshot(ctx, userCred, api.SnapshotRequest{ObjectiveID: c.job.ObjectiveID})
	if err != nil {
		return finish(OutcomeRetry, "", "load snapshot: %v", err)
	}
	cfg := c.cfg
	if fresh, err := s.o.Runtime.ObjectiveConfig(ctx, c.job.ObjectiveID); err == nil {
		cfg = fresh
	}
	jc := &jobContext{
		job: c.job, attempt: c.attempt, asg: c.asg, cfg: cfg, persona: persona,
		snap: snap, ix: newSnapIndex(snap),
		lookup: func(id string, rev int) (model.Revision, error) {
			var r model.Revision
			err := s.o.Runtime.Query(ctx, func(tx *store.Tx) error {
				var err error
				r, err = tx.GetRevision(id, rev)
				return err
			})
			return r, err
		},
	}
	for _, a := range snap.Assignments {
		if a.ID == c.asg.ID {
			jc.asg = a
		}
	}
	if err := resolveSubjects(jc); err != nil {
		// The job no longer matches the board (e.g. the subject moved on):
		// let the coordinator decide whether it is still needed.
		return finish(OutcomeRejected, api.CodeGate, "job subject not actionable: %v", err)
	}
	jc.feedback = s.priorFeedback(ctx, c)

	// Credential first so the token can be redacted from everything stored.
	// It is never given to the worker.
	cred, err := s.o.Runtime.Credential(ctx, c.asg.ID)
	if err != nil {
		return finish(OutcomeRetry, "", "issue assignment credential: %v", err)
	}
	redact := func(s string) string { return provider.Redact(s, cred.Token) }

	// 2. Workspace.
	ws, err := s.prepare(ctx, jc)
	if err != nil {
		return finish(OutcomeRetry, "", "%s", redact("prepare workspace: "+err.Error()))
	}
	jc.ws = ws
	defer s.cleanup(jc)

	// 3. Prompt.
	system, prompt, schema, err := buildPrompt(jc)
	if err != nil {
		return finish(OutcomeFailed, "", "%v", err)
	}

	// 4. Launch.
	profile, ok := cfg.Profiles[jc.asg.Profile]
	if !ok {
		profile = model.ModelProfile{Provider: jc.asg.Provider, Model: jc.asg.Model, Effort: jc.asg.Effort}
	}
	provName := profile.Provider
	if provName == "" {
		provName = jc.asg.Provider
	}
	pcfg, ok := cfg.Providers[provName]
	if !ok {
		return finish(OutcomeFailed, "", "provider %q is not configured", provName)
	}
	prov, err := s.o.Providers(provName, pcfg)
	if err != nil {
		return finish(OutcomeFailed, "", "provider %q: %v", provName, err)
	}
	modelName, effort := profile.Model, profile.Effort
	if modelName == "" {
		modelName = jc.asg.Model
	}
	if effort == "" {
		effort = jc.asg.Effort
	}
	logPath := filepath.Join(s.o.DataDir, "logs", c.attempt.ID+".log")
	_ = os.Remove(logPath) // a re-run of the same attempt starts a fresh log
	inv := provider.Invocation{
		SessionID:    c.attempt.SessionID,
		Resume:       jc.asg.SessionID != "" && jc.asg.SessionID == c.attempt.SessionID,
		WorkDir:      ws.dir,
		Prompt:       prompt,
		SystemPrompt: system,
		Model:        modelName,
		Effort:       effort,
		Access:       ws.access,
		AllowNetwork: ws.allowNetwork,
		AllowShell:   ws.allowShell,
		ExtraArgs:    profile.Args,
		Env:          ws.env,
		OutputSchema: schema,
		LogPath:      logPath,
		Timeout:      time.Duration(resolvedLimits(cfg).JobTimeout),
	}
	if inv.SessionID == "" {
		inv.SessionID = newSessionID()
	}
	res, runErr := prov.Run(ctx, inv)
	cost := 0.0
	if res != nil {
		cost += res.CostUSD
	}
	var ee *provider.ExitError
	if inv.Resume && errors.As(runErr, &ee) && (res == nil || (res.Output == nil && strings.TrimSpace(res.Final) == "")) && ctx.Err() == nil {
		// The session could not be resumed (expired, or a provider that
		// assigns its own IDs): start a fresh session once.
		log.Warn("resume failed; retrying with a fresh session", "session", inv.SessionID, "err", runErr)
		inv.Resume = false
		inv.SessionID = newSessionID()
		res, runErr = prov.Run(ctx, inv)
		if res != nil {
			cost += res.CostUSD
		}
	}
	if ctx.Err() != nil {
		return nil
	}
	out.CostUSD = cost
	out.SessionID = inv.SessionID
	if res != nil && res.SessionID != "" {
		out.SessionID = res.SessionID
	}
	out.Log = s.storeLog(ctx, logPath, c.attempt.ID, cred.Token)

	if runErr != nil {
		msg := redact(runErr.Error())
		if errors.Is(runErr, provider.ErrBinaryMissing) {
			return finish(OutcomeFailed, "", "%s", msg)
		}
		return finish(OutcomeRetry, "", "%s", msg)
	}

	// Finalize the workspace (commit leftovers, check integration).
	if err := s.afterRun(jc); err != nil {
		return finish(OutcomeRetry, "", "%s", redact(err.Error()))
	}

	// 5. Translate.
	var raw json.RawMessage
	if res != nil {
		raw = res.Output
	}
	wo, err := parseOutput(jc, raw)
	if err != nil {
		return finish(OutcomeRetry, "", "%s", redact(invalidOutputPrefix+err.Error()))
	}
	req, err := buildReport(jc, wo, out.Log)
	if err != nil {
		return finish(OutcomeRetry, "", "%s", redact(err.Error()))
	}
	rcpt, err := s.o.Runtime.Report(ctx, cred, req)
	if err != nil {
		if ctx.Err() != nil {
			return nil
		}
		code := api.CodeOf(err)
		switch code {
		case api.CodeConflict, api.CodeGate, api.CodeForbidden, api.CodeInvalid, api.CodeRequestIDReuse,
			api.CodeUnauthorized, api.CodeNotFound:
			return finish(OutcomeRejected, code, "report rejected: %s", redact(err.Error()))
		default:
			return finish(OutcomeRetry, code, "submit report: %s", redact(err.Error()))
		}
	}
	log.Info("report accepted", "request", req.RequestID, "replayed", rcpt != nil && rcpt.Replayed, "changes", len(req.Changes))
	return finish(OutcomeSucceeded, "", "")
}

// resolveSubjects finds the records the job acts on and checks they are
// still actionable.
func resolveSubjects(jc *jobContext) error {
	objRec, ok := jc.ix.get(jc.job.ObjectiveID)
	if !ok {
		return fmt.Errorf("objective %s not in snapshot", jc.job.ObjectiveID)
	}
	jc.objRec = objRec
	jc.obj = decode[model.Objective](objRec)
	jc.baseline = jc.ix.latest(model.KindBaseline, model.BaselineApproved)

	subject := func(kind model.Kind, fallback string) (*model.Record, error) {
		for _, id := range []string{jc.job.SubjectID, fallback} {
			if r, ok := jc.ix.get(id); ok && r.Kind == kind {
				return &r, nil
			}
		}
		return nil, fmt.Errorf("no %s subject (job subject %q)", kind, jc.job.SubjectID)
	}
	var err error
	switch jc.job.Kind {
	case model.JobChallenge:
		var fb string
		if l := jc.ix.latest(model.KindBaseline, model.BaselineProposed); l != nil {
			fb = l.ID
		}
		if jc.baseline, err = subject(model.KindBaseline, fb); err != nil {
			return err
		}
		if jc.baseline.State != model.BaselineProposed {
			return fmt.Errorf("baseline %s is %s, not proposed", jc.baseline.ID, jc.baseline.State)
		}
	case model.JobPlan:
		if jc.baseline == nil {
			return errors.New("no approved baseline to plan from")
		}
	case model.JobPlanCheck:
		var fb string
		if l := jc.ix.latest(model.KindPlan, model.PlanProposed); l != nil {
			fb = l.ID
		}
		if jc.plan, err = subject(model.KindPlan, fb); err != nil {
			return err
		}
		if jc.plan.State != model.PlanProposed {
			return fmt.Errorf("plan %s is %s, not proposed", jc.plan.ID, jc.plan.State)
		}
		if b, ok := jc.ix.get(decode[model.Plan](*jc.plan).Baseline.ID); ok {
			jc.baseline = &b
		}
	case model.JobImplement:
		if jc.task, err = subject(model.KindTask, jc.asg.SubjectID); err != nil {
			return err
		}
		if jc.task.State != model.TaskImplementing {
			return fmt.Errorf("task %s is %s, not implementing", jc.task.ID, jc.task.State)
		}
	case model.JobReview:
		if jc.task, err = subject(model.KindTask, jc.asg.SubjectID); err != nil {
			return err
		}
		if jc.task.State != model.TaskInReview || decode[model.Task](*jc.task).CandidateCommit == "" {
			return fmt.Errorf("task %s is %s without a candidate in review", jc.task.ID, jc.task.State)
		}
	case model.JobVerify:
		var fb string
		if l := jc.ix.latest(model.KindCandidate, model.CandidateBuilt); l != nil {
			fb = l.ID
		}
		if jc.candidate, err = subject(model.KindCandidate, fb); err != nil {
			return err
		}
		if jc.candidate.State != model.CandidateBuilt {
			return fmt.Errorf("candidate %s is %s, not built", jc.candidate.ID, jc.candidate.State)
		}
	}
	return nil
}

// priorFeedback describes how the previous attempt of this job ended, so
// the worker can correct itself (notably invalid output).
func (s *Scheduler) priorFeedback(ctx context.Context, c claimed) string {
	var prev []model.Attempt
	_ = s.o.Runtime.Query(ctx, func(tx *store.Tx) error {
		var err error
		prev, err = tx.ListAttemptsByJob(c.job.ID)
		return err
	})
	var last *model.Attempt
	for i := range prev {
		if prev[i].ID != c.attempt.ID && prev[i].N < c.attempt.N && (last == nil || prev[i].N > last.N) {
			last = &prev[i]
		}
	}
	msg := ""
	if last != nil {
		msg = last.Error
	}
	if msg == "" {
		msg = c.job.Error
	}
	switch {
	case msg == "":
		return ""
	case strings.HasPrefix(msg, invalidOutputPrefix):
		return "Your previous output was invalid because " + strings.TrimPrefix(msg, invalidOutputPrefix) +
			". End this run with a single JSON object that matches the schema exactly."
	default:
		return "The previous attempt of this job ended with: " + msg
	}
}

// storeLog stores the worker log (redacted, capped) as an artifact. The
// on-disk log is rewritten redacted as well.
func (s *Scheduler) storeLog(ctx context.Context, path, attemptID, token string) *model.ArtifactRef {
	b, err := os.ReadFile(path)
	if err != nil {
		return nil
	}
	red := []byte(provider.Redact(string(b), token))
	if string(red) != string(b) {
		_ = os.WriteFile(path, red, 0o600)
	}
	if len(red) > maxLogBytes {
		half := maxLogBytes / 2
		marker := fmt.Sprintf("\n\n[... %d bytes omitted by Accord ...]\n\n", len(red)-2*half)
		red = append(append(append([]byte{}, red[:half]...), marker...), red[len(red)-half:]...)
	}
	ref, err := s.o.Runtime.PutArtifact(ctx, userCred, api.PutArtifactRequest{
		Name: attemptID + ".log", MediaType: "text/plain", Content: red,
	})
	if err != nil {
		s.log.Warn("store worker log", "attempt", attemptID, "err", err)
		return nil
	}
	return ref
}
