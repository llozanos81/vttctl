package docker

import (
	"bytes"
	"context"
	"sort"
	"strconv"
	"strings"

	"github.com/llozanos81/vttctl/internal/execx"
)

// ComposeProjectLabel and ComposeServiceLabel are the labels Docker
// Compose puts on every container.
const (
	ComposeProjectLabel = "com.docker.compose.project"
	ComposeServiceLabel = "com.docker.compose.service"
)

// LogContainer is a vttctl Compose container: /admin lists it on the
// dashboard and shows its output in the Logs tab.
type LogContainer struct {
	Project string `json:"project"`
	Service string `json:"service"`
	ID      string `json:"-"`
	State   string `json:"state"`
	Status  string `json:"status"`
}

// ContainerLogs lists the containers of the production and development
// projects and reads their logs.
type ContainerLogs struct{ C *Client }

// Containers returns vttctl's Compose containers, production first, then
// by service. Other projects' containers are never included.
func (l ContainerLogs) Containers(ctx context.Context) ([]LogContainer, error) {
	out, err := l.C.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{
		"ps", "-a", "--filter", "label=" + ComposeProjectLabel,
		"--format", `{{.ID}}\t{{.Label "` + ComposeProjectLabel + `"}}\t{{.Label "` + ComposeServiceLabel + `"}}\t{{.State}}\t{{.Status}}`,
	}})
	if err != nil {
		return nil, err
	}
	var cs []LogContainer
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		f := strings.Split(line, "\t")
		if len(f) != 5 || (f[1] != ProdProject && f[1] != DevProject) {
			continue
		}
		cs = append(cs, LogContainer{ID: f[0], Project: f[1], Service: f[2], State: f[3], Status: f[4]})
	}
	sort.SliceStable(cs, func(a, b int) bool {
		if cs[a].Project != cs[b].Project {
			return cs[a].Project == ProdProject
		}
		return cs[a].Service < cs[b].Service
	})
	return cs, nil
}

// Logs returns the last tail lines of a container's stdout and stderr,
// with Docker's timestamps.
func (l ContainerLogs) Logs(ctx context.Context, id string, tail int) (string, error) {
	var b bytes.Buffer
	err := l.C.Runner.Run(ctx, execx.Cmd{Name: "docker", Args: []string{"logs", "--timestamps", "--tail", strconv.Itoa(tail), id}, Stdout: &b, Stderr: &b})
	return b.String(), err
}
