// Package docker wraps the docker CLI and the Compose v2 plugin. Every call
// passes arguments as argv, never through a shell.
package docker

import (
	"context"
	"encoding/base64"
	"fmt"
	"io"
	"os"
	"sort"
	"strconv"
	"strings"
	"syscall"

	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/execx"
)

// Names that are part of the compatibility contract.
const (
	ProdProject   = "foundryvtt_prod"
	DevProject    = "foundryvtt_dev"
	Volume        = "foundryvtt_UserData"
	DevVolume     = DevProject + "_UserData"
	Network       = "frontend"
	ImageRepo     = "foundryvtt"
	BusyboxImage  = "busybox:1.37"
	AppService    = "app"
	WebService    = "web"
	ContainerHome = "/home/foundry"
)

// Image returns the image reference for a FoundryVTT version.
func Image(version string) string { return ImageRepo + ":" + version }

// Client runs docker commands for one vttctl home.
type Client struct {
	Runner execx.Runner
	Paths  config.Paths
	Cfg    config.Config
	Stdin  io.Reader
	Stdout io.Writer
	Stderr io.Writer
}

// Vars is the base64 VARS value decoded by the container entrypoint.
func Vars(c config.Config) string {
	raw := fmt.Sprintf("FQDN=%s\nPROXY_PORT=%d\nUPNP=false\n", c.FQDN(), c.PublicProdPort)
	return base64.StdEncoding.EncodeToString([]byte(raw))
}

// ComposeEnv is the environment the Compose files interpolate.
func (c *Client) ComposeEnv() []string {
	sock, profiles := Socket(), ""
	if c.Cfg.WebAdmin {
		profiles = AgentProfile
	}
	return []string{
		"VARS=" + Vars(c.Cfg),
		"TAG=" + c.Cfg.DefaultVer,
		"FQDN=" + c.Cfg.FQDN(),
		"NGINX_PROD_PORT=" + strconv.Itoa(c.Cfg.NginxProdPort),
		"NGINX_DEV_PORT=" + strconv.Itoa(c.Cfg.NginxDevPort),
		"FOUNDRY_UID=" + strconv.Itoa(c.Cfg.FoundryUID),
		"FOUNDRY_GID=" + strconv.Itoa(c.Cfg.FoundryGID),
		"VTTCTL_HOME=" + c.Paths.Home,
		"VTTCTL_UID=" + strconv.Itoa(os.Getuid()),
		"VTTCTL_GID=" + strconv.Itoa(os.Getgid()),
		"DOCKER_SOCKET=" + sock,
		"DOCKER_GID=" + strconv.FormatUint(uint64(socketGID(sock)), 10),
		"COMPOSE_PROFILES=" + profiles,
	}
}

// AgentProfile is the Compose profile of the backups web agent.
const AgentProfile = "agent"

// AgentService is the Compose service of the backups web agent.
const AgentService = "agent"

// Socket returns the Docker socket path for the agent to mount.
func Socket() string {
	// Inside the agent and job containers the socket is mounted at
	// /var/run/docker.sock, but mounts must name the host path.
	if s := os.Getenv("VTTCTL_DOCKER_SOCKET"); s != "" {
		return s
	}
	if h := os.Getenv("DOCKER_HOST"); strings.HasPrefix(h, "unix://") {
		return strings.TrimPrefix(h, "unix://")
	}
	return "/var/run/docker.sock"
}

// socketGID is the group owning the Docker socket, so the agent can run
// as the invoking user with access to Docker.
func socketGID(path string) uint32 {
	if g, err := strconv.ParseUint(os.Getenv("VTTCTL_DOCKER_GID"), 10, 32); err == nil {
		return uint32(g)
	}
	info, err := os.Stat(path)
	if err != nil {
		return 0
	}
	if st, ok := info.Sys().(*syscall.Stat_t); ok {
		return st.Gid
	}
	return 0
}

func (c *Client) docker(args ...string) execx.Cmd {
	return execx.Cmd{Name: "docker", Args: args, Stdout: c.Stdout, Stderr: c.Stderr}
}

// Compose runs `docker compose` for the production (dev=false) or
// development project, streaming its output.
func (c *Client) Compose(ctx context.Context, dev bool, args ...string) error {
	project, file := ProdProject, c.Paths.ComposeProd()
	if dev {
		project, file = DevProject, c.Paths.ComposeDev()
	}
	cmd := c.docker(append([]string{"compose", "-p", project, "-f", file}, args...)...)
	cmd.Env = c.ComposeEnv()
	return c.Runner.Run(ctx, cmd)
}

// Container returns the ID of the running container of a Compose service,
// or "" when it is not running.
func (c *Client) Container(ctx context.Context, project, service string) (string, error) {
	out, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{
		"ps", "--filter", "label=com.docker.compose.project=" + project,
		"--filter", "label=com.docker.compose.service=" + service,
		"--format", "{{.ID}}",
	}})
	if err != nil {
		return "", err
	}
	id, _, _ := strings.Cut(strings.TrimSpace(string(out)), "\n")
	return id, nil
}

// Exec runs a command in a container. With tty the terminal is attached.
func (c *Client) Exec(ctx context.Context, id string, tty bool, args ...string) error {
	flags := []string{"exec"}
	if tty {
		flags = append(flags, "-it")
	}
	cmd := c.docker(append(append(flags, id), args...)...)
	if tty {
		cmd.Stdin = c.Stdin
	}
	return c.Runner.Run(ctx, cmd)
}

// Shell opens an interactive login shell in a container, starting in dir.
func (c *Client) Shell(ctx context.Context, id, dir string) error {
	cmd := c.docker("exec", "-it", "-w", dir, id, "/bin/ash", "-l")
	cmd.Stdin = c.Stdin
	return c.Runner.Run(ctx, cmd)
}

// ExecOutput runs a command in a container and returns its output.
func (c *Client) ExecOutput(ctx context.Context, id string, args ...string) ([]byte, error) {
	return c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: append([]string{"exec", id}, args...)})
}

func (c *Client) succeeds(ctx context.Context, args ...string) bool {
	_, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: args})
	return err == nil
}

// ImageExists reports whether an image is present locally.
func (c *Client) ImageExists(ctx context.Context, ref string) bool {
	return c.succeeds(ctx, "image", "inspect", "--format", "{{.Id}}", ref)
}

// ImageVersions lists the tags of local foundryvtt images, sorted.
func (c *Client) ImageVersions(ctx context.Context) ([]string, error) {
	out, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{
		"image", "ls", ImageRepo, "--format", "{{.Tag}}",
	}})
	if err != nil {
		return nil, err
	}
	var tags []string
	for _, t := range strings.Fields(string(out)) {
		if t != "<none>" {
			tags = append(tags, t)
		}
	}
	sort.Strings(tags)
	return tags, nil
}

// RemoveContainer force-removes a container.
func (c *Client) RemoveContainer(ctx context.Context, id string) error {
	_, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"rm", "-f", id}})
	return err
}

// RemoveImage deletes an image.
func (c *Client) RemoveImage(ctx context.Context, ref string) error {
	_, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"image", "rm", ref}})
	return err
}

// EnsureVolume creates a named volume if missing and reports whether it did.
func (c *Client) EnsureVolume(ctx context.Context, name string) (bool, error) {
	if c.succeeds(ctx, "volume", "inspect", name) {
		return false, nil
	}
	_, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"volume", "create", name}})
	return err == nil, err
}

// VolumeExists reports whether a named volume exists.
func (c *Client) VolumeExists(ctx context.Context, name string) bool {
	return c.succeeds(ctx, "volume", "inspect", name)
}

// RemoveVolume deletes a named volume.
func (c *Client) RemoveVolume(ctx context.Context, name string) error {
	_, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"volume", "rm", name}})
	return err
}

// EnsureNetwork creates a network if missing and reports whether it did.
func (c *Client) EnsureNetwork(ctx context.Context, name string) (bool, error) {
	if c.succeeds(ctx, "network", "inspect", name) {
		return false, nil
	}
	_, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"network", "create", name}})
	return err == nil, err
}

// Build runs docker build, streaming output.
func (c *Client) Build(ctx context.Context, dockerfile, contextDir, tag string, buildArgs map[string]string) error {
	args := []string{"build"}
	keys := make([]string, 0, len(buildArgs))
	for k := range buildArgs {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	for _, k := range keys {
		args = append(args, "--build-arg", k+"="+buildArgs[k])
	}
	args = append(args, "-f", dockerfile, "-t", tag, contextDir)
	return c.Runner.Run(ctx, c.docker(args...))
}

// RunBusybox runs a throwaway busybox container with the given volume
// mounts ("name:/path[:ro]"). stdin and stdout are streamed when non-nil.
func (c *Client) RunBusybox(ctx context.Context, mounts []string, stdin io.Reader, stdout io.Writer, args ...string) error {
	flags := []string{"run", "--rm"}
	if stdin != nil {
		flags = append(flags, "-i")
	}
	for _, m := range mounts {
		flags = append(flags, "-v", m)
	}
	flags = append(flags, BusyboxImage)
	cmd := execx.Cmd{Name: "docker", Args: append(flags, args...), Stdin: stdin, Stdout: stdout, Stderr: c.Stderr}
	if stdout == nil {
		cmd.Stdout = c.Stdout
	}
	return c.Runner.Run(ctx, cmd)
}

// ServerVersion returns the Docker Engine version; it fails when the daemon
// is unreachable or the user lacks permission.
func (c *Client) ServerVersion(ctx context.Context) (string, error) {
	out, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"version", "--format", "{{.Server.Version}}"}})
	return strings.TrimSpace(string(out)), err
}

// ComposeVersion returns the Compose v2 plugin version.
func (c *Client) ComposeVersion(ctx context.Context) (string, error) {
	out, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"compose", "version", "--short"}})
	return strings.TrimSpace(string(out)), err
}
