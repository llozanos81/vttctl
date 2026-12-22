// Package docker wraps the docker CLI and the Compose v2 plugin. Every call
// passes arguments as argv, never through a shell.
package docker

import (
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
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

// Names that are part of the compatibility contract. BusyboxImage and
// AgentImage are pinned by digest; keep them in step with the Compose files.
const (
	ProdProject   = "foundryvtt_prod"
	DevProject    = "foundryvtt_dev"
	Volume        = "foundryvtt_UserData"
	DevVolume     = DevProject + "_UserData"
	Network       = "frontend"
	ImageRepo     = "foundryvtt"
	BusyboxImage  = "busybox:1.37.0@sha256:5b0da975d434fb4475a57a353c505122dffbe8b066b7414a3a4391e20bc41028"
	AppService    = "app"
	WebService    = "web"
	AuthService   = "auth"
	DdbService    = "ddb"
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
	// Cloudflare is the CLOUDFLARE_ONLY address list. The login service
	// trusts these proxies' X-Forwarded-For when CLOUDFLARE_ONLY is set.
	Cloudflare []string
}

// Vars is the base64 VARS value decoded by the container entrypoint.
func Vars(c config.Config) string {
	raw := fmt.Sprintf("FQDN=%s\nPROXY_PORT=%d\nUPNP=false\nPROXY_SSL=%t\n", c.FQDN(), c.PublicProdPort, c.SSLEnabled)
	return base64.StdEncoding.EncodeToString([]byte(raw))
}

// DevVars is the VARS value of the development instance: players reach it
// over plain HTTP on NGINX_DEV_PORT.
func DevVars(c config.Config) string {
	raw := fmt.Sprintf("FQDN=%s\nPROXY_PORT=%d\nUPNP=false\nPROXY_SSL=false\n", c.FQDN(), c.NginxDevPort)
	return base64.StdEncoding.EncodeToString([]byte(raw))
}

// trustedProxies is TRUSTED_PROXIES plus, with CLOUDFLARE_ONLY, Cloudflare.
func (c *Client) trustedProxies() string {
	list := c.Cfg.TrustedProxies
	if !c.Cfg.CloudflareOnly {
		return list
	}
	for _, p := range c.Cloudflare {
		if list != "" {
			list += ","
		}
		list += p
	}
	return list
}

// ComposeEnv is the environment the Compose files interpolate.
func (c *Client) ComposeEnv() []string {
	sock := Socket()
	var profiles []string
	if c.Cfg.WebAdmin {
		profiles = append(profiles, AgentProfile)
	}
	publish := strconv.Itoa(c.Cfg.NginxProdPort)
	if c.Cfg.Traefik == config.TraefikManaged {
		profiles = append(profiles, TraefikProfile)
		// Plain HTTP stays on this host; players use Traefik's HTTPS.
		publish = "127.0.0.1:" + publish
	}
	return []string{
		"VARS=" + Vars(c.Cfg),
		"TAG=" + c.Cfg.DefaultVer,
		"DEV_VARS=" + DevVars(c.Cfg),
		"DEV_TAG=" + c.Cfg.DevVersion(),
		"FQDN=" + c.Cfg.FQDN(),
		"NGINX_PROD_PORT=" + strconv.Itoa(c.Cfg.NginxProdPort),
		"NGINX_PROD_PUBLISH=" + publish,
		"NGINX_DEV_PORT=" + strconv.Itoa(c.Cfg.NginxDevPort),
		"FOUNDRY_UID=" + strconv.Itoa(c.Cfg.FoundryUID),
		"FOUNDRY_GID=" + strconv.Itoa(c.Cfg.FoundryGID),
		"VTTCTL_HOME=" + c.Paths.Home,
		"VTTCTL_UID=" + strconv.Itoa(os.Getuid()),
		"VTTCTL_GID=" + strconv.Itoa(os.Getgid()),
		"DOCKER_SOCKET=" + sock,
		"DOCKER_GID=" + strconv.FormatUint(uint64(socketGID(sock)), 10),
		"COMPOSE_PROFILES=" + strings.Join(profiles, ","),
		"TRUSTED_PROXIES=" + c.trustedProxies(),
		// Labels on the services that use these files: when the vttctl
		// binary or the nginx config changes, `up -d` recreates them.
		// Otherwise they would keep running the old code after an upgrade.
		"VTTCTL_BINARY_SHA256=" + filesHash(c.Paths.AgentBinary()),
		"NGINX_CONFIG_SHA256=" + filesHash(c.Paths.NginxConfig()...),
	}
}

// filesHash is the SHA-256 of the named files' contents, or "" if one is
// missing or unreadable.
func filesHash(paths ...string) string {
	h := sha256.New()
	for _, p := range paths {
		f, err := os.Open(p)
		if err != nil {
			return ""
		}
		_, err = io.Copy(h, f)
		_ = f.Close() // read-only: a close error cannot lose data
		if err != nil {
			return ""
		}
	}
	return hex.EncodeToString(h.Sum(nil))
}

// TraefikProfile is the Compose profile of the managed Traefik (it must
// match traefik.Profile).
const TraefikProfile = "traefik"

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
	cmd := c.docker(append(c.composeArgs(dev), args...)...)
	cmd.Env = c.ComposeEnv()
	return c.Runner.Run(ctx, cmd)
}

// composeArgs selects the project and its files. The production project
// adds the Traefik override that `vttctl start` generates, once it exists.
func (c *Client) composeArgs(dev bool) []string {
	if dev {
		return []string{"compose", "-p", DevProject, "-f", c.Paths.ComposeDev()}
	}
	args := []string{"compose", "-p", ProdProject, "-f", c.Paths.ComposeProd()}
	if _, err := os.Stat(c.Paths.ComposeTraefik()); err == nil {
		args = append(args, "-f", c.Paths.ComposeTraefik())
	}
	return args
}

// ServiceConfigHash returns the hash Compose computes for a service's
// configuration, which it stores on the container as the
// com.docker.compose.config-hash label.
func (c *Client) ServiceConfigHash(ctx context.Context, dev bool, service string) (string, error) {
	cmd := execx.Cmd{Name: "docker", Args: append(c.composeArgs(dev), "config", "--hash", service), Env: c.ComposeEnv()}
	out, err := c.Runner.Output(ctx, cmd)
	if err != nil {
		return "", err
	}
	for _, line := range strings.Split(string(out), "\n") {
		if name, hash, ok := strings.Cut(strings.TrimSpace(line), " "); ok && name == service {
			return strings.TrimSpace(hash), nil
		}
	}
	return "", fmt.Errorf("no config hash for service %s", service)
}

// ContainerLabel returns the value of a label on a container.
func (c *Client) ContainerLabel(ctx context.Context, id, label string) (string, error) {
	out, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{
		"inspect", "--format", "{{index .Config.Labels " + strconv.Quote(label) + "}}", id,
	}})
	if err != nil {
		return "", err
	}
	return strings.TrimSpace(string(out)), nil
}

// Container returns the ID of the running container of a Compose service,
// or "" when it is not running.
func (c *Client) Container(ctx context.Context, project, service string) (string, error) {
	out, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{
		"ps", "--filter", "label=" + ComposeProjectLabel + "=" + project,
		"--filter", "label=" + ComposeServiceLabel + "=" + service,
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

// ImageInUse reports whether a container (running or stopped) was created
// from ref: such an image cannot be removed.
func (c *Client) ImageInUse(ctx context.Context, ref string) bool {
	out, err := c.Runner.Output(ctx, c.docker("ps", "-aq", "--filter", "ancestor="+ref))
	return err == nil && strings.TrimSpace(string(out)) != ""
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

// NetworkExists reports whether a Docker network exists.
func (c *Client) NetworkExists(ctx context.Context, name string) bool {
	return c.succeeds(ctx, "network", "inspect", name)
}

// NetworkSubnets returns the IPv4 and IPv6 subnets of a network.
func (c *Client) NetworkSubnets(ctx context.Context, name string) ([]string, error) {
	out, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{
		"network", "inspect", "--format", "{{range .IPAM.Config}}{{.Subnet}} {{end}}", name,
	}})
	if err != nil {
		return nil, err
	}
	return strings.Fields(string(out)), nil
}

// PortPublisher returns the name of a running container that publishes a
// host port, or "".
func (c *Client) PortPublisher(ctx context.Context, port int) (string, error) {
	out, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{
		"ps", "--filter", "publish=" + strconv.Itoa(port), "--format", "{{.Names}}",
	}})
	if err != nil {
		return "", err
	}
	name, _, _ := strings.Cut(strings.TrimSpace(string(out)), "\n")
	return name, nil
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

// Pause freezes a container's processes (docker pause).
func (c *Client) Pause(ctx context.Context, id string) error {
	_, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"pause", id}})
	return err
}

// Unpause resumes a paused container.
func (c *Client) Unpause(ctx context.Context, id string) error {
	_, err := c.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"unpause", id}})
	return err
}
