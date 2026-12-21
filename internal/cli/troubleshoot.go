package cli

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/docker"
	"github.com/llozanos81/vttctl/internal/execx"
	"github.com/llozanos81/vttctl/internal/sysinfo"
	"github.com/llozanos81/vttctl/internal/traefik"
	"github.com/llozanos81/vttctl/internal/troubleshoot"
)

// Files written by `vttctl troubleshoot` in ~/.vttctl/troubleshoot, read
// by /admin.
const (
	ReportFile     = "report.json"
	ScreenshotFile = "screenshot.png"
)

func (a *App) troubleshootCmd() *cobra.Command {
	var screenshot, asJSON bool
	cmd := withEnv(&cobra.Command{
		Use:     "troubleshoot",
		GroupID: groupInfo,
		Short:   "Check that players can reach FoundryVTT at its public address, layer by layer",
		Long: `Connect to FoundryVTT the way a player does, at HOSTNAME.DOMAIN, and check
each layer on the way, reporting what it observed:

  containers   app, web, auth (and traefik) are running; logs of those that are not
  FoundryVTT   nginx reaches FoundryVTT inside Docker
  nginx        nginx answers on NGINX_PROD_PORT on this server
  traefik      the Traefik container and its certificate (TRAEFIK=managed)
  DNS          the name, from this server's resolver and from public DNS,
               compared with this server's public address (or Cloudflare's)
  TCP          the public port accepts connections at those addresses
  HTTPS        the certificate is valid for the name and not about to expire
  HTTP         the public URL answers with FoundryVTT's status (and what
               Cloudflare's 52x errors mean, if it is in front)
  screenshot   with --screenshot, Chromium renders the public page

The report is saved to ~/.vttctl/troubleshoot (the /admin Troubleshoot tab
shows it, with the screenshot). These checks run from this server: a router
without NAT loopback can make the TCP check fail although players outside
connect fine; /admin also checks from your own browser.`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			rep, err := a.troubleshoot(cmd.Context(), screenshot)
			if err != nil {
				return err
			}
			if asJSON {
				enc := json.NewEncoder(a.Stdout)
				enc.SetIndent("", "  ")
				if err := enc.Encode(rep); err != nil {
					return err
				}
			} else {
				a.printReport(rep)
			}
			if !rep.OK {
				return errors.New(rep.Summary)
			}
			return nil
		},
	})
	cmd.Flags().BoolVar(&screenshot, "screenshot", false, "render the public page with Chromium (downloads its image the first time)")
	cmd.Flags().BoolVar(&asJSON, "json", false, "print the report as JSON")
	return cmd
}

func (a *App) troubleshootDir() string { return filepath.Join(a.Paths.Home, "troubleshoot") }

func (a *App) troubleshoot(ctx context.Context, screenshot bool) (troubleshoot.Report, error) {
	dir := a.troubleshootDir()
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return troubleshoot.Report{}, err
	}
	_ = os.Remove(filepath.Join(dir, ScreenshotFile))
	cf, _ := a.cloudflareList()
	env := troubleshoot.Env{
		Cfg:        a.Cfg,
		Cloudflare: cf.Ranges,
		Containers: a.prodContainers,
		Logs: func(ctx context.Context, id string) string {
			var b strings.Builder
			_ = a.Runner.Run(ctx, execx.Cmd{Name: "docker", Args: []string{"logs", "--tail", "30", id}, Stdout: &b, Stderr: &b})
			return b.String()
		},
		AppStatus: func(ctx context.Context) (string, error) {
			web, err := a.Docker.Container(ctx, docker.ProdProject, docker.WebService)
			if err != nil || web == "" {
				return "", errors.New("the web container is not running")
			}
			out, err := a.Docker.ExecOutput(ctx, web, "wget", "-qO-", "-T", "5", "http://"+docker.AppService+":30000/api/status")
			return string(out), err
		},
		Traefik:    a.troubleshootTraefik,
		LookupHost: lookupHost,
		PublicLookup: troubleshoot.DoHLookup(a.HTTP, func() string {
			if a.DoHURL != "" {
				return a.DoHURL
			}
			return troubleshoot.DoHURL
		}()),
		PublicIP: func(ctx context.Context) string {
			if a.PublicIPURL == "" {
				return ""
			}
			if ip := sysinfo.PublicIP(ctx, a.HTTP, a.PublicIPURL); ip != "N/A" {
				return ip
			}
			return ""
		},
		Dial:     dialer,
		LocalURL: "http://127.0.0.1:" + strconv.Itoa(a.Cfg.NginxProdPort),
		HTTP: &http.Client{
			Transport: a.troubleshootTransport(),
			Timeout:   20 * time.Second,
			CheckRedirect: func(*http.Request, []*http.Request) error {
				return http.ErrUseLastResponse
			},
		},
		RootCAs: a.RootCAs,
		Now:     a.Now,
	}
	if a.StatusURL != "" {
		env.LocalURL = strings.TrimSuffix(a.StatusURL, "/api/status")
	}
	if screenshot {
		env.ScreenshotName = ScreenshotFile
		env.Screenshot = func(ctx context.Context, url, name string) error {
			if a.Screenshot != nil {
				return a.Screenshot(ctx, url, filepath.Join(dir, name))
			}
			return a.screenshot(ctx, url, filepath.Join(dir, name))
		}
	}
	rep := troubleshoot.Run(ctx, env)
	data, err := json.MarshalIndent(rep, "", "  ")
	if err != nil {
		return rep, err
	}
	return rep, config.WriteFileAtomic(filepath.Join(dir, ReportFile), data, 0o644)
}

// dialer opens TCP connections for the troubleshooter; replaced in tests.
var dialer = func(ctx context.Context, network, addr string) (net.Conn, error) {
	var d net.Dialer
	return d.DialContext(ctx, network, addr)
}

func (a *App) troubleshootTransport() http.RoundTripper {
	if a.HTTP != nil && a.HTTP.Transport != nil {
		return a.HTTP.Transport
	}
	return http.DefaultTransport
}

func (a *App) prodContainers(ctx context.Context) ([]troubleshoot.Container, error) {
	out, err := a.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{
		"ps", "-a", "--filter", "label=com.docker.compose.project=" + docker.ProdProject,
		"--format", `{{.ID}}|{{.Label "` + docker.ComposeServiceLabel + `"}}|{{.State}}|{{.Status}}`,
	}})
	if err != nil {
		return nil, err
	}
	var list []troubleshoot.Container
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		f := strings.SplitN(line, "|", 4)
		if len(f) != 4 {
			continue
		}
		c := troubleshoot.Container{ID: f[0], Service: f[1], State: f[2], Status: f[3]}
		if n, err := a.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"inspect", "--format", "{{.RestartCount}}", c.ID}}); err == nil {
			c.Restarts, _ = strconv.Atoi(strings.TrimSpace(string(n)))
		}
		list = append(list, c)
	}
	return list, nil
}

func (a *App) troubleshootTraefik(ctx context.Context) (string, string) {
	switch a.Cfg.Traefik {
	case config.TraefikManaged:
		state := certificateState(filepath.Join(a.Paths.TraefikACME(), "acme.json"), a.Cfg.FQDN(), a.Now())
		if strings.HasPrefix(state, "valid") {
			return troubleshoot.OK, "vttctl's Traefik; certificate " + state
		}
		return troubleshoot.Warn, "vttctl's Traefik; certificate " + state
	case config.TraefikExternal:
		found, err := traefik.Detect(ctx, a.Runner, docker.ProdProject)
		if err != nil {
			return troubleshoot.Warn, err.Error()
		}
		if len(found) == 0 {
			return "", "" // labels only; nginx is reached directly
		}
		for _, f := range found {
			if slices.Contains(f.Networks, a.Cfg.TraefikNetwork) {
				return troubleshoot.OK, f.Describe()
			}
		}
		return troubleshoot.Fail, fmt.Sprintf("no Traefik is on network %s:%s", a.Cfg.TraefikNetwork, describeAll(found))
	}
	return "", ""
}

func (a *App) printReport(rep troubleshoot.Report) {
	w := a.Stdout
	fmt.Fprintf(w, "Checking %s (mode %s)\n\n", rep.URL, rep.Mode)
	marks := map[string]string{troubleshoot.OK: "OK  ", troubleshoot.Warn: "WARN", troubleshoot.Fail: "FAIL", troubleshoot.Skip: "SKIP"}
	for _, s := range rep.Steps {
		fmt.Fprintf(w, "[%s] %s: %s\n", marks[s.Status], s.Title, s.Detail)
		if s.Hint != "" {
			fmt.Fprintf(w, "       -> %s\n", s.Hint)
		}
		if s.Log != "" {
			for _, l := range strings.Split(strings.TrimRight(s.Log, "\n"), "\n") {
				fmt.Fprintf(w, "       | %s\n", l)
			}
		}
	}
	fmt.Fprintf(w, "\n%s\n", rep.Summary)
	if rep.Screenshot != "" {
		fmt.Fprintf(w, "Screenshot: %s\n", filepath.Join(a.troubleshootDir(), rep.Screenshot))
	}
}

// ScreenshotLabel marks the Chromium containers of `troubleshoot
// --screenshot`, so leftovers of an interrupted run are removed.
const ScreenshotLabel = "io.vttctl.screenshot"

// screenshot renders url with headless Chromium on the host network (so
// it reaches the public name exactly like this server does) and writes a
// PNG to path. Chromium's DevTools endpoint listens on a random port of
// 127.0.0.1 only, for the few seconds the container lives.
func (a *App) screenshot(ctx context.Context, url, path string) error {
	if old, err := a.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"ps", "-aq", "--filter", "label=" + ScreenshotLabel}}); err == nil {
		for _, id := range strings.Fields(string(old)) {
			_, _ = a.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{"rm", "-f", id}})
		}
	}
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return err
	}
	port := l.Addr().(*net.TCPAddr).Port
	_ = l.Close()
	name := "vttctl-shot-" + strconv.Itoa(port)
	a.Log.Infof("Rendering %s with Chromium (the first time downloads its image) ...", url)
	if _, err := a.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{
		"run", "-d", "--rm", "--name", name, "--label", ScreenshotLabel + "=1",
		"--network", "host",
		"--user", strconv.Itoa(os.Getuid()) + ":" + strconv.Itoa(os.Getgid()),
		"-e", "HOME=/tmp",
		"--entrypoint", "/headless-shell/headless-shell",
		troubleshoot.ScreenshotImage,
		"--no-sandbox", "--disable-dev-shm-usage", "--hide-scrollbars",
		"--remote-debugging-port=" + strconv.Itoa(port), "about:blank",
	}}); err != nil {
		return fmt.Errorf("start chromium: %w", err)
	}
	defer func() {
		_, _ = a.Runner.Output(context.WithoutCancel(ctx), execx.Cmd{Name: "docker", Args: []string{"rm", "-f", name}})
	}()
	cctx, cancel := context.WithTimeout(ctx, 90*time.Second)
	defer cancel()
	png, err := troubleshoot.Capture(cctx, &http.Client{Timeout: 10 * time.Second}, "http://127.0.0.1:"+strconv.Itoa(port), url, 3*time.Second)
	if err != nil {
		return err
	}
	return config.WriteFileAtomic(path, png, 0o644)
}
