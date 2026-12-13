// Command accordd is the persistent Accord service: it owns the workspace
// database and artifact store, runs the coordinator and scheduler, and serves
// the tool contract on an owner-only Unix socket. On macOS it is supervised
// by a user launchd agent (see `accord service install`).
package main

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"flag"
	"fmt"
	"log/slog"
	"os"
	"os/signal"
	"path/filepath"
	"syscall"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/config"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/coord"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/rpc"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/sched"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// Version is set at build time with -ldflags "-X main.Version=...".
var Version = "0.1.0-dev"

func main() {
	if err := run(os.Args[1:]); err != nil {
		fmt.Fprintln(os.Stderr, "accordd:", err)
		os.Exit(1)
	}
}

func run(args []string) error {
	fs := flag.NewFlagSet("accordd", flag.ContinueOnError)
	home := fs.String("home", "", "data directory (default: $ACCORD_HOME or the platform default)")
	socket := fs.String("socket", "", "Unix socket path (default: derived from the data directory)")
	noSched := fs.Bool("no-scheduler", false, "serve the workspace but do not run background workers")
	tick := fs.Duration("tick", 2*time.Second, "scheduler tick interval")
	verbose := fs.Bool("v", false, "debug logging")
	showVersion := fs.Bool("version", false, "print version and exit")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *showVersion {
		fmt.Println(Version)
		return nil
	}

	level := slog.LevelInfo
	if *verbose {
		level = slog.LevelDebug
	}
	log := slog.New(slog.NewTextHandler(os.Stderr, &slog.HandlerOptions{Level: level}))

	dataDir := *home
	if dataDir == "" {
		dataDir = config.DataDir()
	}
	if err := os.MkdirAll(dataDir, 0o700); err != nil {
		return fmt.Errorf("create data dir: %w", err)
	}
	for _, d := range []string{"logs", "worktrees", "backups"} {
		if err := os.MkdirAll(filepath.Join(dataDir, d), 0o700); err != nil {
			return err
		}
	}

	// One service per workspace, whatever socket it is asked to serve: hold
	// an exclusive lock on the data directory for the life of the process.
	lock, err := os.OpenFile(filepath.Join(dataDir, "accord.lock"), os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return err
	}
	defer lock.Close()
	if err := syscall.Flock(int(lock.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		return fmt.Errorf("another accordd is already serving %s", dataDir)
	}

	cfg, err := config.Load(dataDir)
	if err != nil {
		return fmt.Errorf("config: %w", err)
	}
	if err := config.Validate(cfg); err != nil {
		return fmt.Errorf("config: %w", err)
	}

	// Take the socket before touching the database, so a second instance
	// never opens the workspace.
	sockPath := *socket
	if sockPath == "" {
		sockPath = config.SocketPath(dataDir)
	}
	srv := &rpc.Server{Logf: func(format string, a ...any) { log.Debug(fmt.Sprintf(format, a...)) }}
	if err := srv.Listen(sockPath); err != nil {
		if errors.Is(err, rpc.ErrAlreadyRunning) {
			return fmt.Errorf("another accordd is already serving %s", sockPath)
		}
		return fmt.Errorf("listen: %w", err)
	}
	defer srv.Close()
	if err := config.WriteSocketPathFile(dataDir, sockPath); err != nil {
		return err
	}

	db, err := store.Open(dataDir)
	if err != nil {
		return fmt.Errorf("open workspace: %w", err)
	}
	defer db.Close()

	instance := newInstanceID()
	var scheduler *sched.Scheduler
	co, err := coord.New(coord.Options{
		DB:       db,
		Config:   cfg,
		Version:  Version,
		Instance: instance,
		Logger:   log,
		OnCommit: func(string) {
			if scheduler != nil {
				scheduler.Wake()
			}
		},
	})
	if err != nil {
		return fmt.Errorf("coordinator: %w", err)
	}
	srv.Service = co

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	errc := make(chan error, 2)
	if !*noSched {
		scheduler = sched.New(sched.Options{
			Runtime: co, DataDir: dataDir, Instance: instance, Tick: *tick, Logger: log,
		})
		co.SetSchedulerInfo(func() (bool, int) { return true, scheduler.Running() })
		go func() { errc <- scheduler.Run(ctx) }()
	} else {
		co.SetSchedulerInfo(func() (bool, int) { return false, 0 })
	}
	go func() { errc <- srv.Serve(ctx) }()

	log.Info("accordd started", "version", Version, "instance", instance, "data", dataDir, "socket", sockPath, "scheduler", !*noSched)

	var runErr error
	select {
	case <-ctx.Done():
	case runErr = <-errc:
		stop()
	}
	// Stop accepting requests, then let the scheduler wind down. Attempts
	// still running are left as-is in the database and reconciled at the
	// next start.
	shutCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	srv.Shutdown(shutCtx)
	if scheduler != nil {
		done := make(chan struct{})
		go func() { scheduler.Wait(); close(done) }()
		select {
		case <-done:
		case <-shutCtx.Done():
		}
	}
	log.Info("accordd stopped")
	if runErr != nil && !errors.Is(runErr, context.Canceled) {
		return runErr
	}
	return nil
}

func newInstanceID() string {
	b := make([]byte, 8)
	if _, err := rand.Read(b); err != nil {
		return fmt.Sprintf("inst_%d", time.Now().UnixNano())
	}
	return "inst_" + hex.EncodeToString(b)
}
