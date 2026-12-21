// Package execx runs external programs (mainly the docker CLI) behind an
// interface so that commands can be tested without Docker.
package execx

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strings"
	"time"
)

// Cmd describes one program invocation. Arguments are passed as argv; no
// shell is involved.
type Cmd struct {
	Name string
	Args []string
	// Env holds extra KEY=VALUE pairs appended to the current environment.
	Env    []string
	Stdin  io.Reader
	Stdout io.Writer
	Stderr io.Writer
}

// String returns the command line, for logs and test assertions.
func (c Cmd) String() string {
	return strings.Join(append([]string{c.Name}, c.Args...), " ")
}

// Runner executes commands.
type Runner interface {
	// Run executes the command, streaming through the Cmd's readers and
	// writers.
	Run(ctx context.Context, c Cmd) error
	// Output executes the command and returns its standard output. On
	// failure the error includes the command's standard error.
	Output(ctx context.Context, c Cmd) ([]byte, error)
	// LookPath reports where an executable is found in PATH.
	LookPath(name string) (string, error)
}

// OS is the Runner backed by os/exec.
type OS struct{}

func (OS) command(ctx context.Context, c Cmd) *exec.Cmd {
	cmd := exec.CommandContext(ctx, c.Name, c.Args...)
	cmd.Env = append(os.Environ(), c.Env...)
	cmd.Stdin = c.Stdin
	cmd.Stdout = c.Stdout
	cmd.Stderr = c.Stderr
	// On cancellation, interrupt first so the docker CLI can stop the
	// container it is attached to; kill only if it does not exit.
	cmd.Cancel = func() error { return cmd.Process.Signal(os.Interrupt) }
	cmd.WaitDelay = 15 * time.Second
	return cmd
}

// Run implements Runner.
func (o OS) Run(ctx context.Context, c Cmd) error {
	if err := o.command(ctx, c).Run(); err != nil {
		return fmt.Errorf("%s: %w", c.String(), err)
	}
	return nil
}

// Output implements Runner.
func (o OS) Output(ctx context.Context, c Cmd) ([]byte, error) {
	var stdout, stderr bytes.Buffer
	c.Stdout = &stdout
	if c.Stderr == nil {
		c.Stderr = &stderr
	}
	if err := o.command(ctx, c).Run(); err != nil {
		if msg := strings.TrimSpace(stderr.String()); msg != "" {
			return stdout.Bytes(), fmt.Errorf("%s: %w: %s", c.String(), err, msg)
		}
		return stdout.Bytes(), fmt.Errorf("%s: %w", c.String(), err)
	}
	return stdout.Bytes(), nil
}

// LookPath implements Runner.
func (OS) LookPath(name string) (string, error) { return exec.LookPath(name) }

// Traced wraps a Runner and reports every command line before running it.
// It is used for --debug. Environment values are never reported.
type Traced struct {
	Runner
	Log func(line string)
}

// Run implements Runner.
func (t Traced) Run(ctx context.Context, c Cmd) error {
	t.Log(c.String())
	return t.Runner.Run(ctx, c)
}

// Output implements Runner.
func (t Traced) Output(ctx context.Context, c Cmd) ([]byte, error) {
	t.Log(c.String())
	return t.Runner.Output(ctx, c)
}
