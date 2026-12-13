// Command accord is Accord's small internal client: subcommands map 1:1 to
// api.Service over the accordd Unix socket, plus `accord mcp` (the MCP
// wrapper), `accord service` (launchd) and `accord config`.
package main

import (
	"context"
	"os"
	"os/signal"
	"syscall"
)

// version is set at build time with -ldflags "-X main.version=...".
var version = "dev"

func main() {
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	app := NewApp(os.Stdin, os.Stdout, os.Stderr)
	app.Version = version
	os.Exit(app.Run(ctx, os.Args[1:]))
}
