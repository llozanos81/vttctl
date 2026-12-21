package docker

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/execx"
)

// AgentImage runs the vttctl agent and admin jobs. It provides the docker
// CLI and Compose plugin that vttctl drives.
const AgentImage = "docker:29.10.2-cli@sha256:cc8dfc3346c62e18fef4a763004e6a4a09edbe23c2796b5a531bc416fea27439"

// Job labels identify admin job containers.
const (
	JobLabel       = "io.vttctl.job"
	JobActionLabel = "io.vttctl.action"
	JobTitleLabel  = "io.vttctl.title"
)

// JobInfo describes an admin job container.
type JobInfo struct {
	ID       string    `json:"id"`
	Action   string    `json:"action"`
	Title    string    `json:"title"`
	State    string    `json:"state"` // running, done, failed
	ExitCode int       `json:"exitCode"`
	Created  time.Time `json:"created"`
	Status   string    `json:"status"`
}

// Jobs runs vttctl commands in detached containers, so they survive
// restarts of nginx and of the agent that started them.
type Jobs struct {
	C *Client
	// Keep is how many finished job containers to keep.
	Keep int
}

func jobName(id string) string { return "vttctl-job-" + id }

// Start runs `vttctl --home <home> -y <args...>` in a new job container.
func (j Jobs) Start(ctx context.Context, id, action, title string, args []string) error {
	home := j.C.Paths.Home
	sock := Socket()
	flags := []string{
		"run", "-d", "--name", jobName(id),
		"--label", JobLabel + "=" + id,
		"--label", JobActionLabel + "=" + action,
		"--label", JobTitleLabel + "=" + title,
		// Host networking: downloads work and `status` reaches nginx on
		// localhost:NGINX_PROD_PORT like the CLI on the host does.
		"--network", "host",
		"--user", strconv.Itoa(os.Getuid()) + ":" + strconv.Itoa(os.Getgid()),
		"--group-add", strconv.FormatUint(uint64(socketGID(sock)), 10),
		"-e", "DOCKER_CONFIG=/tmp/.docker",
		"-e", "VTTCTL_DOCKER_SOCKET=" + sock,
		"-e", "VTTCTL_DOCKER_GID=" + strconv.FormatUint(uint64(socketGID(sock)), 10),
		"-v", sock + ":/var/run/docker.sock",
		"-v", home + ":" + home,
		// Report the host OS, not the job image's, in `vttctl status`.
		"-v", "/etc/os-release:/run/host-os-release:ro",
		"-e", "VTTCTL_HOST_OS_RELEASE=/run/host-os-release",
		"--entrypoint", home + "/bin/vttctl",
		AgentImage,
		"--home", home, "-y",
	}
	_, err := j.C.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: append(flags, args...)})
	if err != nil {
		return fmt.Errorf("start job: %w", err)
	}
	return nil
}

type psLine struct {
	Names     string `json:"Names"`
	Labels    string `json:"Labels"`
	State     string `json:"State"`
	Status    string `json:"Status"`
	CreatedAt string `json:"CreatedAt"`
}

func parseLabels(s string) map[string]string {
	m := map[string]string{}
	for _, kv := range strings.Split(s, ",") {
		if k, v, ok := strings.Cut(kv, "="); ok {
			m[k] = v
		}
	}
	return m
}

// List returns job containers, newest first.
func (j Jobs) List(ctx context.Context) ([]JobInfo, error) {
	out, err := j.C.Runner.Output(ctx, execx.Cmd{Name: "docker", Args: []string{
		"ps", "-a", "--no-trunc", "--filter", "label=" + JobLabel, "--format", "{{json .}}",
	}})
	if err != nil {
		return nil, err
	}
	var jobs []JobInfo
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		if line == "" {
			continue
		}
		var p psLine
		if err := json.Unmarshal([]byte(line), &p); err != nil {
			return nil, fmt.Errorf("parse docker ps: %w", err)
		}
		l := parseLabels(p.Labels)
		info := JobInfo{ID: l[JobLabel], Action: l[JobActionLabel], Title: l[JobTitleLabel], Status: p.Status}
		// "2026-12-20 15:10:05 +0000 UTC"
		if t, err := time.Parse("2006-01-02 15:04:05 -0700 MST", p.CreatedAt); err == nil {
			info.Created = t
		}
		switch p.State {
		case "running", "created", "restarting":
			info.State = "running"
		default:
			info.ExitCode = exitCode(p.Status)
			info.State = "done"
			if info.ExitCode != 0 {
				info.State = "failed"
			}
		}
		jobs = append(jobs, info)
	}
	sort.Slice(jobs, func(a, b int) bool { return jobs[a].ID > jobs[b].ID })
	return jobs, nil
}

// exitCode parses "Exited (3) 2 minutes ago".
func exitCode(status string) int {
	_, rest, ok := strings.Cut(status, "(")
	if !ok {
		return -1
	}
	n, err := strconv.Atoi(strings.SplitN(rest, ")", 2)[0])
	if err != nil {
		return -1
	}
	return n
}

// Logs returns a job's combined output: from its container, or from
// ~/.vttctl/logs/jobs/<id>.log once the container was pruned.
func (j Jobs) Logs(ctx context.Context, id string) (string, error) {
	var b bytes.Buffer
	err := j.C.Runner.Run(ctx, execx.Cmd{Name: "docker", Args: []string{"logs", "--tail", "2000", jobName(id)}, Stdout: &b, Stderr: &b})
	if err != nil {
		if saved, rerr := os.ReadFile(j.logPath(id)); rerr == nil {
			return string(saved), nil
		}
	}
	return b.String(), err
}

func (j Jobs) logPath(id string) string { return filepath.Join(j.C.Paths.JobLogs(), id+".log") }

// MaxJobLogs is how many saved job logs ~/.vttctl/logs/jobs keeps.
const MaxJobLogs = 500

// saveLog writes a finished job's output under ~/.vttctl/logs/jobs, so it
// outlives its container.
func (j Jobs) saveLog(ctx context.Context, job JobInfo) error {
	var b bytes.Buffer
	if err := j.C.Runner.Run(ctx, execx.Cmd{Name: "docker", Args: []string{"logs", jobName(job.ID)}, Stdout: &b, Stderr: &b}); err != nil {
		return fmt.Errorf("logs of job %s: %w", job.ID, err)
	}
	if err := os.MkdirAll(j.C.Paths.JobLogs(), 0o755); err != nil {
		return err
	}
	head := fmt.Sprintf("# job %s: %s (%s), %s, exit code %d, started %s\n",
		job.ID, job.Title, job.Action, job.State, job.ExitCode, job.Created.Format(time.RFC3339))
	return config.WriteFileAtomic(j.logPath(job.ID), append([]byte(head), b.Bytes()...), 0o640)
}

// trimLogs keeps the newest MaxJobLogs saved job logs.
func (j Jobs) trimLogs() {
	entries, err := os.ReadDir(j.C.Paths.JobLogs())
	if err != nil {
		return
	}
	type file struct {
		name string
		mod  time.Time
	}
	var files []file
	for _, e := range entries {
		if info, err := e.Info(); err == nil && strings.HasSuffix(e.Name(), ".log") {
			files = append(files, file{e.Name(), info.ModTime()})
		}
	}
	if len(files) <= MaxJobLogs {
		return
	}
	sort.Slice(files, func(a, b int) bool { return files[a].mod.After(files[b].mod) })
	for _, f := range files[MaxJobLogs:] {
		_ = os.Remove(filepath.Join(j.C.Paths.JobLogs(), f.name))
	}
}

// Prune removes finished jobs beyond the newest Keep.
func (j Jobs) Prune(ctx context.Context) error {
	jobs, err := j.List(ctx)
	if err != nil {
		return err
	}
	keep := j.Keep
	if keep <= 0 {
		keep = 30
	}
	finished := 0
	for _, job := range jobs {
		if job.State == "running" {
			continue
		}
		finished++
		if finished > keep {
			// Keep the output: a container that cannot be saved stays.
			if err := j.saveLog(ctx, job); err != nil {
				return err
			}
			if err := j.C.RemoveContainer(ctx, jobName(job.ID)); err != nil {
				return err
			}
		}
	}
	j.trimLogs()
	return nil
}
