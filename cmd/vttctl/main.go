// Command vttctl installs and operates FoundryVTT with Docker.
package main

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/signal"
	"syscall"

	"github.com/llozanos81/vttctl/internal/cli"
	"github.com/llozanos81/vttctl/internal/prompt"
)

// version is set at build time with -ldflags "-X main.version=v1.2.3".
var version = "dev"

func main() {
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM, syscall.SIGHUP)
	defer stop()
	app := cli.NewApp(version)
	err := cli.NewRootCmd(app).ExecuteContext(ctx)
	app.Close()
	if err == nil {
		return
	}
	switch {
	case errors.Is(err, prompt.ErrCancelled):
		fmt.Fprintln(os.Stderr, "Cancelled.")
	case errors.Is(err, context.Canceled):
		fmt.Fprintln(os.Stderr, "Interrupted.")
	case app.Log != nil:
		app.Log.Errorf("%v", err)
	default:
		fmt.Fprintf(os.Stderr, "Error: %v\n", err)
	}
	os.Exit(1)
}
