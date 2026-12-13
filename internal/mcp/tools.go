package mcp

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"unicode/utf8"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

type tool struct {
	Name        string
	Title       string
	Description string
	Schema      map[string]any
	ReadOnly    bool
	Destructive bool
	Idempotent  bool
	handler     func(ctx context.Context, args json.RawMessage) (any, error)
}

func (s *Server) listTools(version string) []map[string]any {
	s.init()
	out := make([]map[string]any, 0, len(s.tools))
	for _, t := range s.tools {
		e := map[string]any{"name": t.Name, "description": t.Description, "inputSchema": t.Schema}
		if version >= Version20250326 {
			ann := map[string]any{"title": t.Title, "readOnlyHint": t.ReadOnly, "openWorldHint": false}
			if !t.ReadOnly {
				ann["destructiveHint"] = t.Destructive
				ann["idempotentHint"] = t.Idempotent
			}
			e["annotations"] = ann
		}
		if version >= Version20250618 {
			e["title"] = t.Title
		}
		out = append(out, e)
	}
	return out
}

// ToolNames returns the names of all tools, in listing order.
func (s *Server) ToolNames() []string {
	s.init()
	var out []string
	for _, t := range s.tools {
		out = append(out, t.Name)
	}
	return out
}

type callParams struct {
	Name      string          `json:"name"`
	Arguments json.RawMessage `json:"arguments"`
}

// argError marks invalid tool arguments.
type argError struct{ msg string }

func (e *argError) Error() string { return e.msg }

func badArgs(f string, a ...any) error { return &argError{fmt.Sprintf(f, a...)} }

func (s *Server) callTool(ctx context.Context, ss *session, m *message) *message {
	var p callParams
	if err := json.Unmarshal(m.Params, &p); err != nil {
		return errorResponse(m.ID, codeInvalidParams, "invalid tools/call params: "+err.Error())
	}
	t, ok := s.byName[p.Name]
	if !ok {
		return errorResponse(m.ID, codeInvalidParams, "unknown tool: "+p.Name)
	}
	res, err := t.handler(ctx, p.Arguments)
	return resultResponse(m.ID, toolResult(ss.protocolVersion(), res, err))
}

// toolResult renders a handler outcome as a CallToolResult.
func toolResult(version string, res any, err error) map[string]any {
	if err != nil {
		body := errorBody(res, err)
		return map[string]any{
			"content": []map[string]any{{"type": "text", "text": string(mustMarshal(body))}},
			"isError": true,
		}
	}
	b, merr := json.Marshal(res)
	if merr != nil {
		return toolResult(version, nil, merr)
	}
	if t := bytes.TrimSpace(b); len(t) == 0 || t[0] != '{' {
		b = mustMarshal(map[string]json.RawMessage{"result": b})
	}
	out := map[string]any{"content": []map[string]any{{"type": "text", "text": string(b)}}}
	if version >= Version20250618 {
		out["structuredContent"] = json.RawMessage(b)
	}
	return out
}

func errorBody(res any, err error) map[string]any {
	body := map[string]any{}
	if r, ok := res.(*Result); ok && r != nil && r.RequestID != "" {
		body["request_id"] = r.RequestID
	}
	var ae *api.Error
	var ar *argError
	switch {
	case errors.As(err, &ar):
		body["error"] = map[string]any{"code": "invalid_arguments", "message": ar.msg}
		body["hint"] = "Fix the arguments and call the tool again."
		delete(body, "request_id")
	case errors.As(err, &ae):
		e := map[string]any{"code": ae.Code, "message": ae.Message}
		if len(ae.Details) > 0 {
			e["details"] = ae.Details
		}
		body["error"] = e
		body["hint"] = hintFor(ae.Code)
	default:
		body["error"] = map[string]any{"code": "unavailable", "message": err.Error()}
		body["hint"] = "Accord could not be reached or the call failed in transport (is accordd running? `accord service install` or run `accordd`). It is safe to retry the identical call with the SAME request_id."
	}
	return body
}

func hintFor(code string) string {
	switch code {
	case api.CodeConflict:
		return "The record changed since it was read. Re-read it (accord_record or accord_board), check with the user whether the change affects their intent, then retry with a NEW request_id (and the new revision if you pass expected_rev or target_rev)."
	case api.CodeRequestIDReuse:
		return "This request_id was already used for a different change. Retry with a NEW request_id (or omit it to have one generated)."
	case api.CodeGate:
		return "The workflow does not allow this change in the objective's current phase/state. Check accord_board view \"overview\" and explain the situation to the user."
	case api.CodeNotFound:
		return "No such record or objective. List objectives with accord_list_objectives and find IDs with accord_board."
	case api.CodeForbidden, api.CodeUnauthorized:
		return "This identity may not perform that operation."
	case api.CodeInvalid:
		return "The request was rejected as invalid; fix it and retry with a NEW request_id."
	default:
		return "Accord reported an internal error; the change was not applied. You may retry with the same request_id."
	}
}

// bind decodes tool arguments into v (empty/null arguments decode as {}).
func bind(args json.RawMessage, v any) error {
	if t := bytes.TrimSpace(args); len(t) == 0 || string(t) == "null" {
		args = json.RawMessage("{}")
	}
	if err := json.Unmarshal(args, v); err != nil {
		return badArgs("invalid arguments: %v", err)
	}
	return nil
}

func required(pairs ...string) error {
	var missing []string
	for i := 0; i+1 < len(pairs); i += 2 {
		if strings.TrimSpace(pairs[i+1]) == "" {
			missing = append(missing, pairs[i])
		}
	}
	if len(missing) > 0 {
		return badArgs("missing required argument(s): %s", strings.Join(missing, ", "))
	}
	return nil
}

// ---------------------------------------------------------------- schema helpers

type props = map[string]any

func object(p props, req ...string) map[string]any {
	s := map[string]any{"type": "object", "properties": p}
	if len(req) > 0 {
		s["required"] = req
	}
	return s
}

func str(desc string) map[string]any { return map[string]any{"type": "string", "description": desc} }

func enum(desc string, vals ...string) map[string]any {
	return map[string]any{"type": "string", "description": desc, "enum": vals}
}

func integer(desc string, min int) map[string]any {
	return map[string]any{"type": "integer", "description": desc, "minimum": min}
}

func boolean(desc string) map[string]any {
	return map[string]any{"type": "boolean", "description": desc}
}

func array(desc string, items map[string]any) map[string]any {
	return map[string]any{"type": "array", "description": desc, "items": items}
}

func withMutation(p props, expectedRev bool) props {
	p["request_id"] = str("Idempotency key for this change. Omit to have one generated (it is returned). Reuse the same value only to retry the identical call after a timeout/transport error; use a new one for any new or modified change.")
	if expectedRev {
		p["expected_rev"] = integer("Revision of the record this change was based on. Omit to pin the current revision at call time. A mismatch is rejected as a conflict.", 1)
	}
	return p
}

// mutationArgs are common mutation arguments (decoded by bindFlex, which
// matches snake_case keys to Go field names).
type mutationArgs struct {
	RequestID   string
	ExpectedRev *int
}

func criterionSchema() map[string]any {
	return object(props{
		"text":     str("What must be true when the objective is done, stated so it can be checked."),
		"required": boolean("Whether the criterion must be satisfied for readiness (default true)."),
		"check":    enum("How it is verified: system (end-to-end, default), unit, or manual.", model.CheckSystem, model.CheckUnit, model.CheckManual),
	}, "text")
}

type criterionArg struct {
	Text     string `json:"text"`
	Required *bool  `json:"required"`
	Check    string `json:"check"`
}

func (c criterionArg) model() model.Criterion {
	req := true
	if c.Required != nil {
		req = *c.Required
	}
	return model.Criterion{Text: c.Text, Required: req, Check: c.Check}
}

var viewNames = []string{api.ViewOverview, api.ViewDesign, api.ViewDecisions, api.ViewWork, api.ViewFindings, api.ViewAcceptance}

// ---------------------------------------------------------------- tools

func (s *Server) buildTools() []*tool {
	o := s.ops()
	svc, cred := s.Service, s.Cred
	return []*tool{
		{
			Name: "accord_status", Title: "Accord service status", ReadOnly: true,
			Description: "Report Accord service health: version, data directory, whether the scheduler is running, running/queued job counts, open questions and the newest event sequence. Use it to check that Accord is up before other calls.",
			Schema:      object(props{}),
			handler: func(ctx context.Context, _ json.RawMessage) (any, error) {
				return svc.Status(ctx, cred)
			},
		},
		{
			Name: "accord_list_objectives", Title: "List objectives", ReadOnly: true,
			Description: "List every objective with its state (active, waiting_input, blocked, paused, failed, completed, cancelled), phase (research → design → planning → implementation → integration → verification → done), readiness and repository. Start here to find objective IDs.",
			Schema:      object(props{}),
			handler: func(ctx context.Context, _ json.RawMessage) (any, error) {
				objs, err := o.Objectives(ctx)
				if err != nil {
					return nil, err
				}
				return map[string]any{"objectives": objs}, nil
			},
		},
		{
			Name: "accord_start_objective", Title: "Start an objective",
			Description: "Start a new objective: Accord's agents research, design (architect + independent challenger), plan, implement with independent review, integrate and verify it against the acceptance criteria in the given local Git repository. Confirm the title, repository path and criteria with the user first. Criteria should be concrete and checkable; at least one is required. Returns the new objective_id.",
			Schema: object(withMutation(props{
				"title":       str("Short title of the objective."),
				"description": str("What the user wants and why, with any constraints or context the agents need."),
				"repo_path":   str("Absolute path of an existing local Git repository on the user's machine."),
				"base_branch": str("Branch to start from (default: the repository's current branch)."),
				"criteria":    array("Acceptance criteria.", criterionSchema()),
			}, false), "title", "description", "repo_path", "criteria"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					mutationArgs
					Title, Description, RepoPath, BaseBranch string
					Criteria                                 []criterionArg
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("title", a.Title, "repo_path", a.RepoPath); err != nil {
					return nil, err
				}
				if len(a.Criteria) == 0 {
					return nil, badArgs("criteria must list at least one acceptance criterion")
				}
				in := api.ObjectiveCreate{Title: a.Title, Description: a.Description, RepoPath: a.RepoPath, BaseBranch: a.BaseBranch}
				for _, c := range a.Criteria {
					in.Criteria = append(in.Criteria, c.model())
				}
				res, err := o.StartObjective(ctx, a.RequestID, in)
				if err != nil {
					return res, err
				}
				return map[string]any{"request_id": res.RequestID, "objective_id": res.Receipt.ObjectiveID, "receipt": res.Receipt}, nil
			},
		},
		{
			Name: "accord_board", Title: "View the board", ReadOnly: true,
			Description: "Render one view of an objective's board as JSON. Views: overview (state, phase, readiness, open questions, what is happening now), design (research brief, design sections and the current baseline), decisions (approvals and challenges bound to exact revisions), work (plan and tasks with their review state), findings (problems found and where they were routed), acceptance (per-criterion status and evidence; the authority on whether the objective is done). Records include id and rev — pass those to accord_decide and other tools.",
			Schema: object(props{
				"objective_id": str("Objective ID (obj_...)."),
				"view":         enum("Which view (default overview).", viewNames...),
			}, "objective_id"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct{ ObjectiveID, View string }
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("objective_id", a.ObjectiveID); err != nil {
					return nil, err
				}
				if a.View == "" {
					a.View = api.ViewOverview
				}
				if !contains(viewNames, a.View) {
					return nil, badArgs("view must be one of %s", strings.Join(viewNames, ", "))
				}
				v, err := svc.View(ctx, cred, api.ViewRequest{ObjectiveID: a.ObjectiveID, View: a.View})
				if err != nil {
					return nil, err
				}
				return json.RawMessage(v), nil
			},
		},
		{
			Name: "accord_snapshot", Title: "Snapshot records", ReadOnly: true,
			Description: "Return the raw records of an objective (optionally only some kinds: objective, criterion, brief, section, baseline, plan, approval, task, finding, evidence, question, candidate, exception) plus assignments, jobs and the matching event cursor. Prefer accord_board for a readable summary; use this when you need exact record data.",
			Schema: object(props{
				"objective_id": str("Objective ID."),
				"kinds":        array("Record kinds to include (default all).", map[string]any{"type": "string"}),
			}, "objective_id"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					ObjectiveID string
					Kinds       []model.Kind
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("objective_id", a.ObjectiveID); err != nil {
					return nil, err
				}
				return svc.Snapshot(ctx, cred, api.SnapshotRequest{ObjectiveID: a.ObjectiveID, Kinds: a.Kinds})
			},
		},
		{
			Name: "accord_questions", Title: "Open questions", ReadOnly: true,
			Description: "List questions the agents or the coordinator are waiting on the user to answer — for one objective, or across all active objectives when objective_id is omitted. Each has options with consequences and a recommendation. Present them to the user and answer with accord_answer_question; dependent work waits until then.",
			Schema: object(props{
				"objective_id":   str("Limit to one objective (optional)."),
				"include_closed": boolean("Also include answered and withdrawn questions (default false)."),
			}),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					ObjectiveID   string
					IncludeClosed bool
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				qs, err := o.Questions(ctx, a.ObjectiveID, a.IncludeClosed)
				if err != nil {
					return nil, err
				}
				return map[string]any{"questions": qs}, nil
			},
		},
		{
			Name: "accord_answer_question", Title: "Answer a question", Idempotent: true,
			Description: "Answer an open question on the user's behalf with the option the user chose (option_key) and/or free text. Only answer with the user's actual decision; if they have not decided, show them the options and recommendation first.",
			Schema: object(withMutation(props{
				"question_id": str("Question ID (q_...)."),
				"option_key":  str("Key of the chosen option."),
				"text":        str("Free-text answer or extra guidance for the agents."),
			}, true), "question_id"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					mutationArgs
					QuestionID, OptionKey, Text string
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("question_id", a.QuestionID); err != nil {
					return nil, err
				}
				if a.OptionKey == "" && strings.TrimSpace(a.Text) == "" {
					return nil, badArgs("give option_key, text, or both")
				}
				return o.AnswerQuestion(ctx, a.RequestID, a.QuestionID, a.ExpectedRev, model.Answer{OptionKey: a.OptionKey, Text: a.Text})
			},
		},
		{
			Name: "accord_add_criterion", Title: "Add an acceptance criterion", Idempotent: true,
			Description: "Add an acceptance criterion to an objective. Adding criteria after design has started reopens the design (the baseline pins criteria), so confirm with the user.",
			Schema: object(withMutation(props{
				"objective_id": str("Objective ID."),
				"text":         str("What must be true, stated so it can be checked."),
				"required":     boolean("Must be satisfied for readiness (default true)."),
				"check":        enum("Verification level (default system).", model.CheckSystem, model.CheckUnit, model.CheckManual),
			}, false), "objective_id", "text"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					mutationArgs
					ObjectiveID string
					criterionArg
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("objective_id", a.ObjectiveID, "text", a.Text); err != nil {
					return nil, err
				}
				return o.AddCriterion(ctx, a.RequestID, a.ObjectiveID, a.criterionArg.model())
			},
		},
		{
			Name: "accord_update_criterion", Title: "Update an acceptance criterion", Idempotent: true,
			Description: "Change an acceptance criterion's text, required flag or check level; omitted fields keep their current value. This creates a new revision: existing evidence for it becomes stale and the design baseline is reopened.",
			Schema: object(withMutation(props{
				"criterion_id": str("Criterion ID (crit_...)."),
				"text":         str("New text."),
				"required":     boolean("New required flag."),
				"check":        enum("New verification level.", model.CheckSystem, model.CheckUnit, model.CheckManual),
			}, true), "criterion_id"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					mutationArgs
					CriterionID string
					Text        *string
					Required    *bool
					Check       *string
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("criterion_id", a.CriterionID); err != nil {
					return nil, err
				}
				if a.Text == nil && a.Required == nil && a.Check == nil {
					return nil, badArgs("give at least one of text, required, check")
				}
				return o.UpdateCriterion(ctx, a.RequestID, a.CriterionID, a.ExpectedRev, CriterionPatch{Text: a.Text, Required: a.Required, Check: a.Check})
			},
		},
		{
			Name: "accord_remove_criterion", Title: "Remove an acceptance criterion", Destructive: true, Idempotent: true,
			Description: "Remove an acceptance criterion (only the user can). The design baseline is reopened. Confirm with the user first.",
			Schema: object(withMutation(props{
				"criterion_id": str("Criterion ID."),
				"reason":       str("Why it is removed (kept in history)."),
			}, true), "criterion_id"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					mutationArgs
					CriterionID, Reason string
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("criterion_id", a.CriterionID); err != nil {
					return nil, err
				}
				return o.RemoveCriterion(ctx, a.RequestID, a.CriterionID, a.ExpectedRev, a.Reason)
			},
		},
		{
			Name: "accord_decide", Title: "Approve or challenge", Idempotent: true,
			Description: "Record the user's approval or challenge of an exact revision of a design baseline, plan, task candidate or integrated candidate. target_rev must be the revision the user actually reviewed (from accord_board/accord_record); if the target has changed since, the decision is rejected as a conflict so it never applies to content the user did not see. A challenge needs a rationale the agents can act on. Only record the user's own decision.",
			Schema: object(withMutation(props{
				"target_id":        str("ID of the baseline (base_...), plan (plan_...), task (task_...) or candidate (cand_...)."),
				"target_rev":       integer("Exact revision being judged.", 1),
				"verdict":          enum("approve or challenge.", model.VerdictApprove, model.VerdictChallenge),
				"rationale":        str("Why; for a challenge, what must change."),
				"conditions":       array("Conditions attached to an approval.", map[string]any{"type": "string"}),
				"candidate_commit": str("Commit being judged (tasks/candidates; default: the target's current commit at target_rev)."),
			}, false), "target_id", "target_rev", "verdict", "rationale"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					mutationArgs
					TargetID        string
					TargetRev       int
					Verdict         string
					Rationale       string
					Conditions      []string
					CandidateCommit string
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("target_id", a.TargetID, "verdict", a.Verdict, "rationale", a.Rationale); err != nil {
					return nil, err
				}
				if a.TargetRev <= 0 {
					return nil, badArgs("target_rev is required (the exact revision being judged)")
				}
				return o.Decide(ctx, a.RequestID, Decision{TargetID: a.TargetID, TargetRev: a.TargetRev, Verdict: a.Verdict,
					Rationale: a.Rationale, Conditions: a.Conditions, CandidateCommit: a.CandidateCommit})
			},
		},
		{
			Name: "accord_accept_exception", Title: "Accept named gaps", Idempotent: true,
			Description: "Record the user's explicit acceptance of specific unmet criteria and/or open findings, letting the objective complete as ready_with_accepted_exceptions. It never turns a failing check into a pass; it names the gap as accepted. Only do this when the user explicitly accepts these exact items.",
			Schema: object(withMutation(props{
				"objective_id": str("Objective ID."),
				"criteria":     array("Criterion IDs accepted as unmet.", map[string]any{"type": "string"}),
				"findings":     array("Finding IDs accepted.", map[string]any{"type": "string"}),
				"rationale":    str("The user's reason for accepting these gaps."),
			}, false), "objective_id", "rationale"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					mutationArgs
					ObjectiveID        string
					Criteria, Findings []string
					Rationale          string
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("objective_id", a.ObjectiveID, "rationale", a.Rationale); err != nil {
					return nil, err
				}
				if len(a.Criteria) == 0 && len(a.Findings) == 0 {
					return nil, badArgs("name at least one criterion or finding")
				}
				return o.AcceptException(ctx, a.RequestID, a.ObjectiveID, model.Exception{Criteria: a.Criteria, Findings: a.Findings, Rationale: a.Rationale})
			},
		},
		{
			Name: "accord_report_finding", Title: "Report a finding", Idempotent: true,
			Description: "Report a problem the user found. route sends it to the earliest affected stage: code (a bug → corrective task), interface (design problem → design reopens), assumption (wrong premise → research again), product (ambiguity → a question to the user).",
			Schema: object(withMutation(props{
				"objective_id": str("Objective ID."),
				"title":        str("One-line summary."),
				"detail":       str("What is wrong, how to reproduce, what was expected."),
				"route":        enum("Earliest affected stage.", model.RouteCode, model.RouteInterface, model.RouteAssumption, model.RouteProduct),
				"severity":     enum("blocking (prevents readiness, default) or non_blocking.", model.SeverityBlocking, model.SeverityNonBlocking),
				"criteria":     array("Criterion IDs affected.", map[string]any{"type": "string"}),
				"task_id":      str("Task the finding concerns, if any."),
			}, false), "objective_id", "title", "detail", "route"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					mutationArgs
					ObjectiveID, Title, Detail, Route, Severity, TaskID string
					Criteria                                            []string
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("objective_id", a.ObjectiveID, "title", a.Title, "route", a.Route); err != nil {
					return nil, err
				}
				return o.OpenFinding(ctx, a.RequestID, a.ObjectiveID, api.FindingOpen{Title: a.Title, Detail: a.Detail, Route: a.Route,
					Severity: a.Severity, Criteria: a.Criteria, TaskID: a.TaskID})
			},
		},
		{
			Name: "accord_dismiss_finding", Title: "Dismiss a finding", Destructive: true, Idempotent: true,
			Description: "Dismiss a finding the user judges invalid or irrelevant (only the user can). Its corrective work stops counting toward readiness. Confirm with the user.",
			Schema: object(withMutation(props{
				"finding_id": str("Finding ID (find_...)."),
				"reason":     str("Why it is dismissed."),
			}, true), "finding_id", "reason"),
			handler: s.findingHandler(o.DismissFinding, true),
		},
		{
			Name: "accord_resolve_finding", Title: "Resolve a finding", Idempotent: true,
			Description: "Mark a finding resolved by the user's judgement (for example, fixed outside Accord). Normally Accord resolves findings itself once corrective work is verified.",
			Schema: object(withMutation(props{
				"finding_id": str("Finding ID."),
				"reason":     str("How it was resolved."),
			}, true), "finding_id"),
			handler: s.findingHandler(o.ResolveFinding, false),
		},
		{
			Name: "accord_control", Title: "Pause, resume, cancel or retry", Destructive: true, Idempotent: true,
			Description: "Control execution: pause an objective (running work stops being scheduled), resume it, cancel it (permanent), or retry_job to re-queue a failed or escalated job (job_id from accord_activity). Cancelling cannot be undone — confirm with the user.",
			Schema: object(withMutation(props{
				"objective_id": str("Objective ID."),
				"action":       enum("What to do.", ActionPause, ActionResume, ActionCancel, ActionRetryJob),
				"job_id":       str("Job ID for retry_job."),
				"reason":       str("Reason (pause/cancel)."),
			}, true), "objective_id", "action"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					mutationArgs
					ObjectiveID, Action, JobID, Reason string
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("objective_id", a.ObjectiveID, "action", a.Action); err != nil {
					return nil, err
				}
				if a.Action == ActionRetryJob && a.JobID == "" {
					return nil, badArgs("job_id is required for retry_job")
				}
				return o.Control(ctx, a.RequestID, a.ObjectiveID, a.Action, a.JobID, a.Reason, a.ExpectedRev)
			},
		},
		{
			Name: "accord_events", Title: "Read events", ReadOnly: true,
			Description: "Read the ordered event log after a named consumer's cursor (or after an explicit seq), in pages. Reading never moves the cursor and never schedules work: after you have processed the events (e.g. told the user), call accord_ack with next_seq to advance the cursor explicitly; unacknowledged events are returned again next time. Use one stable consumer name per app/purpose (e.g. \"claude-app\"); a consumer's objective scope is fixed when first used.",
			Schema: object(props{
				"consumer":     str("Cursor name, e.g. \"claude-app\"."),
				"objective_id": str("Limit to one objective (fixed when the cursor is first created)."),
				"after":        integer("Peek after this seq instead of the cursor.", 0),
				"limit":        integer("Max events (default 100, max 500).", 1),
			}, "consumer"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					Consumer, ObjectiveID string
					After                 *int64
					Limit                 int
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("consumer", a.Consumer); err != nil {
					return nil, err
				}
				return svc.Events(ctx, cred, api.EventsRequest{Consumer: a.Consumer, ObjectiveID: a.ObjectiveID, After: a.After, Limit: a.Limit})
			},
		},
		{
			Name: "accord_ack", Title: "Acknowledge events", Idempotent: true,
			Description: "Advance a consumer's event cursor to seq after the events up to seq were processed. Cursors never move backwards or past the newest event, so repeating an ack is harmless.",
			Schema: object(props{
				"consumer":     str("Cursor name used with accord_events."),
				"seq":          integer("Last processed event seq (next_seq from accord_events).", 0),
				"objective_id": str("Objective scope of the consumer, if any."),
			}, "consumer", "seq"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					Consumer, ObjectiveID string
					Seq                   *int64
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("consumer", a.Consumer); err != nil {
					return nil, err
				}
				if a.Seq == nil {
					return nil, badArgs("missing required argument(s): seq")
				}
				return svc.Ack(ctx, cred, api.AckRequest{Consumer: a.Consumer, ObjectiveID: a.ObjectiveID, Seq: *a.Seq})
			},
		},
		{
			Name: "accord_record", Title: "Get a record", ReadOnly: true,
			Description: "Fetch one record (any kind) by ID with its current revision, state and data; with history=true also every immutable past revision (who changed what, with which request).",
			Schema: object(props{
				"id":      str("Record ID."),
				"history": boolean("Include all revisions (default false)."),
			}, "id"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					ID      string
					History bool
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("id", a.ID); err != nil {
					return nil, err
				}
				return svc.GetRecord(ctx, cred, api.GetRecordRequest{ID: a.ID, History: a.History})
			},
		},
		{
			Name: "accord_activity", Title: "Agent activity", ReadOnly: true,
			Description: "List an objective's agent assignments (persona, provider, model, cost), jobs (kind, state, attempts, errors) and attempts. Use it to see who is working on what, what failed, and to find job IDs for retry.",
			Schema:      object(props{"objective_id": str("Objective ID.")}, "objective_id"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct{ ObjectiveID string }
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("objective_id", a.ObjectiveID); err != nil {
					return nil, err
				}
				return svc.Activity(ctx, cred, a.ObjectiveID)
			},
		},
		{
			Name: "accord_evidence", Title: "Fetch an artifact", ReadOnly: true,
			Description: "Fetch a stored artifact (verification evidence, build or worker log) by its sha256 from an evidence or candidate record. UTF-8 text up to max_bytes is returned inline; larger or binary content returns its size, detected type and a short text preview.",
			Schema: object(props{
				"sha256":    str("Artifact sha256 (64 hex chars)."),
				"max_bytes": integer("Inline text limit (default 65536, max 1048576).", 1),
			}, "sha256"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var a struct {
					SHA256   string
					MaxBytes int
				}
				if err := bindFlex(args, &a); err != nil {
					return nil, err
				}
				if err := required("sha256", a.SHA256); err != nil {
					return nil, err
				}
				b, err := svc.GetArtifact(ctx, cred, strings.ToLower(strings.TrimSpace(a.SHA256)))
				if err != nil {
					return nil, err
				}
				return describeArtifact(a.SHA256, b, a.MaxBytes), nil
			},
		},
		{
			Name: "accord_report", Title: "Submit a raw report",
			Description: "Low-level: submit a raw Accord report (request_id, objective_id, expected revisions, typed changes such as objective.update, exception.revoke, or approval.submit). Prefer the typed tools; use this only for operations they do not cover. Each change is {op, id?, expected_rev?, data}.",
			Schema: object(withMutation(props{
				"objective_id": str("Objective ID (empty only for objective.create)."),
				"expected":     map[string]any{"type": "object", "description": "Record ID → revision the report was computed against.", "additionalProperties": map[string]any{"type": "integer"}},
				"changes": array("Typed changes.", object(props{
					"op":           str("Operation, e.g. objective.update."),
					"id":           str("Target record ID (empty for creations)."),
					"expected_rev": integer("Expected current revision of the target.", 1),
					"data":         map[string]any{"type": "object", "description": "Operation payload."},
				}, "op")),
				"note": str("Free-text summary kept in history."),
			}, false), "changes"),
			handler: func(ctx context.Context, args json.RawMessage) (any, error) {
				var req api.ReportRequest
				if err := bind(args, &req); err != nil {
					return nil, err
				}
				if len(req.Changes) == 0 {
					return nil, badArgs("changes must contain at least one change")
				}
				return o.Report(ctx, req)
			},
		},
	}
}

func (s *Server) findingHandler(fn func(ctx context.Context, rid, id string, rev *int, reason string) (*Result, error), needReason bool) func(context.Context, json.RawMessage) (any, error) {
	return func(ctx context.Context, args json.RawMessage) (any, error) {
		var a struct {
			mutationArgs
			FindingID, Reason string
		}
		if err := bindFlex(args, &a); err != nil {
			return nil, err
		}
		if err := required("finding_id", a.FindingID); err != nil {
			return nil, err
		}
		if needReason && strings.TrimSpace(a.Reason) == "" {
			return nil, badArgs("missing required argument(s): reason")
		}
		return fn(ctx, a.RequestID, a.FindingID, a.ExpectedRev, a.Reason)
	}
}

func contains(list []string, v string) bool {
	for _, s := range list {
		if s == v {
			return true
		}
	}
	return false
}

func describeArtifact(sha string, b []byte, max int) map[string]any {
	if max <= 0 {
		max = 64 << 10
	}
	if max > 1<<20 {
		max = 1 << 20
	}
	out := map[string]any{"sha256": sha, "size": len(b), "media_type": http.DetectContentType(b)}
	if utf8.Valid(b) && len(b) <= max {
		out["text"] = string(b)
		return out
	}
	const preview = 2048
	head := trimToRune(b, preview)
	if utf8.Valid(head) && !bytes.ContainsRune(head, 0) {
		out["preview"] = string(head)
		out["truncated"] = true
		out["note"] = fmt.Sprintf("Text artifact of %d bytes exceeds the inline limit of %d bytes; showing the first %d bytes. The user can save it with `accord artifact get %s -o FILE`.", len(b), max, len(head), sha)
	} else {
		out["binary"] = true
		out["note"] = fmt.Sprintf("Binary artifact (%d bytes); not shown inline. The user can save it with `accord artifact get %s -o FILE`.", len(b), sha)
	}
	return out
}

// trimToRune returns at most n bytes of b without splitting a UTF-8 rune.
func trimToRune(b []byte, n int) []byte {
	if len(b) <= n {
		return b
	}
	b = b[:n]
	for i := 0; i < utf8.UTFMax && len(b) > 0; i++ {
		if r, size := utf8.DecodeLastRune(b); r != utf8.RuneError || size > 1 {
			break
		}
		b = b[:len(b)-1]
	}
	return b
}

// bindFlex decodes snake_case tool arguments into a struct whose fields use
// Go names (TargetID ↔ target_id) via a key-normalizing pass, so handler
// arg structs don't need json tags.
func bindFlex(args json.RawMessage, v any) error {
	if t := bytes.TrimSpace(args); len(t) == 0 || string(t) == "null" {
		return nil
	}
	var m map[string]json.RawMessage
	if err := json.Unmarshal(args, &m); err != nil {
		return badArgs("arguments must be a JSON object: %v", err)
	}
	norm := make(map[string]json.RawMessage, len(m))
	for k, val := range m {
		norm[strings.ReplaceAll(k, "_", "")] = val
	}
	b, _ := json.Marshal(norm)
	if err := json.Unmarshal(b, v); err != nil {
		var te *json.UnmarshalTypeError
		if errors.As(err, &te) {
			return badArgs("argument %s has the wrong type (expected %s)", snake(te.Field), te.Type)
		}
		return badArgs("invalid arguments: %v", err)
	}
	return nil
}

// snake converts a Go field path ("TargetRev", "Criteria.Text") to the
// snake_case argument name ("target_rev", "criteria.text").
func snake(s string) string {
	var b strings.Builder
	rs := []rune(s)
	for i, r := range rs {
		up := r >= 'A' && r <= 'Z'
		if up && i > 0 && rs[i-1] != '.' {
			prevLower := rs[i-1] >= 'a' && rs[i-1] <= 'z'
			nextLower := i+1 < len(rs) && rs[i+1] >= 'a' && rs[i+1] <= 'z'
			prevUpper := rs[i-1] >= 'A' && rs[i-1] <= 'Z'
			if prevLower || (prevUpper && nextLower) {
				b.WriteByte('_')
			}
		}
		if up {
			r += 'a' - 'A'
		}
		b.WriteRune(r)
	}
	return b.String()
}
