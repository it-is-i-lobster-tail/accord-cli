package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"sort"
	"strconv"
	"strings"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/config"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/mcp"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/rpc"
)

// Exit codes.
const (
	exitOK         = 0
	exitError      = 1 // api or runtime error
	exitUsage      = 2
	exitNotRunning = 3
)

// App is the CLI; all I/O goes through its fields so tests can drive it.
type App struct {
	Stdin          io.Reader
	Stdout, Stderr io.Writer
	Version        string
	// Connect returns the service for a socket path (default: rpc.Dial).
	Connect func(socket string) (api.Service, error)

	home, socket string
	pretty       bool
	svc          api.Service
}

// NewApp returns an App wired to the real socket client.
func NewApp(stdin io.Reader, stdout, stderr io.Writer) *App {
	return &App{Stdin: stdin, Stdout: stdout, Stderr: stderr, Version: "dev",
		Connect: func(socket string) (api.Service, error) { return rpc.Dial(socket) }}
}

type usageError struct{ msg string }

func (e *usageError) Error() string { return e.msg }

func usagef(f string, a ...any) error { return &usageError{fmt.Sprintf(f, a...)} }

type notRunningError struct{ err error }

func (e *notRunningError) Error() string { return e.err.Error() }

// mutationError carries the request ID of a failed mutation.
type mutationError struct {
	requestID string
	err       error
}

func (e *mutationError) Error() string { return e.err.Error() }
func (e *mutationError) Unwrap() error { return e.err }

type command struct {
	name    string
	summary string
	run     func(a *App, ctx context.Context, args []string) error
}

func commands() []command {
	return []command{
		{"status", "service health", (*App).cmdStatus},
		{"objective", "create | list | show | pause | resume | cancel", (*App).cmdObjective},
		{"board", "<objective> [overview|design|decisions|work|findings|acceptance]", (*App).cmdBoard},
		{"snapshot", "<objective> [--kind K]...: raw records", (*App).cmdSnapshot},
		{"questions", "[objective] [--all]: open questions", (*App).cmdQuestions},
		{"answer", "<question-id> [--option K] [--text T]", (*App).cmdAnswer},
		{"criterion", "add | update | remove", (*App).cmdCriterion},
		{"decide", "<record-id> --rev N --verdict approve|challenge --rationale R", (*App).cmdDecide},
		{"exception", "accept | revoke", (*App).cmdException},
		{"finding", "open | dismiss | resolve", (*App).cmdFinding},
		{"events", "--consumer NAME [--objective O] [--limit N] [--after S] [--ack]", (*App).cmdEvents},
		{"ack", "--consumer NAME --seq S [--objective O]", (*App).cmdAck},
		{"record", "<id> [--history]", (*App).cmdRecord},
		{"activity", "<objective>: assignments, jobs, attempts", (*App).cmdActivity},
		{"artifact", "get <sha256> [-o FILE] | put <file>", (*App).cmdArtifact},
		{"retry", "<job-id> --objective O", (*App).cmdRetry},
		{"report", "--file report.json|-: submit a raw report", (*App).cmdReport},
		{"backup", "<dir>", (*App).cmdBackup},
		{"mcp", "[--http 127.0.0.1:PORT --token T]: MCP server (stdio by default)", (*App).cmdMCP},
		{"service", "install | uninstall | status | plist (launchd, macOS)", (*App).cmdService},
		{"config", "show | path | validate", (*App).cmdConfig},
		{"version", "print the client version", (*App).cmdVersion},
	}
}

func (a *App) usage(w io.Writer) {
	fmt.Fprintf(w, "usage: accord [--home DIR] [--socket PATH] [--pretty] <command> [args]\n\ncommands:\n")
	for _, c := range commands() {
		fmt.Fprintf(w, "  %-10s %s\n", c.name, c.summary)
	}
	fmt.Fprintf(w, "\nMutating commands accept --request-id (generated and printed when absent).\nOutput is JSON; --pretty indents it or renders a table where available.\n")
}

// Run executes args and returns the process exit code.
func (a *App) Run(ctx context.Context, args []string) int {
	fs := flag.NewFlagSet("accord", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	a.globalFlags(fs)
	if err := fs.Parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			a.usage(a.Stdout)
			return exitOK
		}
		fmt.Fprintf(a.Stderr, "accord: %v\n", err)
		a.usage(a.Stderr)
		return exitUsage
	}
	rest := fs.Args()
	if len(rest) == 0 {
		a.usage(a.Stderr)
		return exitUsage
	}
	name := rest[0]
	if name == "help" {
		a.usage(a.Stdout)
		return exitOK
	}
	for _, c := range commands() {
		if c.name == name {
			return a.finish(c.run(a, ctx, rest[1:]))
		}
	}
	fmt.Fprintf(a.Stderr, "accord: unknown command %q\n", name)
	a.usage(a.Stderr)
	return exitUsage
}

func (a *App) finish(err error) int {
	if err == nil {
		return exitOK
	}
	if errors.Is(err, flag.ErrHelp) {
		return exitOK
	}
	var ue *usageError
	if errors.As(err, &ue) {
		fmt.Fprintf(a.Stderr, "accord: %s\n", ue.msg)
		return exitUsage
	}
	var nr *notRunningError
	if errors.As(err, &nr) {
		where := ""
		var re *rpc.NotRunningError
		if errors.As(nr.err, &re) {
			where = " (no service on " + re.Path + ")"
		}
		fmt.Fprintf(a.Stderr, "accord: accordd is not running%s\nStart it with `accord service install` (macOS) or run `accordd`.\n", where)
		return exitNotRunning
	}
	var me *mutationError
	if errors.As(err, &me) && me.requestID != "" {
		defer fmt.Fprintf(a.Stderr, "request_id: %s\n", me.requestID)
	}
	var ae *api.Error
	if errors.As(err, &ae) {
		fmt.Fprintf(a.Stderr, "accord: %s: %s\n", ae.Code, ae.Message)
		if len(ae.Details) > 0 {
			fmt.Fprintf(a.Stderr, "details: %s\n", ae.Details)
		}
		switch ae.Code {
		case api.CodeConflict:
			fmt.Fprintln(a.Stderr, "hint: the record changed; re-read it and retry with a new --request-id")
		case api.CodeRequestIDReuse:
			fmt.Fprintln(a.Stderr, "hint: that request id was used for a different change; use a new --request-id")
		}
		return exitError
	}
	fmt.Fprintf(a.Stderr, "accord: %v\n", err)
	return exitError
}

func (a *App) globalFlags(fs *flag.FlagSet) {
	fs.StringVar(&a.home, "home", a.home, "data directory (default $ACCORD_HOME or the platform default)")
	fs.StringVar(&a.socket, "socket", a.socket, "service socket path")
	fs.BoolVar(&a.pretty, "pretty", a.pretty, "indent JSON / render tables")
}

// flags returns a subcommand FlagSet that also accepts the global flags.
func (a *App) flags(name string) *flag.FlagSet {
	fs := flag.NewFlagSet("accord "+name, flag.ContinueOnError)
	fs.SetOutput(a.Stderr)
	a.globalFlags(fs)
	return fs
}

// parse parses flags interleaved with positional arguments.
func parse(fs *flag.FlagSet, args []string) ([]string, error) {
	var pos []string
	for {
		if err := fs.Parse(args); err != nil {
			if errors.Is(err, flag.ErrHelp) {
				return nil, err
			}
			return nil, usagef("%v", err)
		}
		args = fs.Args()
		if len(args) == 0 {
			return pos, nil
		}
		pos = append(pos, args[0])
		args = args[1:]
	}
}

func (a *App) dataDir() string {
	if a.home != "" {
		return a.home
	}
	return config.DataDir()
}

func (a *App) socketPath() string {
	if a.socket != "" {
		return a.socket
	}
	return config.ClientSocketPath(a.dataDir())
}

func (a *App) service() (api.Service, error) {
	if a.svc != nil {
		return a.svc, nil
	}
	svc, err := a.Connect(a.socketPath())
	if err != nil {
		if rpc.IsNotRunning(err) {
			return nil, &notRunningError{err}
		}
		return nil, err
	}
	a.svc = svc
	return svc, nil
}

func (a *App) ops() (mcp.Ops, error) {
	svc, err := a.service()
	if err != nil {
		return mcp.Ops{}, err
	}
	return mcp.Ops{Service: svc}, nil
}

// out writes v as JSON (indented with --pretty).
func (a *App) out(v any) error {
	var b []byte
	var err error
	if raw, ok := v.(json.RawMessage); ok && !a.pretty {
		b = raw
	} else if a.pretty {
		b, err = json.MarshalIndent(v, "", "  ")
	} else {
		b, err = json.Marshal(v)
	}
	if err != nil {
		return err
	}
	_, err = fmt.Fprintf(a.Stdout, "%s\n", b)
	return err
}

// mutated prints a mutation result or wraps its error with the request ID.
func (a *App) mutated(res *mcp.Result, err error) error {
	if err != nil {
		rid := ""
		if res != nil {
			rid = res.RequestID
		}
		return &mutationError{requestID: rid, err: err}
	}
	return a.out(res)
}

// ---- flag helpers

type multiFlag []string

func (m *multiFlag) String() string     { return strings.Join(*m, ",") }
func (m *multiFlag) Set(s string) error { *m = append(*m, s); return nil }

type optBool struct{ v *bool }

func (o *optBool) String() string {
	if o.v == nil {
		return ""
	}
	return strconv.FormatBool(*o.v)
}
func (o *optBool) Set(s string) error {
	b, err := strconv.ParseBool(s)
	if err != nil {
		return err
	}
	o.v = &b
	return nil
}

type optInt struct{ v *int }

func (o *optInt) String() string {
	if o.v == nil {
		return ""
	}
	return strconv.Itoa(*o.v)
}
func (o *optInt) Set(s string) error {
	n, err := strconv.Atoi(s)
	if err != nil {
		return err
	}
	o.v = &n
	return nil
}

func need(name string, pos []string, n int, what string) error {
	if len(pos) < n {
		return usagef("%s: missing %s", name, what)
	}
	if len(pos) > n {
		return usagef("%s: unexpected arguments %v", name, pos[n:])
	}
	return nil
}

func sub(name string, args []string, choices map[string]func([]string) error) error {
	if len(args) == 0 {
		keys := make([]string, 0, len(choices))
		for k := range choices {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		return usagef("%s: expected one of %s", name, strings.Join(keys, ", "))
	}
	fn, ok := choices[args[0]]
	if !ok {
		return usagef("%s: unknown subcommand %q", name, args[0])
	}
	return fn(args[1:])
}
