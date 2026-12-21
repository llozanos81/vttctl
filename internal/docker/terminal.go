package docker

import (
	"bufio"
	"context"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/llozanos81/vttctl/internal/execx"
)

// TerminalLabel marks the containers of /admin terminal sessions.
const TerminalLabel = "io.vttctl.terminal"

func terminalName(id string) string { return "vttctl-term-" + id }

// Terminals runs interactive vttctl commands (wizard, attach, monitor,
// logs -f) in containers with a TTY for the /admin terminal. Their output
// is never logged by Docker (log driver none) and the containers remove
// themselves when the command ends.
type Terminals struct {
	C *Client
	// Socket is the Docker Engine socket inside this process's container
	// (default /var/run/docker.sock).
	Socket string
}

func (t Terminals) socket() string {
	if t.Socket != "" {
		return t.Socket
	}
	return "/var/run/docker.sock"
}

// Create creates (without starting) the session's container running
// `vttctl --home <home> <args...>` with a TTY and an open stdin.
func (t Terminals) Create(ctx context.Context, id, action string, args []string) error {
	home := t.C.Paths.Home
	sock := Socket()
	gid := strconv.FormatUint(uint64(socketGID(sock)), 10)
	flags := []string{
		"create", "--rm", "-t", "-i", "--name", terminalName(id),
		"--label", TerminalLabel + "=" + id,
		"--label", JobActionLabel + "=" + action,
		// The session's keystrokes and screen are not kept.
		"--log-driver", "none",
		"--network", "host",
		"--user", strconv.Itoa(os.Getuid()) + ":" + strconv.Itoa(os.Getgid()),
		"--group-add", gid,
		"-e", "DOCKER_CONFIG=/tmp/.docker",
		"-e", "VTTCTL_DOCKER_SOCKET=" + sock,
		"-e", "VTTCTL_DOCKER_GID=" + gid,
		"-e", "TERM=xterm-256color",
		"-v", sock + ":/var/run/docker.sock",
		"-v", home + ":" + home,
		"-v", "/etc/os-release:/run/host-os-release:ro",
		"-e", "VTTCTL_HOST_OS_RELEASE=/run/host-os-release",
		"--entrypoint", home + "/bin/vttctl",
		AgentImage,
		"--home", home,
	}
	if _, err := t.C.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: append(flags, args...)}); err != nil {
		return fmt.Errorf("create terminal: %w", err)
	}
	return nil
}

// Start starts a created session container.
func (t Terminals) Start(ctx context.Context, id string) error {
	_, err := t.C.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"start", terminalName(id)}})
	return err
}

// Remove kills and removes a session container.
func (t Terminals) Remove(ctx context.Context, id string) error {
	_, err := t.C.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"rm", "-f", terminalName(id)}})
	return err
}

// RemoveAll removes every session container, e.g. left behind by an
// agent that restarted.
func (t Terminals) RemoveAll(ctx context.Context) error {
	out, err := t.C.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"ps", "-aq", "--filter", "label=" + TerminalLabel}})
	if err != nil {
		return err
	}
	for _, id := range splitLines(string(out)) {
		if _, err := t.C.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"rm", "-f", id}}); err != nil {
			return err
		}
	}
	return nil
}

func splitLines(s string) []string {
	var out []string
	for _, l := range strings.Split(s, "\n") {
		if l = strings.TrimSpace(l); l != "" {
			out = append(out, l)
		}
	}
	return out
}

// engine sends one request to the Docker Engine API on the socket.
func (t Terminals) engine(ctx context.Context, method, path string) (*http.Response, error) {
	client := &http.Client{Transport: &http.Transport{
		DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
			var d net.Dialer
			return d.DialContext(ctx, "unix", t.socket())
		},
	}, Timeout: 10 * time.Second}
	req, err := http.NewRequestWithContext(ctx, method, "http://docker"+path, nil)
	if err != nil {
		return nil, err
	}
	return client.Do(req)
}

// Resize sets the session's terminal size.
func (t Terminals) Resize(ctx context.Context, id string, cols, rows int) error {
	q := url.Values{"w": {strconv.Itoa(cols)}, "h": {strconv.Itoa(rows)}}
	resp, err := t.engine(ctx, http.MethodPost, "/containers/"+terminalName(id)+"/resize?"+q.Encode())
	if err != nil {
		return err
	}
	_ = resp.Body.Close()
	if resp.StatusCode/100 != 2 {
		return fmt.Errorf("resize: %s", resp.Status)
	}
	return nil
}

type hijacked struct {
	net.Conn
	r io.Reader
}

func (h hijacked) Read(p []byte) (int, error) { return h.r.Read(p) }

// Attach connects to the session container's TTY (stdin and output) with
// the Engine API's attach endpoint, which upgrades the HTTP connection to
// a raw stream. Attach before Start so no output is missed.
func (t Terminals) Attach(ctx context.Context, id string) (io.ReadWriteCloser, error) {
	var d net.Dialer
	conn, err := d.DialContext(ctx, "unix", t.socket())
	if err != nil {
		return nil, err
	}
	path := "/containers/" + terminalName(id) + "/attach?stream=1&stdin=1&stdout=1&stderr=1"
	req := "POST " + path + " HTTP/1.1\r\nHost: docker\r\nContent-Type: text/plain\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n"
	if _, err := io.WriteString(conn, req); err != nil {
		_ = conn.Close()
		return nil, err
	}
	br := bufio.NewReader(conn)
	resp, err := http.ReadResponse(br, nil)
	if err != nil {
		_ = conn.Close()
		return nil, fmt.Errorf("attach: %w", err)
	}
	if resp.StatusCode != http.StatusSwitchingProtocols && resp.StatusCode != http.StatusOK {
		_ = conn.Close()
		return nil, fmt.Errorf("attach: %s", resp.Status)
	}
	return hijacked{Conn: conn, r: br}, nil
}
