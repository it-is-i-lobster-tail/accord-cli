package main

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"mime"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"text/tabwriter"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/config"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/launchd"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/mcp"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

func (a *App) cmdVersion(ctx context.Context, args []string) error {
	fmt.Fprintf(a.Stdout, "accord %s\n", a.Version)
	return nil
}

func (a *App) cmdStatus(ctx context.Context, args []string) error {
	fs := a.flags("status")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("status", pos, 0, ""); err != nil {
		return err
	}
	svc, err := a.service()
	if err != nil {
		return err
	}
	st, err := svc.Status(ctx, api.Credential{})
	if err != nil {
		return err
	}
	if a.pretty {
		tw := tabwriter.NewWriter(a.Stdout, 0, 2, 2, ' ', 0)
		fmt.Fprintf(tw, "version\t%s\ninstance\t%s\ndata dir\t%s\nstarted\t%s\nscheduler\t%v\nrunning jobs\t%d\nqueued jobs\t%d\nopen questions\t%d\nlast event\t%d\n",
			st.Version, st.Instance, st.DataDir, st.StartedAt, st.SchedulerOn, st.RunningJobs, st.QueuedJobs, st.OpenQuestions, st.LastEventSeq)
		return tw.Flush()
	}
	return a.out(st)
}

// ---------------------------------------------------------------- objective

// parseCriterion turns "optional:unit:text" into a criterion. Prefixes:
// optional: (not required), unit: / manual: / system: (check level).
func parseCriterion(s string) model.Criterion {
	c := model.Criterion{Required: true, Check: model.CheckSystem}
	for {
		switch {
		case strings.HasPrefix(s, "optional:"):
			c.Required, s = false, s[len("optional:"):]
		case strings.HasPrefix(s, "required:"):
			c.Required, s = true, s[len("required:"):]
		case strings.HasPrefix(s, "unit:"):
			c.Check, s = model.CheckUnit, s[len("unit:"):]
		case strings.HasPrefix(s, "manual:"):
			c.Check, s = model.CheckManual, s[len("manual:"):]
		case strings.HasPrefix(s, "system:"):
			c.Check, s = model.CheckSystem, s[len("system:"):]
		default:
			c.Text = strings.TrimSpace(s)
			return c
		}
	}
}

func (a *App) cmdObjective(ctx context.Context, args []string) error {
	return sub("objective", args, map[string]func([]string) error{
		"create": func(args []string) error {
			fs := a.flags("objective create")
			title := fs.String("title", "", "objective title (required)")
			desc := fs.String("description", "", "what and why")
			repo := fs.String("repo", "", "path of an existing local git repository (required)")
			base := fs.String("base-branch", "", "branch to start from (default: current branch)")
			rid := fs.String("request-id", "", "idempotency key")
			var crits multiFlag
			fs.Var(&crits, "criterion", `acceptance criterion (repeatable); prefix "optional:" for non-required, "unit:"/"manual:" for the check level`)
			pos, err := parse(fs, args)
			if err != nil {
				return err
			}
			if err := need("objective create", pos, 0, ""); err != nil {
				return err
			}
			if *title == "" || *repo == "" || len(crits) == 0 {
				return usagef("objective create: --title, --repo and at least one --criterion are required")
			}
			abs, err := filepath.Abs(*repo)
			if err != nil {
				return err
			}
			in := api.ObjectiveCreate{Title: *title, Description: *desc, RepoPath: abs, BaseBranch: *base}
			for _, c := range crits {
				in.Criteria = append(in.Criteria, parseCriterion(c))
			}
			o, err := a.ops()
			if err != nil {
				return err
			}
			return a.mutated(o.StartObjective(ctx, *rid, in))
		},
		"list": func(args []string) error {
			fs := a.flags("objective list")
			if _, err := parse(fs, args); err != nil {
				return err
			}
			o, err := a.ops()
			if err != nil {
				return err
			}
			objs, err := o.Objectives(ctx)
			if err != nil {
				return err
			}
			if a.pretty {
				tw := tabwriter.NewWriter(a.Stdout, 0, 2, 2, ' ', 0)
				fmt.Fprintln(tw, "ID\tSTATE\tPHASE\tREADINESS\tTITLE")
				for _, ob := range objs {
					fmt.Fprintf(tw, "%s\t%s\t%s\t%s\t%s\n", ob.ID, ob.State, ob.Phase, ob.Readiness, ob.Title)
				}
				return tw.Flush()
			}
			return a.out(objs)
		},
		"show":   func(args []string) error { return a.cmdRecord(ctx, args) },
		"pause":  func(args []string) error { return a.control(ctx, mcp.ActionPause, args) },
		"resume": func(args []string) error { return a.control(ctx, mcp.ActionResume, args) },
		"cancel": func(args []string) error { return a.control(ctx, mcp.ActionCancel, args) },
	})
}

func (a *App) control(ctx context.Context, action string, args []string) error {
	fs := a.flags("objective " + action)
	reason := fs.String("reason", "", "reason")
	rid := fs.String("request-id", "", "idempotency key")
	var rev optInt
	fs.Var(&rev, "expected-rev", "expected objective revision (default: current)")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("objective "+action, pos, 1, "<objective-id>"); err != nil {
		return err
	}
	o, err := a.ops()
	if err != nil {
		return err
	}
	return a.mutated(o.Control(ctx, *rid, pos[0], action, "", *reason, rev.v))
}

func (a *App) cmdRetry(ctx context.Context, args []string) error {
	fs := a.flags("retry")
	obj := fs.String("objective", "", "objective ID (required)")
	rid := fs.String("request-id", "", "idempotency key")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("retry", pos, 1, "<job-id>"); err != nil {
		return err
	}
	if *obj == "" {
		return usagef("retry: --objective is required")
	}
	o, err := a.ops()
	if err != nil {
		return err
	}
	return a.mutated(o.Control(ctx, *rid, *obj, mcp.ActionRetryJob, pos[0], "", nil))
}

// ---------------------------------------------------------------- reads

func (a *App) cmdBoard(ctx context.Context, args []string) error {
	fs := a.flags("board")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if len(pos) < 1 || len(pos) > 2 {
		return usagef("board: usage: board <objective> [overview|design|decisions|work|findings|acceptance]")
	}
	view := api.ViewOverview
	if len(pos) == 2 {
		view = pos[1]
	}
	svc, err := a.service()
	if err != nil {
		return err
	}
	v, err := svc.View(ctx, api.Credential{}, api.ViewRequest{ObjectiveID: pos[0], View: view})
	if err != nil {
		return err
	}
	return a.out(v)
}

func (a *App) cmdSnapshot(ctx context.Context, args []string) error {
	fs := a.flags("snapshot")
	var kinds multiFlag
	fs.Var(&kinds, "kind", "record kind to include (repeatable)")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("snapshot", pos, 1, "<objective>"); err != nil {
		return err
	}
	svc, err := a.service()
	if err != nil {
		return err
	}
	req := api.SnapshotRequest{ObjectiveID: pos[0]}
	for _, k := range kinds {
		req.Kinds = append(req.Kinds, model.Kind(k))
	}
	s, err := svc.Snapshot(ctx, api.Credential{}, req)
	if err != nil {
		return err
	}
	return a.out(s)
}

func (a *App) cmdQuestions(ctx context.Context, args []string) error {
	fs := a.flags("questions")
	all := fs.Bool("all", false, "include answered and withdrawn questions")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if len(pos) > 1 {
		return usagef("questions: usage: questions [objective] [--all]")
	}
	obj := ""
	if len(pos) == 1 {
		obj = pos[0]
	}
	o, err := a.ops()
	if err != nil {
		return err
	}
	qs, err := o.Questions(ctx, obj, *all)
	if err != nil {
		return err
	}
	if a.pretty {
		if len(qs) == 0 {
			fmt.Fprintln(a.Stdout, "no open questions")
			return nil
		}
		for _, q := range qs {
			fmt.Fprintf(a.Stdout, "%s (rev %d, %s) [%s %s]\n  %s\n", q.ID, q.Rev, q.State, q.ObjectiveID, q.ObjectiveTitle, q.Title)
			if q.Context != "" {
				fmt.Fprintf(a.Stdout, "  context: %s\n", q.Context)
			}
			for _, opt := range q.Options {
				fmt.Fprintf(a.Stdout, "  - %s: %s", opt.Key, opt.Label)
				if opt.Consequences != "" {
					fmt.Fprintf(a.Stdout, " (%s)", opt.Consequences)
				}
				fmt.Fprintln(a.Stdout)
			}
			if q.Recommendation != "" {
				fmt.Fprintf(a.Stdout, "  recommended: %s\n", q.Recommendation)
			}
		}
		return nil
	}
	return a.out(qs)
}

func (a *App) cmdRecord(ctx context.Context, args []string) error {
	fs := a.flags("record")
	hist := fs.Bool("history", false, "include all revisions")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("record", pos, 1, "<id>"); err != nil {
		return err
	}
	svc, err := a.service()
	if err != nil {
		return err
	}
	r, err := svc.GetRecord(ctx, api.Credential{}, api.GetRecordRequest{ID: pos[0], History: *hist})
	if err != nil {
		return err
	}
	return a.out(r)
}

func (a *App) cmdActivity(ctx context.Context, args []string) error {
	fs := a.flags("activity")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("activity", pos, 1, "<objective>"); err != nil {
		return err
	}
	svc, err := a.service()
	if err != nil {
		return err
	}
	act, err := svc.Activity(ctx, api.Credential{}, pos[0])
	if err != nil {
		return err
	}
	return a.out(act)
}

func (a *App) cmdEvents(ctx context.Context, args []string) error {
	fs := a.flags("events")
	consumer := fs.String("consumer", "", "cursor name (required)")
	obj := fs.String("objective", "", "objective scope")
	limit := fs.Int("limit", 0, "max events (default 100)")
	var after optInt
	fs.Var(&after, "after", "peek after this seq instead of the cursor")
	ack := fs.Bool("ack", false, "acknowledge the page after printing it")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("events", pos, 0, ""); err != nil {
		return err
	}
	if *consumer == "" {
		return usagef("events: --consumer is required")
	}
	svc, err := a.service()
	if err != nil {
		return err
	}
	req := api.EventsRequest{Consumer: *consumer, ObjectiveID: *obj, Limit: *limit}
	if after.v != nil {
		s := int64(*after.v)
		req.After = &s
	}
	pg, err := svc.Events(ctx, api.Credential{}, req)
	if err != nil {
		return err
	}
	if a.pretty {
		tw := tabwriter.NewWriter(a.Stdout, 0, 2, 2, ' ', 0)
		fmt.Fprintln(tw, "SEQ\tAT\tOBJECTIVE\tTYPE\tRECORD\tACTOR")
		for _, e := range pg.Events {
			rec := e.RecordID
			if rec != "" {
				rec = fmt.Sprintf("%s@%d", rec, e.RecordRev)
			}
			fmt.Fprintf(tw, "%d\t%s\t%s\t%s\t%s\t%s\n", e.Seq, e.At.Format("2006-01-02 15:04:05"), e.ObjectiveID, e.Type, rec, e.Actor)
		}
		tw.Flush()
		fmt.Fprintf(a.Stdout, "cursor=%d next_seq=%d more=%v\n", pg.Cursor, pg.NextSeq, pg.More)
	} else if err := a.out(pg); err != nil {
		return err
	}
	if *ack && len(pg.Events) > 0 {
		r, err := svc.Ack(ctx, api.Credential{}, api.AckRequest{Consumer: *consumer, ObjectiveID: *obj, Seq: pg.NextSeq})
		if err != nil {
			return err
		}
		fmt.Fprintf(a.Stderr, "acknowledged through seq %d (cursor %d)\n", pg.NextSeq, r.Cursor)
	}
	return nil
}

func (a *App) cmdAck(ctx context.Context, args []string) error {
	fs := a.flags("ack")
	consumer := fs.String("consumer", "", "cursor name (required)")
	obj := fs.String("objective", "", "objective scope")
	var seq optInt
	fs.Var(&seq, "seq", "last processed seq (required)")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("ack", pos, 0, ""); err != nil {
		return err
	}
	if *consumer == "" || seq.v == nil {
		return usagef("ack: --consumer and --seq are required")
	}
	svc, err := a.service()
	if err != nil {
		return err
	}
	r, err := svc.Ack(ctx, api.Credential{}, api.AckRequest{Consumer: *consumer, ObjectiveID: *obj, Seq: int64(*seq.v)})
	if err != nil {
		return err
	}
	return a.out(r)
}

// ---------------------------------------------------------------- user decisions

func (a *App) cmdAnswer(ctx context.Context, args []string) error {
	fs := a.flags("answer")
	opt := fs.String("option", "", "chosen option key")
	text := fs.String("text", "", "free-text answer")
	rid := fs.String("request-id", "", "idempotency key")
	var rev optInt
	fs.Var(&rev, "expected-rev", "expected question revision (default: current)")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("answer", pos, 1, "<question-id>"); err != nil {
		return err
	}
	if *opt == "" && *text == "" {
		return usagef("answer: give --option, --text, or both")
	}
	o, err := a.ops()
	if err != nil {
		return err
	}
	return a.mutated(o.AnswerQuestion(ctx, *rid, pos[0], rev.v, model.Answer{OptionKey: *opt, Text: *text}))
}

func (a *App) cmdCriterion(ctx context.Context, args []string) error {
	return sub("criterion", args, map[string]func([]string) error{
		"add": func(args []string) error {
			fs := a.flags("criterion add")
			obj := fs.String("objective", "", "objective ID (required)")
			text := fs.String("text", "", "criterion text (required; or as the positional argument)")
			optional := fs.Bool("optional", false, "not required for readiness")
			check := fs.String("check", model.CheckSystem, "system | unit | manual")
			rid := fs.String("request-id", "", "idempotency key")
			pos, err := parse(fs, args)
			if err != nil {
				return err
			}
			if *text == "" && len(pos) == 1 {
				*text, pos = pos[0], nil
			}
			if err := need("criterion add", pos, 0, ""); err != nil {
				return err
			}
			if *obj == "" || *text == "" {
				return usagef("criterion add: --objective and --text are required")
			}
			o, err := a.ops()
			if err != nil {
				return err
			}
			return a.mutated(o.AddCriterion(ctx, *rid, *obj, model.Criterion{Text: *text, Required: !*optional, Check: *check}))
		},
		"update": func(args []string) error {
			fs := a.flags("criterion update")
			var text, check multiFlag
			fs.Var(&text, "text", "new text")
			fs.Var(&check, "check", "new check level")
			var req optBool
			fs.Var(&req, "required", "true|false")
			var rev optInt
			fs.Var(&rev, "expected-rev", "expected criterion revision (default: current)")
			rid := fs.String("request-id", "", "idempotency key")
			pos, err := parse(fs, args)
			if err != nil {
				return err
			}
			if err := need("criterion update", pos, 1, "<criterion-id>"); err != nil {
				return err
			}
			var p mcp.CriterionPatch
			if len(text) > 0 {
				p.Text = &text[len(text)-1]
			}
			if len(check) > 0 {
				p.Check = &check[len(check)-1]
			}
			p.Required = req.v
			if p.Text == nil && p.Check == nil && p.Required == nil {
				return usagef("criterion update: give --text, --required or --check")
			}
			o, err := a.ops()
			if err != nil {
				return err
			}
			return a.mutated(o.UpdateCriterion(ctx, *rid, pos[0], rev.v, p))
		},
		"remove": func(args []string) error {
			fs := a.flags("criterion remove")
			reason := fs.String("reason", "", "reason")
			rid := fs.String("request-id", "", "idempotency key")
			var rev optInt
			fs.Var(&rev, "expected-rev", "expected criterion revision (default: current)")
			pos, err := parse(fs, args)
			if err != nil {
				return err
			}
			if err := need("criterion remove", pos, 1, "<criterion-id>"); err != nil {
				return err
			}
			o, err := a.ops()
			if err != nil {
				return err
			}
			return a.mutated(o.RemoveCriterion(ctx, *rid, pos[0], rev.v, *reason))
		},
	})
}

func (a *App) cmdDecide(ctx context.Context, args []string) error {
	fs := a.flags("decide")
	rev := fs.Int("rev", 0, "exact revision being judged (required)")
	verdict := fs.String("verdict", "", "approve | challenge (required)")
	rationale := fs.String("rationale", "", "why (required)")
	commit := fs.String("commit", "", "candidate commit (default: the target's current commit)")
	var conds multiFlag
	fs.Var(&conds, "condition", "condition attached to an approval (repeatable)")
	rid := fs.String("request-id", "", "idempotency key")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("decide", pos, 1, "<record-id>"); err != nil {
		return err
	}
	if *rev <= 0 || *verdict == "" || *rationale == "" {
		return usagef("decide: --rev, --verdict and --rationale are required")
	}
	o, err := a.ops()
	if err != nil {
		return err
	}
	return a.mutated(o.Decide(ctx, *rid, mcp.Decision{TargetID: pos[0], TargetRev: *rev, Verdict: *verdict,
		Rationale: *rationale, Conditions: conds, CandidateCommit: *commit}))
}

func (a *App) cmdException(ctx context.Context, args []string) error {
	return sub("exception", args, map[string]func([]string) error{
		"accept": func(args []string) error {
			fs := a.flags("exception accept")
			obj := fs.String("objective", "", "objective ID (required)")
			var crits, finds multiFlag
			fs.Var(&crits, "criterion", "criterion ID accepted as unmet (repeatable)")
			fs.Var(&finds, "finding", "finding ID accepted (repeatable)")
			rationale := fs.String("rationale", "", "why (required)")
			rid := fs.String("request-id", "", "idempotency key")
			pos, err := parse(fs, args)
			if err != nil {
				return err
			}
			if err := need("exception accept", pos, 0, ""); err != nil {
				return err
			}
			if *obj == "" || *rationale == "" || len(crits)+len(finds) == 0 {
				return usagef("exception accept: --objective, --rationale and at least one --criterion or --finding are required")
			}
			o, err := a.ops()
			if err != nil {
				return err
			}
			return a.mutated(o.AcceptException(ctx, *rid, *obj, model.Exception{Criteria: crits, Findings: finds, Rationale: *rationale}))
		},
		"revoke": func(args []string) error {
			fs := a.flags("exception revoke")
			reason := fs.String("reason", "", "reason")
			rid := fs.String("request-id", "", "idempotency key")
			var rev optInt
			fs.Var(&rev, "expected-rev", "expected revision (default: current)")
			pos, err := parse(fs, args)
			if err != nil {
				return err
			}
			if err := need("exception revoke", pos, 1, "<exception-id>"); err != nil {
				return err
			}
			o, err := a.ops()
			if err != nil {
				return err
			}
			return a.mutated(o.RevokeException(ctx, *rid, pos[0], rev.v, *reason))
		},
	})
}

func (a *App) cmdFinding(ctx context.Context, args []string) error {
	byID := func(name string, fn func(mcp.Ops) func(context.Context, string, string, *int, string) (*mcp.Result, error), needReason bool) func([]string) error {
		return func(args []string) error {
			fs := a.flags("finding " + name)
			reason := fs.String("reason", "", "reason")
			rid := fs.String("request-id", "", "idempotency key")
			var rev optInt
			fs.Var(&rev, "expected-rev", "expected finding revision (default: current)")
			pos, err := parse(fs, args)
			if err != nil {
				return err
			}
			if err := need("finding "+name, pos, 1, "<finding-id>"); err != nil {
				return err
			}
			if needReason && *reason == "" {
				return usagef("finding %s: --reason is required", name)
			}
			o, err := a.ops()
			if err != nil {
				return err
			}
			return a.mutated(fn(o)(ctx, *rid, pos[0], rev.v, *reason))
		}
	}
	return sub("finding", args, map[string]func([]string) error{
		"open": func(args []string) error {
			fs := a.flags("finding open")
			obj := fs.String("objective", "", "objective ID (required)")
			title := fs.String("title", "", "summary (required)")
			detail := fs.String("detail", "", "details")
			route := fs.String("route", "", "code | interface | assumption | product (required)")
			sev := fs.String("severity", model.SeverityBlocking, "blocking | non_blocking")
			task := fs.String("task", "", "task ID")
			var crits multiFlag
			fs.Var(&crits, "criterion", "affected criterion ID (repeatable)")
			rid := fs.String("request-id", "", "idempotency key")
			pos, err := parse(fs, args)
			if err != nil {
				return err
			}
			if err := need("finding open", pos, 0, ""); err != nil {
				return err
			}
			if *obj == "" || *title == "" || *route == "" {
				return usagef("finding open: --objective, --title and --route are required")
			}
			o, err := a.ops()
			if err != nil {
				return err
			}
			return a.mutated(o.OpenFinding(ctx, *rid, *obj, api.FindingOpen{Title: *title, Detail: *detail, Route: *route,
				Severity: *sev, Criteria: crits, TaskID: *task}))
		},
		"dismiss": byID("dismiss", func(o mcp.Ops) func(context.Context, string, string, *int, string) (*mcp.Result, error) {
			return o.DismissFinding
		}, true),
		"resolve": byID("resolve", func(o mcp.Ops) func(context.Context, string, string, *int, string) (*mcp.Result, error) {
			return o.ResolveFinding
		}, false),
	})
}

func (a *App) cmdReport(ctx context.Context, args []string) error {
	fs := a.flags("report")
	file := fs.String("file", "", "report JSON file, or - for stdin (required)")
	rid := fs.String("request-id", "", "request ID (overrides the file's)")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("report", pos, 0, ""); err != nil {
		return err
	}
	if *file == "" {
		return usagef("report: --file is required")
	}
	var b []byte
	if *file == "-" {
		b, err = io.ReadAll(a.Stdin)
	} else {
		b, err = os.ReadFile(*file)
	}
	if err != nil {
		return err
	}
	var req api.ReportRequest
	if err := json.Unmarshal(b, &req); err != nil {
		return usagef("report: invalid JSON: %v", err)
	}
	if *rid != "" {
		req.RequestID = *rid
	}
	o, err := a.ops()
	if err != nil {
		return err
	}
	return a.mutated(o.Report(ctx, req))
}

// ---------------------------------------------------------------- artifacts, backup

func (a *App) cmdArtifact(ctx context.Context, args []string) error {
	return sub("artifact", args, map[string]func([]string) error{
		"get": func(args []string) error {
			fs := a.flags("artifact get")
			outFile := fs.String("o", "", "write to FILE instead of stdout")
			pos, err := parse(fs, args)
			if err != nil {
				return err
			}
			if err := need("artifact get", pos, 1, "<sha256>"); err != nil {
				return err
			}
			svc, err := a.service()
			if err != nil {
				return err
			}
			b, err := svc.GetArtifact(ctx, api.Credential{}, pos[0])
			if err != nil {
				return err
			}
			if *outFile == "" || *outFile == "-" {
				_, err = a.Stdout.Write(b)
				return err
			}
			return os.WriteFile(*outFile, b, 0o600)
		},
		"put": func(args []string) error {
			fs := a.flags("artifact put")
			name := fs.String("name", "", "artifact name (default: file base name)")
			mt := fs.String("media-type", "", "media type (default: detected)")
			pos, err := parse(fs, args)
			if err != nil {
				return err
			}
			if err := need("artifact put", pos, 1, "<file>"); err != nil {
				return err
			}
			b, err := os.ReadFile(pos[0])
			if err != nil {
				return err
			}
			if *name == "" {
				*name = filepath.Base(pos[0])
			}
			if *mt == "" {
				if *mt = mime.TypeByExtension(filepath.Ext(pos[0])); *mt == "" {
					*mt = http.DetectContentType(b)
				}
			}
			svc, err := a.service()
			if err != nil {
				return err
			}
			ref, err := svc.PutArtifact(ctx, api.Credential{}, api.PutArtifactRequest{Name: *name, MediaType: *mt, Content: b})
			if err != nil {
				return err
			}
			return a.out(ref)
		},
	})
}

func (a *App) cmdBackup(ctx context.Context, args []string) error {
	fs := a.flags("backup")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("backup", pos, 1, "<dir>"); err != nil {
		return err
	}
	dir, err := filepath.Abs(pos[0])
	if err != nil {
		return err
	}
	svc, err := a.service()
	if err != nil {
		return err
	}
	r, err := svc.Backup(ctx, api.Credential{}, dir)
	if err != nil {
		return err
	}
	return a.out(r)
}

// ---------------------------------------------------------------- mcp

func (a *App) cmdMCP(ctx context.Context, args []string) error {
	fs := a.flags("mcp")
	addr := fs.String("http", "", "serve Streamable HTTP on this loopback address (e.g. 127.0.0.1:7337) instead of stdio")
	token := fs.String("token", "", "bearer token required for HTTP (default $ACCORD_MCP_TOKEN)")
	var origins, hosts multiFlag
	fs.Var(&origins, "allow-origin", "extra allowed Origin, e.g. https://claude.ai (repeatable)")
	fs.Var(&hosts, "allow-host", "extra allowed Host header, e.g. a tunnel hostname (repeatable)")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if err := need("mcp", pos, 0, ""); err != nil {
		return err
	}
	// Connect lazily so the app can start before accordd; tool calls report
	// "unavailable" until the service is up.
	svc := &lazyService{connect: func() (api.Service, error) { return a.Connect(a.socketPath()) }}
	s := mcp.NewServer(svc, a.Version)
	s.Logf = func(f string, args ...any) { fmt.Fprintf(a.Stderr, "accord mcp: "+f+"\n", args...) }
	if *addr == "" {
		return s.ServeStdio(ctx, a.Stdin, a.Stdout)
	}
	if *token == "" {
		*token = os.Getenv("ACCORD_MCP_TOKEN")
	}
	ln, err := mcp.ListenLoopback(*addr)
	if err != nil {
		return err
	}
	auth := "no token (loopback only)"
	if *token != "" {
		auth = "bearer token required"
	}
	fmt.Fprintf(a.Stderr, "accord mcp: serving http://%s/mcp (%s)\n", ln.Addr(), auth)
	return s.ServeHTTP(ctx, ln, mcp.HTTPOptions{Token: *token, AllowedOrigins: origins, AllowedHosts: hosts})
}

// ---------------------------------------------------------------- service (launchd)

func (a *App) cmdService(ctx context.Context, args []string) error {
	common := func(name string, args []string) (string, string, error) {
		fs := a.flags("service " + name)
		label := fs.String("label", launchd.DefaultLabel, "LaunchAgent label")
		bin := fs.String("accordd", "", "path to the accordd binary (default: next to accord, else $PATH)")
		pos, err := parse(fs, args)
		if err != nil {
			return "", "", err
		}
		if err := need("service "+name, pos, 0, ""); err != nil {
			return "", "", err
		}
		return *label, *bin, nil
	}
	return sub("service", args, map[string]func([]string) error{
		"plist": func(args []string) error {
			label, bin, err := common("plist", args)
			if err != nil {
				return err
			}
			if bin, err = findAccordd(bin); err != nil {
				return err
			}
			_, err = a.Stdout.Write(launchd.Plist(label, bin, a.dataDir()))
			return err
		},
		"install": func(args []string) error {
			label, bin, err := common("install", args)
			if err != nil {
				return err
			}
			if bin, err = findAccordd(bin); err != nil {
				return err
			}
			p, err := launchd.Install(label, bin, a.dataDir())
			if err != nil {
				return err
			}
			fmt.Fprintf(a.Stdout, "installed %s (%s); logs in %s\n", label, p, launchd.LogDir(a.dataDir()))
			return nil
		},
		"uninstall": func(args []string) error {
			label, _, err := common("uninstall", args)
			if err != nil {
				return err
			}
			if err := launchd.Uninstall(label); err != nil {
				return err
			}
			fmt.Fprintf(a.Stdout, "uninstalled %s\n", label)
			return nil
		},
		"status": func(args []string) error {
			label, _, err := common("status", args)
			if err != nil {
				return err
			}
			out, err := launchd.Status(label)
			if out != "" {
				fmt.Fprintln(a.Stdout, out)
			}
			return err
		},
	})
}

func findAccordd(bin string) (string, error) {
	if bin != "" {
		return filepath.Abs(bin)
	}
	if exe, err := os.Executable(); err == nil {
		if exe, err = filepath.EvalSymlinks(exe); err == nil {
			cand := filepath.Join(filepath.Dir(exe), "accordd")
			if st, err := os.Stat(cand); err == nil && !st.IsDir() {
				return cand, nil
			}
		}
	}
	p, err := exec.LookPath("accordd")
	if err != nil {
		return "", fmt.Errorf("cannot find the accordd binary next to accord or on $PATH; pass --accordd PATH")
	}
	return filepath.Abs(p)
}

// ---------------------------------------------------------------- config

func (a *App) cmdConfig(ctx context.Context, args []string) error {
	noArgs := func(name string, args []string) error {
		fs := a.flags("config " + name)
		pos, err := parse(fs, args)
		if err != nil {
			return err
		}
		return need("config "+name, pos, 0, "")
	}
	return sub("config", args, map[string]func([]string) error{
		"path": func(args []string) error {
			if err := noArgs("path", args); err != nil {
				return err
			}
			fmt.Fprintf(a.Stdout, "data dir: %s\nconfig:   %s\nsocket:   %s\n", a.dataDir(), config.Path(a.dataDir()), a.socketPath())
			return nil
		},
		"show": func(args []string) error {
			if err := noArgs("show", args); err != nil {
				return err
			}
			cfg, err := config.Load(a.dataDir())
			if err != nil {
				return err
			}
			b, err := json.MarshalIndent(cfg, "", "  ")
			if err != nil {
				return err
			}
			_, err = fmt.Fprintf(a.Stdout, "%s\n", b)
			return err
		},
		"validate": func(args []string) error {
			if err := noArgs("validate", args); err != nil {
				return err
			}
			cfg, err := config.Load(a.dataDir())
			if err != nil {
				return err
			}
			if err := config.Validate(cfg); err != nil {
				return err
			}
			fmt.Fprintf(a.Stdout, "%s: ok\n", config.Path(a.dataDir()))
			return nil
		},
	})
}
