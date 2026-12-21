package docker

import (
	"io/fs"
	"regexp"
	"strings"
	"testing"

	"github.com/llozanos81/vttctl/assets"
	"github.com/llozanos81/vttctl/internal/traefik"
	"github.com/llozanos81/vttctl/internal/troubleshoot"
)

var digestRef = regexp.MustCompile(`^[a-z0-9./-]+:[A-Za-z0-9._-]+@sha256:[0-9a-f]{64}$`)

// Every image vttctl runs is pinned by digest, and the images used both in
// Go code and in the Compose files stay identical.
func TestImagesArePinned(t *testing.T) {
	if TraefikProfile != traefik.Profile {
		t.Errorf("TraefikProfile %q != traefik.Profile %q", TraefikProfile, traefik.Profile)
	}
	for _, img := range []string{BusyboxImage, AgentImage, traefik.Image, troubleshoot.ScreenshotImage} {
		if !digestRef.MatchString(img) {
			t.Errorf("%s is not pinned by digest", img)
		}
	}
	for _, name := range []string{"docker/docker-compose.yml", "docker/docker-compose-dev.yml"} {
		b, err := fs.ReadFile(assets.Home(), name)
		if err != nil {
			t.Fatal(err)
		}
		for _, line := range strings.Split(string(b), "\n") {
			line = strings.TrimSpace(line)
			img, ok := strings.CutPrefix(line, "image: ")
			if !ok || strings.HasPrefix(img, "foundryvtt:") {
				continue
			}
			if !digestRef.MatchString(img) {
				t.Errorf("%s: %s is not pinned by digest", name, img)
			}
			for _, want := range []string{BusyboxImage, AgentImage} {
				repo := want[:strings.Index(want, ":")]
				if strings.HasPrefix(img, repo+":") && img != want {
					t.Errorf("%s uses %s but Go code uses %s", name, img, want)
				}
			}
		}
	}
}
