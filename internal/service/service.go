// Package service renders the files that run vttctl as a service:
// FoundryVTT and everything around it (nginx, the login service, /admin,
// Traefik) start when the server boots and stop cleanly when it shuts
// down, and scheduled jobs keep the Cloudflare address list (and
// optionally vttctl itself) up to date.
//
// It supports systemd (Ubuntu, Debian, RHEL and clones, Fedora, Amazon
// Linux, openSUSE, Arch and most others) and OpenRC (Alpine, Gentoo).
package service

import (
	"bytes"
	"fmt"
	"regexp"
	"sort"
	"text/template"
)

// Unit names. They are installed in /etc/systemd/system.
const (
	Main          = "vttctl.service"
	CloudflareSvc = "vttctl-cloudflare.service"
	CloudflareTmr = "vttctl-cloudflare.timer"
	UpdateSvc     = "vttctl-update.service"
	UpdateTmr     = "vttctl-update.timer"
)

// Dir is where systemd units are installed on the host.
const Dir = "/etc/systemd/system"

// All lists every unit vttctl may install, for uninstalling.
var All = []string{Main, CloudflareSvc, CloudflareTmr, UpdateSvc, UpdateTmr}

// Timers are the timer units, enabled and started on install.
var Timers = []string{CloudflareTmr, UpdateTmr}

// Init systems.
const (
	Systemd = "systemd"
	OpenRC  = "openrc"
)

// OpenRC files: an init script and periodic jobs run by crond.
const (
	OpenRCScript     = "/etc/init.d/vttctl"
	OpenRCCloudflare = "/etc/periodic/daily/vttctl-cloudflare"
	OpenRCUpdate     = "/etc/periodic/weekly/vttctl-update"
)

// OpenRCAll lists every OpenRC file vttctl may install.
var OpenRCAll = []string{OpenRCScript, OpenRCCloudflare, OpenRCUpdate}

// File is one file to install on the host.
type File struct {
	// Name is the file name in ~/.vttctl/systemd; Dest its path on the
	// host.
	Name, Dest string
	Mode       string
	Content    []byte
}

// Options describe the install.
type Options struct {
	// User is the login name of UID on the host (OpenRC runs vttctl with
	// su, which needs it).
	User string
	// Home is the vttctl home and Binary its vttctl (~/.vttctl/bin/vttctl).
	Home, Binary string
	// UID and GID run vttctl; DockerGID owns the Docker socket.
	UID, GID, DockerGID int
	// AutoUpdate adds a weekly `vttctl self-update`.
	AutoUpdate bool
}

// systemd unit files have their own quoting rules: allow only plain paths.
var pathRe = regexp.MustCompile(`^/[A-Za-z0-9._/+-]+$`)

const header = "# Managed by vttctl (`vttctl service install`); `vttctl service uninstall` removes it.\n"

var units = map[string]*template.Template{
	Main: template.Must(template.New(Main).Parse(header + `[Unit]
Description=FoundryVTT managed by vttctl (nginx, login service, /admin)
Documentation=https://github.com/llozanos81/vttctl
Requires=docker.service
After=docker.service network-online.target
Wants=network-online.target

[Service]
Type=oneshot
RemainAfterExit=yes
User={{.UID}}
Group={{.GID}}
SupplementaryGroups={{.DockerGID}}
Environment=VTTCTL_NO_DELEGATE=1
ExecStart={{.Binary}} --home {{.Home}} --yes start
ExecReload={{.Binary}} --home {{.Home}} --yes refresh
# Stops FoundryVTT cleanly (worlds are saved) before Docker shuts down.
ExecStop={{.Binary}} --home {{.Home}} --yes stop
TimeoutStartSec=15min
TimeoutStopSec=5min

[Install]
WantedBy=multi-user.target
`)),
	CloudflareSvc: template.Must(template.New(CloudflareSvc).Parse(header + `[Unit]
Description=Update the Cloudflare addresses allowed by vttctl (CLOUDFLARE_ONLY)
Requires=docker.service
After=docker.service network-online.target
Wants=network-online.target

[Service]
Type=oneshot
User={{.UID}}
Group={{.GID}}
SupplementaryGroups={{.DockerGID}}
Environment=VTTCTL_NO_DELEGATE=1
ExecStart={{.Binary}} --home {{.Home}} --yes cloudflare update --if-enabled
`)),
	CloudflareTmr: template.Must(template.New(CloudflareTmr).Parse(header + `[Unit]
Description=Daily update of the Cloudflare addresses allowed by vttctl

[Timer]
OnCalendar=daily
RandomizedDelaySec=1h
Persistent=true

[Install]
WantedBy=timers.target
`)),
	UpdateSvc: template.Must(template.New(UpdateSvc).Parse(header + `[Unit]
Description=Upgrade vttctl and /admin to the latest release
Requires=docker.service
After=docker.service network-online.target
Wants=network-online.target

[Service]
Type=oneshot
User={{.UID}}
Group={{.GID}}
SupplementaryGroups={{.DockerGID}}
Environment=VTTCTL_NO_DELEGATE=1
ExecStart={{.Binary}} --home {{.Home}} --yes self-update
`)),
	UpdateTmr: template.Must(template.New(UpdateTmr).Parse(header + `[Unit]
Description=Weekly upgrade of vttctl to the latest release

[Timer]
OnCalendar=weekly
RandomizedDelaySec=6h
Persistent=true

[Install]
WantedBy=timers.target
`)),
}

var userRe = regexp.MustCompile(`^[a-z_][a-z0-9_.-]{0,31}$`)

var openrcScript = template.Must(template.New("openrc").Parse(`#!/sbin/openrc-run
` + header + `
description="FoundryVTT managed by vttctl (nginx, login service, /admin)"

depend() {
	need docker
	after net
}

start() {
	ebegin "Starting FoundryVTT (vttctl)"
	su -s /bin/sh -c 'VTTCTL_NO_DELEGATE=1 {{.Binary}} --home {{.Home}} --yes start' {{.User}}
	eend $?
}

stop() {
	# Stops FoundryVTT cleanly (worlds are saved) before Docker shuts down.
	ebegin "Stopping FoundryVTT (vttctl)"
	su -s /bin/sh -c 'VTTCTL_NO_DELEGATE=1 {{.Binary}} --home {{.Home}} --yes stop' {{.User}}
	eend $?
}

reload() {
	ebegin "Applying vttctl (refresh)"
	su -s /bin/sh -c 'VTTCTL_NO_DELEGATE=1 {{.Binary}} --home {{.Home}} --yes refresh' {{.User}}
	eend $?
}
`))

var openrcPeriodic = template.Must(template.New("periodic").Parse(`#!/bin/sh
` + header + `exec su -s /bin/sh -c 'VTTCTL_NO_DELEGATE=1 {{.Binary}} --home {{.Home}} --yes {{.Args}}' {{.User}}
`))

type periodicJob struct{ name, dest, args string }

// RenderOpenRC returns the OpenRC init script and crond periodic jobs.
func RenderOpenRC(o Options) ([]File, error) {
	if err := o.check(); err != nil {
		return nil, err
	}
	if !userRe.MatchString(o.User) {
		return nil, fmt.Errorf("user name %q is not supported by the OpenRC service", o.User)
	}
	var b bytes.Buffer
	if err := openrcScript.Execute(&b, o); err != nil {
		return nil, err
	}
	files := []File{{Name: "vttctl", Dest: OpenRCScript, Mode: "0755", Content: b.Bytes()}}
	jobs := []periodicJob{{"vttctl-cloudflare", OpenRCCloudflare, "cloudflare update --if-enabled"}}
	if o.AutoUpdate {
		jobs = append(jobs, periodicJob{"vttctl-update", OpenRCUpdate, "self-update"})
	}
	for _, j := range jobs {
		var b bytes.Buffer
		if err := openrcPeriodic.Execute(&b, map[string]string{"Binary": o.Binary, "Home": o.Home, "User": o.User, "Args": j.args}); err != nil {
			return nil, err
		}
		files = append(files, File{Name: j.name, Dest: j.dest, Mode: "0755", Content: b.Bytes()})
	}
	return files, nil
}

func (o Options) check() error {
	for _, p := range []string{o.Home, o.Binary} {
		if !pathRe.MatchString(p) {
			return fmt.Errorf("%q: the vttctl home must be a plain path (letters, digits, '.', '_', '+', '-', '/') to run as a service", p)
		}
	}
	if o.UID < 0 || o.GID < 0 || o.DockerGID < 0 {
		return fmt.Errorf("invalid user %d:%d or Docker group %d", o.UID, o.GID, o.DockerGID)
	}
	return nil
}

// RenderSystemd returns the systemd units as files.
func RenderSystemd(o Options) ([]File, error) {
	m, err := Render(o)
	if err != nil {
		return nil, err
	}
	var files []File
	for _, n := range Names(m) {
		files = append(files, File{Name: n, Dest: Dir + "/" + n, Mode: "0644", Content: m[n]})
	}
	return files, nil
}

// Render returns the systemd units to install, by name.
func Render(o Options) (map[string][]byte, error) {
	if err := o.check(); err != nil {
		return nil, err
	}
	names := []string{Main, CloudflareSvc, CloudflareTmr}
	if o.AutoUpdate {
		names = append(names, UpdateSvc, UpdateTmr)
	}
	out := map[string][]byte{}
	for _, n := range names {
		var b bytes.Buffer
		if err := units[n].Execute(&b, o); err != nil {
			return nil, err
		}
		out[n] = b.Bytes()
	}
	return out, nil
}

// Names returns the keys of a Render result in a stable order.
func Names(m map[string][]byte) []string {
	out := make([]string, 0, len(m))
	for n := range m {
		out = append(out, n)
	}
	sort.Strings(out)
	return out
}
