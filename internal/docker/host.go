package docker

import (
	"context"

	"github.com/llozanos81/vttctl/internal/execx"
)

// HostLabel marks the short-lived containers that run commands on the host.
const HostLabel = "io.vttctl.host"

// SocketGroup is the group that owns the Docker socket.
func SocketGroup() int { return int(socketGID(Socket())) }

// hostArgs runs argv in the host's namespaces. Docker access is already
// root on the host; this uses it for the few actions that need the host
// itself (systemd units, reboot), from the CLI and from /admin jobs alike.
// The container is privileged and shares the host's PID namespace, so
// nsenter can enter PID 1's mount, UTS, IPC, network and PID namespaces;
// argv then runs with the host's own programs.
func hostArgs(argv []string) []string {
	return append([]string{
		"run", "--rm", "--privileged", "--pid=host", "--network=none",
		"--label", HostLabel + "=1",
		BusyboxImage,
		"nsenter", "-t", "1", "-m", "-u", "-i", "-n", "-p", "--",
	}, argv...)
}

// HostRun runs argv on the host, streaming its output.
func (c *Client) HostRun(ctx context.Context, argv ...string) error {
	return c.Runner.Run(ctx, execx.Cmd{Name: "docker", Args: hostArgs(argv), Stdout: c.Stdout, Stderr: c.Stderr})
}

// HostOutput runs argv on the host and returns its output.
func (c *Client) HostOutput(ctx context.Context, argv ...string) ([]byte, error) {
	return c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: hostArgs(argv)})
}
