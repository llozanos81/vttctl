package agent

import (
	"errors"
	"fmt"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"

	"github.com/llozanos81/vttctl/internal/backup"
	"github.com/llozanos81/vttctl/internal/cloudflare"
	"github.com/llozanos81/vttctl/internal/config"
)

// Param kinds understood by the admin page.
const (
	KindVersion  = "version"  // FoundryVTT version, e.g. 13.351
	KindBackup   = "backup"   // file name in the backups directory
	KindURL      = "url"      // timed download URL (never logged)
	KindBool     = "bool"     // "true" or "false"
	KindInt      = "int"      // positive integer
	KindSettings = "settings" // .env KEY=VALUE pairs (the params map itself)
	KindChoice   = "choice"   // one of Param.Options
	KindName     = "name"     // host, domain, network, entry point or resolver name
	KindEmail    = "email"    // email address
	KindPassword = "password" // new password: written to a private file, never in argv or logs
	KindPort     = "port"     // TCP port 1-65535
	KindTag      = "tag"      // vttctl release tag, e.g. v1.4.0
	KindCIDRs    = "cidrs"    // CIDR ranges separated by spaces, commas or new lines
	KindWorlds   = "worlds"   // FoundryVTT world IDs separated by spaces or commas
)

// MinWebPassword is the shortest password /admin accepts (NIST SP 800-63B
// rev. 4 asks for 15 characters when the password is the only factor).
const MinWebPassword = 15

// Param is one input of an action.
type Param struct {
	Name     string `json:"name"`
	Label    string `json:"label"`
	Kind     string `json:"kind"`
	Required bool   `json:"required"`
	Default  string `json:"default,omitempty"`
	// Options lists the values of a KindChoice parameter.
	Options []string `json:"options,omitempty"`
	// Flag is the vttctl flag the value is passed with, as --flag=value
	// (bool: --flag when true).
	Flag string `json:"flag,omitempty"`
	// Help explains the parameter on the page.
	Help string `json:"help,omitempty"`
}

// Action is a vttctl command the admin page may run.
type Action struct {
	ID       string  `json:"id"`
	Group    string  `json:"group"`
	Title    string  `json:"title"`
	Help     string  `json:"help"`
	ReadOnly bool    `json:"readOnly"`
	Danger   bool    `json:"danger"`
	DevOnly  bool    `json:"devOnly,omitempty"`
	Params   []Param `json:"params,omitempty"`
	// Warning is shown before running, e.g. that /admin goes offline.
	Warning string `json:"warning,omitempty"`
	// Secret actions produce a password that the page fetches once from
	// /admin/api/jobs/<id>/secret instead of printing it in the job log.
	Secret bool `json:"secret,omitempty"`
	// Terminal actions need a terminal: the page runs them in an
	// interactive session (/admin/api/terminals) instead of a job.
	Terminal bool `json:"terminal,omitempty"`

	argv  func(p map[string]string) []string
	title func(p map[string]string) string
}

const offline = "nginx restarts during this job: the page reconnects when it is back."

// withFlags appends each set parameter that declares a Flag.
func withFlags(params []Param, args ...string) func(map[string]string) []string {
	return func(p map[string]string) []string {
		out := append([]string{}, args...)
		for _, d := range params {
			v := p[d.Name]
			switch {
			case d.Flag == "" || v == "":
			case d.Kind == KindBool:
				if v == "true" {
					out = append(out, "--"+d.Flag)
				}
			case d.Kind == KindWorlds:
				for _, w := range strings.Fields(v) {
					out = append(out, "--"+d.Flag+"="+w)
				}
			default:
				out = append(out, "--"+d.Flag+"="+v)
			}
		}
		return out
	}
}

var (
	restoreParams = []Param{
		{Name: "file", Label: "Backup", Kind: KindBackup, Required: true},
		{Name: "to", Label: "FoundryVTT version (default: current)", Kind: KindVersion, Flag: "to"},
		{Name: "backup_first", Label: "Back up the current data first", Kind: KindBool, Flag: "backup-first"},
		{Name: "merge", Label: "Merge over the current files instead of replacing them", Kind: KindBool, Flag: "merge"},
		{Name: "force", Label: "Force (skip the version compatibility check)", Kind: KindBool, Flag: "force"},
	}
	restoreDevParams = []Param{
		{Name: "file", Label: "Backup", Kind: KindBackup, Required: true},
		{Name: "merge", Label: "Merge over the current files instead of replacing them", Kind: KindBool, Flag: "merge"},
		{Name: "force", Label: "Force (skip the version compatibility check)", Kind: KindBool, Flag: "force"},
	}
	upgradeParams = []Param{
		{Name: "version", Label: "Version", Kind: KindVersion, Required: true},
		{Name: "force", Label: "Force (even if the worlds are too old for it)", Kind: KindBool, Flag: "force"},
	}
	traefikParams = []Param{
		{Name: "mode", Label: "Mode", Kind: KindChoice, Required: true, Options: []string{"external", "managed", "cloudflare", "off"}, Flag: "mode",
			Help: "external: a Traefik already on this server; managed: vttctl runs Traefik on ports 80 and 443 with Let's Encrypt; cloudflare: Cloudflare serves HTTPS and only its addresses may connect; off: plain HTTP on NGINX_PROD_PORT."},
		{Name: "hostname", Label: "Host name", Kind: KindName, Flag: "hostname"},
		{Name: "domain", Label: "Domain", Kind: KindName, Flag: "domain"},
		{Name: "email", Label: "Let's Encrypt email (managed)", Kind: KindEmail, Flag: "email"},
		{Name: "network", Label: "Traefik network (external)", Kind: KindName, Flag: "network"},
		{Name: "entrypoint", Label: "Traefik entry point (external)", Kind: KindName, Flag: "entrypoint"},
		{Name: "certresolver", Label: "Certificate resolver (external)", Kind: KindName, Flag: "certresolver"},
		{Name: "https", Label: "The entry point serves HTTPS (external), or a proxy in front does (off)", Kind: KindBool, Flag: "https"},
		{Name: "port", Label: "nginx port (cloudflare, off)", Kind: KindPort, Flag: "port"},
		{Name: "cloudflare", Label: "Only accept Cloudflare (managed)", Kind: KindBool, Flag: "cloudflare"},
		{Name: "no_restart", Label: "Do not restart now", Kind: KindBool, Flag: "no-restart"},
	}
	devCopyParams = []Param{
		{Name: "worlds", Label: "Only these worlds (IDs, empty: all user data)", Kind: KindWorlds, Flag: "world"},
		{Name: "packages", Label: "With worlds: also copy every system and module", Kind: KindBool, Flag: "packages"},
	}
	devImportParams = append(append([]Param{}, devCopyParams...),
		Param{Name: "pause", Label: "Pause production during the copy (consistent databases)", Kind: KindBool, Flag: "pause"})
	devPromoteParams = append(append([]Param{}, devCopyParams...),
		Param{Name: "keep_version", Label: "Keep production's FoundryVTT version", Kind: KindBool, Flag: "keep-version"},
		Param{Name: "no_backup", Label: "Do not back up production first (no way back)", Kind: KindBool, Flag: "no-backup"},
		Param{Name: "force", Label: "Force (skip the version compatibility check)", Kind: KindBool, Flag: "force"})
	selfUpdateParams = []Param{
		{Name: "version", Label: "Release (empty: the latest)", Kind: KindTag, Flag: "version"},
		{Name: "force", Label: "Reinstall the same version, or install an older one", Kind: KindBool, Flag: "force"},
	}
	passwordParams = []Param{
		{Name: "password", Label: "New password", Kind: KindPassword, Required: true,
			Help: fmt.Sprintf("At least %d characters. A passphrase of several words is easiest to remember.", MinWebPassword)},
	}
)

func fixed(args ...string) func(map[string]string) []string {
	return func(map[string]string) []string { return args }
}

var catalog = []Action{
	// Information (read-only).
	{ID: "info", Group: "Information", Title: "FoundryVTT status", Help: "Is FoundryVTT running and which world is active (vttctl info).", ReadOnly: true, argv: fixed("info")},
	{ID: "status", Group: "Information", Title: "Host information", Help: "OS, Docker, memory, IPs and URL (vttctl status).", ReadOnly: true, argv: fixed("status")},
	{ID: "logs", Group: "Information", Title: "Container logs", Help: "Last lines of the app, nginx and agent logs (vttctl logs).", ReadOnly: true,
		Params: []Param{{Name: "tail", Label: "Lines", Kind: KindInt, Default: "300"}},
		argv: func(p map[string]string) []string {
			return []string{"logs", "--tail", or(p["tail"], "300")}
		}},
	{ID: "diag", Group: "Information", Title: "Diagnostics", Help: "FoundryVTT's diagnostics.json (vttctl diag).", ReadOnly: true, argv: fixed("diag")},
	{ID: "web", Group: "Information", Title: "nginx statistics", Help: "nginx connection counters (vttctl web).", ReadOnly: true, argv: fixed("web")},
	{ID: "backup-list", Group: "Information", Title: "List backups", ReadOnly: true, argv: fixed("backup", "list")},
	{ID: "backup-inspect", Group: "Information", Title: "Inspect backup", Help: "A backup's FoundryVTT version, its worlds and the versions it can be restored into (vttctl backup inspect).", ReadOnly: true,
		Params: []Param{{Name: "file", Label: "Backup", Kind: KindBackup, Required: true}},
		argv:   func(p map[string]string) []string { return []string{"backup", "inspect", p["file"]} },
		title:  func(p map[string]string) string { return "Inspect " + p["file"] }},
	{ID: "traefik", Group: "Information", Title: "HTTPS and Traefik", Help: "Traefik mode, Traefik containers on this server and the certificate (vttctl traefik).", ReadOnly: true, argv: fixed("traefik")},
	{ID: "version", Group: "Information", Title: "vttctl version", ReadOnly: true, argv: fixed("version")},
	{ID: "validate", Group: "Information", Title: "Validate host", Help: "Check Docker, files and the support matrix (vttctl validate).", argv: fixed("validate")},
	{ID: "troubleshoot", Group: "Information", Title: "Troubleshoot the public address", ReadOnly: true,
		Help:   "Connect to FoundryVTT at its public address like a player and check every layer: containers, nginx, DNS, TCP, HTTPS, HTTP, plus a screenshot (vttctl troubleshoot).",
		Params: []Param{{Name: "screenshot", Label: "Take a screenshot (downloads Chromium's image the first time)", Kind: KindBool, Flag: "screenshot", Default: "true"}},
		argv:   withFlags([]Param{{Name: "screenshot", Kind: KindBool, Flag: "screenshot"}}, "troubleshoot")},
	{ID: "system", Group: "Information", Title: "Server status", Help: "Uptime, pending reboot and the vttctl service (vttctl system).", ReadOnly: true, argv: fixed("system")},
	{ID: "service", Group: "Information", Title: "vttctl service state", Help: "The systemd or OpenRC service (vttctl service).", ReadOnly: true, argv: fixed("service")},
	{ID: "cloudflare", Group: "Information", Title: "Cloudflare address list", Help: "CLOUDFLARE_ONLY and the allowed addresses (vttctl cloudflare).", ReadOnly: true, argv: fixed("cloudflare")},
	{ID: "self-update-check", Group: "Information", Title: "Check for vttctl updates", Help: "Compare with the latest release on GitHub (vttctl self-update --check).", ReadOnly: true, argv: fixed("self-update", "--check")},

	// Running FoundryVTT.
	{ID: "start", Group: "Server", Title: "Start", Help: "Start FoundryVTT (vttctl start).", argv: fixed("start")},
	{ID: "restart", Group: "Server", Title: "Restart", Help: "Stop and start everything; applies .env changes (vttctl restart).", Warning: offline, argv: fixed("restart")},
	{ID: "reload", Group: "Server", Title: "Reload FoundryVTT", Help: "Restart only the Node.js process (vttctl reload).", argv: fixed("reload")},
	{ID: "stop", Group: "Server", Title: "Stop", Danger: true, Help: "Stop FoundryVTT, nginx and this page (vttctl stop).",
		Warning: "This page goes offline too. Start again with `vttctl start` on the server.", argv: fixed("stop")},
	{ID: "admin-restart", Group: "Server", Title: "Restart /admin", Help: "Restart this page's agent and the login service; FoundryVTT keeps running (vttctl admin restart).",
		Warning: "This page reconnects in a few seconds.", argv: fixed("admin", "restart")},
	{ID: "self-update", Group: "Server", Title: "Upgrade vttctl and /admin", Warning: "The /admin page, nginx and the login service are recreated with the new version: the page reconnects in a moment. FoundryVTT keeps running.",
		Help:   "Download the latest vttctl release (checksum and, with cosign, signature checked), install it and apply it (vttctl self-update).",
		Params: selfUpdateParams, argv: withFlags(selfUpdateParams, "self-update")},
	{ID: "service-install", Group: "Server", Title: "Run as a service", Help: "Start FoundryVTT, nginx and /admin when the server boots and stop them cleanly at shutdown (systemd or OpenRC; vttctl service install).",
		Params: []Param{{Name: "auto_update", Label: "Also upgrade vttctl every week", Kind: KindBool, Flag: "auto-update"}},
		argv:   withFlags([]Param{{Name: "auto_update", Kind: KindBool, Flag: "auto-update"}}, "service", "install")},
	{ID: "service-uninstall", Group: "Server", Title: "Remove the service", Danger: true, Help: "Remove the systemd or OpenRC service; FoundryVTT keeps running (vttctl service uninstall).", argv: fixed("service", "uninstall")},
	{ID: "system-reboot", Group: "Server", Title: "Reboot the server", Danger: true,
		Help:    "Reboot the whole Linux server. FoundryVTT saves its worlds first and starts again with Docker (vttctl system reboot).",
		Warning: "Players and this page are disconnected until the server is back, usually one or two minutes.", argv: fixed("system", "reboot")},
	{ID: "clean", Group: "Server", Title: "Remove containers", Danger: true, Help: "docker compose down (vttctl clean). User data is kept.",
		Warning: "This page goes offline. Start again with `vttctl start` on the server.", argv: fixed("clean")},
	{ID: "clean-all", Group: "Server", Title: "Remove containers and ALL user data", Danger: true,
		Help:    "vttctl clean --all: deletes the user data volumes (worlds, systems, modules). Take a backup first.",
		Warning: "Deletes every world. This page goes offline.", argv: fixed("clean", "--all")},

	// Releases.
	{ID: "download", Group: "Releases", Title: "Download release", Help: "Timed Linux/Node.js URL from foundryvtt.com → Purchased Licenses. It is never shown in logs.",
		Params: []Param{{Name: "url", Label: "Timed URL", Kind: KindURL, Required: true}}},
	{ID: "build", Group: "Releases", Title: "Build image",
		Params: []Param{{Name: "version", Label: "Version", Kind: KindVersion, Required: true}, {Name: "force", Label: "Rebuild if it exists", Kind: KindBool}},
		argv: func(p map[string]string) []string {
			a := []string{"build", p["version"]}
			if p["force"] == "true" {
				a = append(a, "--force")
			}
			return a
		},
		title: func(p map[string]string) string { return "Build " + p["version"] }},
	{ID: "upgrade", Group: "Releases", Title: "Upgrade", Help: "Build a newer version, make it the default and restart (vttctl upgrade).", Warning: offline,
		Params: upgradeParams,
		argv:   func(p map[string]string) []string { return withFlags(upgradeParams, "upgrade", p["version"])(p) },
		title:  func(p map[string]string) string { return "Upgrade to " + p["version"] }},
	{ID: "default", Group: "Releases", Title: "Set default version", Help: "Version that start runs; restart to apply (vttctl default).",
		Params: []Param{{Name: "version", Label: "Version", Kind: KindVersion, Required: true}},
		argv:   func(p map[string]string) []string { return []string{"default", p["version"]} },
		title:  func(p map[string]string) string { return "Default version " + p["version"] }},
	{ID: "extract", Group: "Releases", Title: "Extract downloaded zip",
		Params: []Param{{Name: "version", Label: "Version", Kind: KindVersion, Required: true}},
		argv:   func(p map[string]string) []string { return []string{"extract", p["version"]} },
		title:  func(p map[string]string) string { return "Extract " + p["version"] }},
	{ID: "cleanup", Group: "Releases", Title: "Delete version", Danger: true, Help: "Delete a version's zip, extracted files and image (vttctl cleanup).",
		Params: []Param{{Name: "version", Label: "Version", Kind: KindVersion, Required: true}},
		argv:   func(p map[string]string) []string { return []string{"cleanup", p["version"]} },
		title:  func(p map[string]string) string { return "Delete version " + p["version"] }},
	{ID: "cleanup-all", Group: "Releases", Title: "Delete all versions", Danger: true, Help: "vttctl cleanup --all.", argv: fixed("cleanup", "--all")},

	// Backups.
	{ID: "backup", Group: "Backups", Title: "Create backup", Help: "Archive the user data volume (vttctl backup).",
		Params: []Param{{Name: "stop", Label: "Stop FoundryVTT during the backup", Kind: KindBool}},
		argv: func(p map[string]string) []string {
			if p["stop"] == "true" {
				return []string{"backup", "--stop"}
			}
			return []string{"backup"}
		}},
	{ID: "restore", Group: "Backups", Title: "Restore", Danger: true,
		Help: "Replace the production user data with a backup; FoundryVTT stops meanwhile and the previous data is put back if it fails (vttctl restore). " +
			"The target version must be the backup's or newer and able to migrate its worlds.",
		Params: restoreParams,
		argv:   func(p map[string]string) []string { return withFlags(restoreParams, "restore", p["file"])(p) },
		title: func(p map[string]string) string {
			if p["to"] != "" {
				return "Restore " + p["file"] + " into " + p["to"]
			}
			return "Restore " + p["file"]
		}},
	{ID: "restoredev", Group: "Backups", Title: "Restore into dev", Danger: true, Help: "Replace the development instance's user data with a backup (vttctl restoredev).",
		Params: restoreDevParams,
		argv:   func(p map[string]string) []string { return withFlags(restoreDevParams, "restoredev", p["file"])(p) },
		title:  func(p map[string]string) string { return "Restore " + p["file"] + " into dev" }},
	{ID: "backup-delete", Group: "Backups", Title: "Delete backup", Danger: true,
		Params: []Param{{Name: "file", Label: "Backup", Kind: KindBackup, Required: true}},
		argv:   func(p map[string]string) []string { return []string{"backup", "--cleanup", p["file"]} },
		title:  func(p map[string]string) string { return "Delete backup " + p["file"] }},
	{ID: "backup-password", Group: "Backups", Title: "New random /backups password", Help: "Generate a random password for the /backups page. It is shown once, when the job finishes, and never written to the job log.",
		Secret: true},
	{ID: "backup-password-set", Group: "Backups", Title: "Set /backups password", Help: "Choose the password of the /backups page (user admin; vttctl backup password).",
		Params: passwordParams, title: func(map[string]string) string { return "Set /backups password" }},

	// Settings.
	{ID: "admin-password", Group: "Settings", Title: "Change /admin password",
		Help:    "Choose a new password for this page (user admin; vttctl admin password). Your browser then asks for it.",
		Warning: "Your browser asks for the new password as soon as the job finishes. If it is lost, run `vttctl admin password --reset` on the server.",
		Params:  passwordParams, title: func(map[string]string) string { return "Change /admin password" }},
	{ID: "traefik-setup", Group: "Settings", Title: "Set up HTTPS (Traefik)", Danger: true,
		Help:    "Publish FoundryVTT through the server's Traefik, or let vttctl run one on ports 80 and 443 with Let's Encrypt (vttctl traefik setup).",
		Warning: "The public address changes and FoundryVTT restarts. With mode managed, this page moves to https://<host name>/admin/ and the old port only answers on the server itself: check DNS first.",
		Params:  traefikParams,
		argv:    withFlags(traefikParams, "traefik", "setup"),
		title:   func(p map[string]string) string { return "HTTPS: Traefik " + p["mode"] }},
	{ID: "cloudflare-update", Group: "Settings", Title: "Update Cloudflare addresses", Help: "Download Cloudflare's current address list and apply it (vttctl cloudflare update).", argv: fixed("cloudflare", "update")},
	{ID: "cloudflare-set", Group: "Settings", Title: "Set allowed addresses", Help: "Replace the CLOUDFLARE_ONLY address list (vttctl cloudflare set).",
		Params: []Param{{Name: "cidrs", Label: "CIDR ranges", Kind: KindCIDRs, Required: true}},
		argv: func(p map[string]string) []string {
			return append([]string{"cloudflare", "set"}, strings.Fields(p["cidrs"])...)
		}},
	{ID: "cloudflare-reset", Group: "Settings", Title: "Built-in address list", Help: "Go back to the Cloudflare list built into vttctl (vttctl cloudflare reset).", argv: fixed("cloudflare", "reset")},
	{ID: "config-set", Group: "Settings", Title: "Save settings", Help: "Write .env (vttctl config set); restart to apply.",
		Params: []Param{{Name: "*", Label: ".env keys", Kind: KindSettings, Required: true}}},

	// Development instance.
	{ID: "dev", Group: "Dev", Title: "Dev status", Help: "Is dev running, its version and data (vttctl dev).", ReadOnly: true, argv: fixed("dev")},
	{ID: "dev-diff", Group: "Dev", Title: "Compare dev with production", Help: "Worlds, systems and modules that differ (vttctl dev diff).", ReadOnly: true, argv: fixed("dev", "diff")},
	{ID: "dev-start", Group: "Dev", Title: "Start dev", Help: "Start the development instance (vttctl dev start).", argv: fixed("dev", "start")},
	{ID: "dev-stop", Group: "Dev", Title: "Stop dev", Help: "Stop the development instance (vttctl dev stop).", argv: fixed("dev", "stop")},
	{ID: "dev-version", Group: "Dev", Title: "Dev FoundryVTT version", Help: "Run dev on another FoundryVTT version to try an upgrade first (vttctl dev version).",
		Params: []Param{{Name: "version", Label: "Version (empty: DEFAULT_VER)", Kind: KindVersion}},
		argv: func(p map[string]string) []string {
			if p["version"] == "" {
				return []string{"dev", "version", "--reset"}
			}
			return []string{"dev", "version", p["version"]}
		},
		title: func(p map[string]string) string { return "Dev version " + or(p["version"], "default") }},
	{ID: "dev-import", Group: "Dev", Title: "Import production into dev", Danger: true,
		Help:   "Replace dev's user data (or some worlds) with production's; production is not changed (vttctl dev import).",
		Params: devImportParams, argv: withFlags(devImportParams, "dev", "import")},
	{ID: "dev-promote", Group: "Dev", Title: "Promote dev to production", Danger: true,
		Help:    "Back up production, then replace its user data (or some worlds) with dev's, and move to dev's FoundryVTT version (vttctl dev promote).",
		Warning: "Players are disconnected for a moment. The backup taken first undoes it with Restore.",
		Params:  devPromoteParams, argv: withFlags(devPromoteParams, "dev", "promote")},

	// Interactive commands, run in the page's terminal.
	{ID: "term-attach", Group: "Terminal", Title: "Shell in FoundryVTT's container", Terminal: true, Help: "A shell inside the app container (vttctl attach).", argv: fixed("attach")},
	{ID: "term-monitor", Group: "Terminal", Title: "PM2 monitor", Terminal: true, Help: "FoundryVTT's process monitor (vttctl monitor).", argv: fixed("monitor")},
	{ID: "term-logs", Group: "Terminal", Title: "Follow the logs", Terminal: true, Help: "Live container logs (vttctl logs -f).", argv: fixed("logs", "-f", "--tail", "200")},
	{ID: "term-wizard", Group: "Terminal", Title: "Setup wizard", Terminal: true, Help: "The interactive .env wizard (vttctl wizard).", argv: fixed("wizard")},
}

func or(v, def string) string {
	if v == "" {
		return def
	}
	return v
}

// Catalog lists the actions available with or without the dev instance.
func Catalog(devEnabled bool) []Action {
	out := make([]Action, 0, len(catalog))
	for _, a := range catalog {
		if a.DevOnly && !devEnabled {
			continue
		}
		out = append(out, a)
	}
	return out
}

// Find returns an action by ID.
func Find(id string, devEnabled bool) (Action, bool) {
	for _, a := range Catalog(devEnabled) {
		if a.ID == id {
			return a, true
		}
	}
	return Action{}, false
}

// ConfirmWord is what the user must type for a dangerous action: the
// version or file it targets, or the action ID.
func (a Action) ConfirmWord(p map[string]string) string {
	if !a.Danger {
		return ""
	}
	for _, k := range []string{"file", "version"} {
		if v := p[k]; v != "" {
			return v
		}
	}
	return a.ID
}

// TitleFor is the job title shown in the job list.
func (a Action) TitleFor(p map[string]string) string {
	if a.title != nil {
		return a.title(p)
	}
	return a.Title
}

var (
	tagRe       = regexp.MustCompile(`^v?\d{1,4}\.\d{1,4}\.\d{1,4}(-[0-9A-Za-z.]{1,32})?$`)
	versionRe   = regexp.MustCompile(`^\d{1,3}\.\d{1,5}$`)
	nameParamRe = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$`)
	emailRe     = regexp.MustCompile(`^[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$`)
)

// check validates params against the action's declared inputs and
// replaces each value with its normalised form.
func (a Action) check(p map[string]string, backupsDir string) error {
	if len(a.Params) == 1 && a.Params[0].Kind == KindSettings {
		return checkSettings(p)
	}
	allowed := map[string]bool{}
	for _, d := range a.Params {
		allowed[d.Name] = true
	}
	for k := range p {
		if !allowed[k] {
			return fmt.Errorf("%s: unexpected parameter %q", a.ID, k)
		}
	}
	for _, d := range a.Params {
		raw := p[d.Name]
		v := strings.TrimSpace(raw)
		if d.Kind == KindPassword {
			v = raw // passphrases may have spaces at either end
		}
		if strings.TrimSpace(v) == "" {
			if d.Required {
				return fmt.Errorf("%s is required", d.Label)
			}
			p[d.Name] = ""
			continue
		}
		if validate, ok := validators[d.Kind]; ok {
			var err error
			if v, err = validate(d, v, backupsDir); err != nil {
				return err
			}
		}
		p[d.Name] = v
	}
	return nil
}

// validator checks one non-empty parameter value and returns its
// normalised form.
type validator func(d Param, v, backupsDir string) (string, error)

// validators holds the check for each parameter kind. A kind without an
// entry is accepted as typed (trimmed).
var validators = map[string]validator{
	KindVersion: matching(versionRe, "%s: %q must look like 13.351"),
	KindName:    matching(nameParamRe, "%s: %q may only contain letters, digits, '.', '_' and '-'"),
	KindTag:     matching(tagRe, "%s: %q must look like v1.4.0"),
	KindEmail:   matching(emailRe, "%s: %q is not an email address"),
	KindInt:     intRange(1, 100000, "%s must be a number between 1 and 100000"),
	KindPort:    intRange(1, 65535, "%s must be a port between 1 and 65535"),
	KindBackup: func(_ Param, v, dir string) (string, error) {
		if err := ValidName(v); err != nil {
			return "", err
		}
		if _, err := os.Stat(filepath.Join(dir, v)); err != nil { //nolint:gosec // ValidName-checked base name
			return "", fmt.Errorf("backup %s not found", v)
		}
		return v, nil
	},
	KindURL: func(_ Param, v, _ string) (string, error) {
		u, err := url.Parse(v)
		if err != nil || u.Scheme != "https" || u.Host == "" || strings.ContainsAny(v, " \t\r\n") || len(v) > 4096 {
			return "", errors.New("the download URL must be an https:// timed URL")
		}
		return v, nil
	},
	KindBool: func(d Param, v, _ string) (string, error) {
		if v != "true" && v != "false" {
			return "", fmt.Errorf("%s must be true or false", d.Label)
		}
		return v, nil
	},
	KindChoice: func(d Param, v, _ string) (string, error) {
		if !slices.Contains(d.Options, v) {
			return "", fmt.Errorf("%s must be one of %s", d.Label, strings.Join(d.Options, ", "))
		}
		return v, nil
	},
	KindCIDRs: func(d Param, v, _ string) (string, error) {
		ranges, err := cloudflare.Parse(v)
		if err != nil {
			return "", fmt.Errorf("%s: %w", d.Label, err)
		}
		list := make([]string, len(ranges))
		for i, r := range ranges {
			list[i] = r.String()
		}
		return strings.Join(list, " "), nil
	},
	KindWorlds: func(d Param, v, _ string) (string, error) {
		ids := strings.FieldsFunc(v, func(r rune) bool { return r == ',' || r == ' ' || r == '\n' || r == '\t' })
		if len(ids) > 50 {
			return "", fmt.Errorf("%s: at most 50 worlds", d.Label)
		}
		for _, id := range ids {
			if !backup.WorldIDRe.MatchString(id) {
				return "", fmt.Errorf("%s: %q is not a world ID", d.Label, id)
			}
		}
		return strings.Join(ids, " "), nil
	},
	KindPassword: func(d Param, v, _ string) (string, error) {
		if n := len([]rune(v)); n < MinWebPassword || n > 128 {
			return "", fmt.Errorf("%s must have %d to 128 characters", d.Label, MinWebPassword)
		}
		if strings.ContainsAny(v, "\r\n\x00") {
			return "", fmt.Errorf("%s must be on one line", d.Label)
		}
		return v, nil
	},
}

// matching accepts values that match re; msg gets the label and value.
func matching(re *regexp.Regexp, msg string) validator {
	return func(d Param, v, _ string) (string, error) {
		if !re.MatchString(v) {
			return "", fmt.Errorf(msg, d.Label, v)
		}
		return v, nil
	}
}

// intRange accepts whole numbers from lo to hi; msg gets the label.
func intRange(lo, hi int, msg string) validator {
	return func(d Param, v, _ string) (string, error) {
		if n, err := strconv.Atoi(v); err != nil || n < lo || n > hi {
			return "", fmt.Errorf(msg, d.Label)
		}
		return v, nil
	}
}

func checkSettings(p map[string]string) error {
	if len(p) == 0 {
		return errors.New("no settings to save")
	}
	known := map[string]bool{}
	for _, k := range config.Keys {
		known[k] = true
	}
	cfg := config.Defaults()
	for k, v := range p {
		if !known[k] {
			return fmt.Errorf("unknown setting %q", k)
		}
		if strings.ContainsAny(v, "\r\n") {
			return fmt.Errorf("%s: value must be on one line", k)
		}
		if err := cfg.Set(k, v); err != nil {
			return err
		}
	}
	return nil
}

// CommandLine validates params and returns the vttctl arguments, with
// placeholders for secret files. It starts nothing and writes no file.
func (a Action) CommandLine(p map[string]string, backupsDir string) ([]string, error) {
	if err := a.check(p, backupsDir); err != nil {
		return nil, err
	}
	return a.args(p, func(kind, _ string) (string, error) { return "<private " + kind + " file>", nil }, "<private file>")
}

// args builds the vttctl arguments. secret stores a download URL and
// returns the file to pass with --url-file; passwordFile is where an action
// with Secret writes the password it generates.
func (a Action) args(p map[string]string, secret func(kind, value string) (string, error), passwordFile string) ([]string, error) {
	switch {
	case a.ID == "backup-password":
		return []string{"backup", "password", "--generate", "--output-file", passwordFile}, nil
	case a.ID == "backup-password-set", a.ID == "admin-password":
		path, err := secret("newpassword", p["password"])
		if err != nil {
			return nil, err
		}
		cmd := "backup"
		if a.ID == "admin-password" {
			cmd = "admin"
		}
		return []string{cmd, "password", "--password-file", path}, nil
	case a.ID == "download":
		path, err := secret("url", p["url"])
		if err != nil {
			return nil, err
		}
		return []string{"download", "--url-file", path}, nil
	case a.ID == "config-set":
		keys := make([]string, 0, len(p))
		for k := range p {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		args := []string{"config", "set"}
		for _, k := range keys {
			args = append(args, k+"="+p[k])
		}
		return args, nil
	case a.argv != nil:
		return a.argv(p), nil
	}
	return nil, fmt.Errorf("%s: no command", a.ID)
}
