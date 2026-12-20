package agent

import (
	"errors"
	"fmt"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"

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
)

// Param is one input of an action.
type Param struct {
	Name     string `json:"name"`
	Label    string `json:"label"`
	Kind     string `json:"kind"`
	Required bool   `json:"required"`
	Default  string `json:"default,omitempty"`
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

	argv  func(p map[string]string) []string
	title func(p map[string]string) string
}

const offline = "nginx restarts during this job: the page reconnects when it is back."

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
	{ID: "validate", Group: "Information", Title: "Validate host", Help: "Check Docker, files and the support matrix (vttctl validate).", argv: fixed("validate")},

	// Running FoundryVTT.
	{ID: "start", Group: "Server", Title: "Start", Help: "Start FoundryVTT (vttctl start).", argv: fixed("start")},
	{ID: "restart", Group: "Server", Title: "Restart", Help: "Stop and start everything; applies .env changes (vttctl restart).", Warning: offline, argv: fixed("restart")},
	{ID: "reload", Group: "Server", Title: "Reload FoundryVTT", Help: "Restart only the Node.js process (vttctl reload).", argv: fixed("reload")},
	{ID: "stop", Group: "Server", Title: "Stop", Danger: true, Help: "Stop FoundryVTT, nginx and this page (vttctl stop).",
		Warning: "This page goes offline too. Start again with `vttctl start` on the server.", argv: fixed("stop")},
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
		Params: []Param{{Name: "version", Label: "Version", Kind: KindVersion, Required: true}},
		argv:   func(p map[string]string) []string { return []string{"upgrade", p["version"]} },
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
		Params: []Param{
			{Name: "file", Label: "Backup", Kind: KindBackup, Required: true},
			{Name: "to", Label: "FoundryVTT version (default: current)", Kind: KindVersion},
			{Name: "backup_first", Label: "Back up the current data first", Kind: KindBool},
		},
		argv: func(p map[string]string) []string {
			a := []string{"restore", p["file"]}
			if p["to"] != "" {
				a = append(a, "--to", p["to"])
			}
			if p["backup_first"] == "true" {
				a = append(a, "--backup-first")
			}
			return a
		},
		title: func(p map[string]string) string {
			if p["to"] != "" {
				return "Restore " + p["file"] + " into " + p["to"]
			}
			return "Restore " + p["file"]
		}},
	{ID: "restoredev", Group: "Backups", Title: "Restore into dev", Danger: true, DevOnly: true, Help: "vttctl restoredev.",
		Params: []Param{{Name: "file", Label: "Backup", Kind: KindBackup, Required: true}},
		argv:   func(p map[string]string) []string { return []string{"restoredev", p["file"]} },
		title:  func(p map[string]string) string { return "Restore " + p["file"] + " into dev" }},
	{ID: "backup-delete", Group: "Backups", Title: "Delete backup", Danger: true,
		Params: []Param{{Name: "file", Label: "Backup", Kind: KindBackup, Required: true}},
		argv:   func(p map[string]string) []string { return []string{"backup", "--cleanup", p["file"]} },
		title:  func(p map[string]string) string { return "Delete backup " + p["file"] }},
	{ID: "backup-password", Group: "Backups", Title: "New /backups password", Help: "Generate a random password for the /backups page; it is printed in the job log.",
		argv: fixed("backup", "password", "--generate")},

	// Settings.
	{ID: "config-set", Group: "Settings", Title: "Save settings", Help: "Write .env (vttctl config set); restart to apply.",
		Params: []Param{{Name: "*", Label: ".env keys", Kind: KindSettings, Required: true}}},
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

var versionRe = regexp.MustCompile(`^\d{1,3}\.\d{1,5}$`)

// check validates params against the action's declared inputs.
func (a Action) check(p map[string]string, backupsDir string) error {
	if len(a.Params) == 1 && a.Params[0].Kind == KindSettings {
		return checkSettings(p)
	}
	allowed := map[string]Param{}
	for _, d := range a.Params {
		allowed[d.Name] = d
	}
	for k := range p {
		if _, ok := allowed[k]; !ok {
			return fmt.Errorf("%s: unexpected parameter %q", a.ID, k)
		}
	}
	for _, d := range a.Params {
		v := strings.TrimSpace(p[d.Name])
		p[d.Name] = v
		if v == "" {
			if d.Required {
				return fmt.Errorf("%s is required", d.Label)
			}
			continue
		}
		switch d.Kind {
		case KindVersion:
			if !versionRe.MatchString(v) {
				return fmt.Errorf("%s: %q must look like 13.351", d.Label, v)
			}
		case KindBackup:
			if err := ValidName(v); err != nil {
				return err
			}
			if _, err := os.Stat(filepath.Join(backupsDir, v)); err != nil { //nolint:gosec // ValidName-checked base name
				return fmt.Errorf("backup %s not found", v)
			}
		case KindURL:
			u, err := url.Parse(v)
			if err != nil || u.Scheme != "https" || u.Host == "" || strings.ContainsAny(v, " \t\r\n") || len(v) > 4096 {
				return errors.New("the download URL must be an https:// timed URL")
			}
		case KindBool:
			if v != "true" && v != "false" {
				return fmt.Errorf("%s must be true or false", d.Label)
			}
		case KindInt:
			if n, err := strconv.Atoi(v); err != nil || n < 1 || n > 100000 {
				return fmt.Errorf("%s must be a number between 1 and 100000", d.Label)
			}
		}
	}
	return nil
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

// args builds the vttctl arguments. secret stores a download URL and
// returns the file to pass with --url-file.
func (a Action) args(p map[string]string, secret func(string) (string, error)) ([]string, error) {
	switch {
	case a.ID == "download":
		path, err := secret(p["url"])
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
