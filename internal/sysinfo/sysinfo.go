// Package sysinfo gathers host facts (distribution, CPU, memory, network)
// from /etc and /proc, without external tools such as lsb_release or ip.
package sysinfo

import (
	"bufio"
	"context"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"runtime"
	"strconv"
	"strings"
	"time"
)

// Support levels.
const (
	Supported   = "supported"
	Unsupported = "unsupported"
	NotTested   = "not tested"
)

// supported lists tested releases per /etc/os-release ID. Versions are
// VERSION_ID, or its major version for the IDs in majorOnly.
var supported = map[string][]string{
	"ubuntu":        {"20.04", "22.04", "24.04", "26.04"},
	"debian":        {"10", "11", "12", "13"},
	"centos":        {"7"},
	"rocky":         {"8", "9", "10"},
	"almalinux":     {"8", "9", "10"},
	"rhel":          {"8", "9", "10"},
	"ol":            {"8", "9"},
	"amzn":          {"2023"},
	"fedora":        {"41", "42", "43"},
	"opensuse-leap": {"15", "16"},
	"alpine":        {"3.21", "3.22", "3.23"},
}

// majorOnly compares only the major version.
var majorOnly = map[string]bool{"centos": true, "rocky": true, "almalinux": true, "rhel": true, "ol": true, "opensuse-leap": true}

// rolling distributions have no release to compare: any is supported.
var rolling = map[string]bool{"arch": true, "opensuse-tumbleweed": true}

// OS describes the distribution.
type OS struct {
	ID         string // e.g. "ubuntu"
	Name       string // e.g. "Ubuntu"
	VersionID  string // e.g. "24.04"
	PrettyName string
}

// Info is the host summary printed by `vttctl status`.
type Info struct {
	OS       OS
	Arch     string
	Support  string
	CPUs     int
	RAM      string
	Iface    string
	LocalIP  string
	PublicIP string
}

// OSReleasePath is /etc/os-release, or the host's copy mounted into an
// admin job container (VTTCTL_HOST_OS_RELEASE).
func OSReleasePath() string {
	if p := os.Getenv("VTTCTL_HOST_OS_RELEASE"); p != "" {
		return p
	}
	return "/etc/os-release"
}

// ParseOSRelease parses /etc/os-release content.
func ParseOSRelease(r io.Reader) OS {
	var o OS
	sc := bufio.NewScanner(r)
	for sc.Scan() {
		k, v, ok := strings.Cut(sc.Text(), "=")
		if !ok {
			continue
		}
		v = strings.Trim(v, `"'`)
		switch k {
		case "ID":
			o.ID = strings.ToLower(v)
		case "NAME":
			o.Name = v
		case "VERSION_ID":
			o.VersionID = v
		case "PRETTY_NAME":
			o.PrettyName = v
		}
	}
	return o
}

// Arch returns the machine architecture in uname form.
func Arch() string {
	switch runtime.GOARCH {
	case "amd64":
		return "x86_64"
	case "arm64":
		return "aarch64"
	default:
		return runtime.GOARCH
	}
}

// SupportLevel rates a distribution release on an architecture. Releases
// older than the oldest supported one are unsupported; newer, untested
// releases and other distributions are "not tested".
func SupportLevel(o OS, arch string) string {
	if arch != "x86_64" && arch != "aarch64" {
		return Unsupported
	}
	if rolling[o.ID] {
		return Supported
	}
	versions, known := supported[o.ID]
	if !known {
		return NotTested
	}
	v := o.VersionID
	if majorOnly[o.ID] {
		v, _, _ = strings.Cut(v, ".")
	}
	if o.ID == "alpine" {
		// 3.22.1 -> 3.22
		if parts := strings.Split(v, "."); len(parts) > 2 {
			v = parts[0] + "." + parts[1]
		}
	}
	for _, s := range versions {
		if s == v {
			return Supported
		}
	}
	if compareDotted(v, versions[0]) < 0 {
		return Unsupported
	}
	return NotTested
}

func compareDotted(a, b string) int {
	as, bs := strings.Split(a, "."), strings.Split(b, ".")
	for i := 0; i < len(as) || i < len(bs); i++ {
		var x, y int
		if i < len(as) {
			x, _ = strconv.Atoi(as[i])
		}
		if i < len(bs) {
			y, _ = strconv.Atoi(bs[i])
		}
		if x != y {
			if x < y {
				return -1
			}
			return 1
		}
	}
	return 0
}

// MemTotal parses MemTotal from /proc/meminfo content as "15.5 GiB".
func MemTotal(r io.Reader) string {
	sc := bufio.NewScanner(r)
	for sc.Scan() {
		fields := strings.Fields(sc.Text())
		if len(fields) >= 2 && fields[0] == "MemTotal:" {
			kb, err := strconv.ParseFloat(fields[1], 64)
			if err != nil {
				break
			}
			return fmt.Sprintf("%.1f GiB", kb/1024/1024)
		}
	}
	return "N/A"
}

// DefaultRouteIface returns the interface of the IPv4 default route from
// /proc/net/route content.
func DefaultRouteIface(r io.Reader) string {
	sc := bufio.NewScanner(r)
	for sc.Scan() {
		f := strings.Fields(sc.Text())
		if len(f) >= 2 && f[1] == "00000000" {
			return f[0]
		}
	}
	return ""
}

// ifaceIPv4 returns the first IPv4 address of an interface.
func ifaceIPv4(name string) string {
	iface, err := net.InterfaceByName(name)
	if err != nil {
		return ""
	}
	addrs, err := iface.Addrs()
	if err != nil {
		return ""
	}
	for _, a := range addrs {
		if ipn, ok := a.(*net.IPNet); ok && ipn.IP.To4() != nil {
			return ipn.IP.String()
		}
	}
	return ""
}

// PublicIP asks an echo service for the host's public IPv4 address.
func PublicIP(ctx context.Context, client *http.Client, url string) string {
	ctx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil {
		return "N/A"
	}
	resp, err := client.Do(req)
	if err != nil {
		return "N/A"
	}
	defer resp.Body.Close()
	b, err := io.ReadAll(io.LimitReader(resp.Body, 64))
	if err != nil || resp.StatusCode != http.StatusOK {
		return "N/A"
	}
	ip := net.ParseIP(strings.TrimSpace(string(b)))
	if ip == nil {
		return "N/A"
	}
	return ip.String()
}

// Collect gathers Info from the running host. publicIPURL may be empty to
// skip the public address lookup.
func Collect(ctx context.Context, client *http.Client, publicIPURL string) Info {
	info := Info{Arch: Arch(), CPUs: runtime.NumCPU(), RAM: "N/A", PublicIP: "N/A"}
	if f, err := os.Open(OSReleasePath()); err == nil {
		info.OS = ParseOSRelease(f)
		_ = f.Close()
	}
	info.Support = SupportLevel(info.OS, info.Arch)
	if f, err := os.Open("/proc/meminfo"); err == nil {
		info.RAM = MemTotal(f)
		_ = f.Close()
	}
	if f, err := os.Open("/proc/net/route"); err == nil {
		info.Iface = DefaultRouteIface(f)
		_ = f.Close()
	}
	if info.Iface != "" {
		info.LocalIP = ifaceIPv4(info.Iface)
	}
	if publicIPURL != "" {
		info.PublicIP = PublicIP(ctx, client, publicIPURL)
	}
	return info
}
