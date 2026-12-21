//go:build e2e

package e2e

import (
	"crypto/sha256"
	"encoding/hex"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/llozanos81/vttctl/internal/docker"
)

// distroImages are the distributions vttctl claims to support, oldest and
// newest of each family. VTTCTL_E2E_DISTROS overrides the list
// (comma-separated image references).
var distroImages = []string{
	"ubuntu:20.04", "ubuntu:26.04",
	"debian:13",
	"centos:7",
	"rockylinux/rockylinux:10", "almalinux:9", "oraclelinux:9",
	"amazonlinux:2023",
	"fedora:43",
	"opensuse/leap:16.0", "opensuse/tumbleweed",
	"archlinux:latest",
	"alpine:3.23",
}

// distroScript installs vttctl with install.sh from the mirror and prints
// `vttctl status`. Debian and Ubuntu images get curl from apt (as a
// real host has); others without curl/wget or sha256sum borrow busybox's.
// (Test code in a throwaway container, not vttctl.)
const distroScript = `set -e
if ! command -v curl >/dev/null 2>&1 && ! command -v wget >/dev/null 2>&1; then
  if command -v apt-get >/dev/null 2>&1; then
    apt-get update -qq >/dev/null && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq curl >/dev/null
  else
    ln -s /tools/busybox /usr/local/bin/wget
  fi
fi
command -v sha256sum >/dev/null 2>&1 || ln -s /tools/busybox /usr/local/bin/sha256sum
VTTCTL_DOWNLOAD_URL=http://vttctl-mirror:8080 VTTCTL_VERIFY=skip PREFIX=/usr/local/bin sh /tools/install.sh
mkdir -p "$HOME/.vttctl"
cp /tools/dotenv.example "$HOME/.vttctl/.env"
vttctl status
`

// TestDistros runs the real install.sh and `vttctl status` on every
// supported distribution, in containers of a throwaway Docker-in-Docker
// daemon. It needs no FoundryVTT release.
func TestDistros(t *testing.T) {
	images := distroImages
	if v := os.Getenv("VTTCTL_E2E_DISTROS"); v != "" {
		images = strings.Split(v, ",")
	}
	e := setup(t)
	tools := filepath.Join(e.work, "tools")
	mirror := filepath.Join(e.work, "mirror")
	for _, d := range []string{tools, mirror} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatal(err)
		}
	}
	asset := "vttctl_linux_" + runtime.GOARCH
	b, err := os.ReadFile(e.bin)
	if err != nil {
		t.Fatal(err)
	}
	sum := sha256.Sum256(b)
	if err := os.WriteFile(filepath.Join(mirror, asset), b, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(mirror, "checksums.txt"), []byte(hex.EncodeToString(sum[:])+"  "+asset+"\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	for _, f := range []string{"install.sh", "dotenv.example"} {
		data, err := os.ReadFile(filepath.Join(repoRoot(t), f))
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(tools, f), data, 0o644); err != nil {
			t.Fatal(err)
		}
	}

	// A static busybox for images without curl/wget, and a mirror server.
	e.mustDocker("network", "create", "vttctl-distros")
	// The musl build of busybox is static: it runs on any glibc.
	const staticBusybox = "busybox:1.37.0-musl"
	e.mustDocker("pull", "-q", docker.BusyboxImage)
	e.mustDocker("pull", "-q", staticBusybox)
	cid := strings.TrimSpace(e.mustDocker("create", staticBusybox))
	e.mustDocker("cp", cid+":/bin/busybox", filepath.Join(tools, "busybox"))
	e.mustDocker("rm", cid)
	e.mustDocker("run", "-d", "--name", "vttctl-mirror", "--network", "vttctl-distros", "-v", mirror+":/www:ro",
		docker.BusyboxImage, "httpd", "-f", "-p", "8080", "-h", "/www")

	for _, image := range images {
		t.Run(strings.NewReplacer("/", "_", ":", "-").Replace(image), func(t *testing.T) {
			e.t = t
			if strings.HasPrefix(image, "archlinux") && runtime.GOARCH != "amd64" {
				t.Skip("Arch Linux publishes amd64 images only")
			}
			if out, err := e.docker("pull", "-q", image); err != nil {
				if strings.Contains(out, "not found") || strings.Contains(out, "manifest unknown") {
					t.Skipf("image %s is not published: %s", image, strings.TrimSpace(out))
				}
				t.Fatalf("pull %s: %v\n%s", image, err, out)
			}
			defer func() { _, _ = e.docker("rmi", "-f", image) }()
			out, err := e.docker("run", "--rm", "--network", "vttctl-distros", "-e", "HOME=/root",
				"-v", tools+":/tools:ro", "--entrypoint", "sh", image, "-c", distroScript)
			if err != nil {
				t.Fatalf("install on %s: %v\n%s", image, err, out)
			}
			if !strings.Contains(out, "[supported]") {
				t.Errorf("%s is not reported as supported:\n%s", image, out)
			}
			for _, line := range strings.Split(out, "\n") {
				if strings.HasPrefix(line, "OS:") {
					t.Logf("%s → %s", image, strings.TrimSpace(line))
				}
			}
		})
	}
	e.t = t
}
