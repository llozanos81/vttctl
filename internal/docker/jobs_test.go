package docker

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/llozanos81/vttctl/internal/execx"
)

func TestJobStartArgv(t *testing.T) {
	t.Setenv("VTTCTL_DOCKER_SOCKET", "/run/user/1000/docker.sock")
	t.Setenv("VTTCTL_DOCKER_GID", "998")
	f := execx.NewFake()
	j := Jobs{C: client(f)}
	if err := j.Start(context.Background(), "20261220-150000-abcdef", "build", "Build 13.351", []string{"build", "13.351"}); err != nil {
		t.Fatal(err)
	}
	cmd := f.Commands()[0]
	for _, want := range []string{
		"docker run -d --name vttctl-job-20261220-150000-abcdef",
		"--label io.vttctl.job=20261220-150000-abcdef",
		"--label io.vttctl.action=build",
		"--network host",
		"--group-add 998",
		"-v /run/user/1000/docker.sock:/var/run/docker.sock",
		"-v /h:/h",
		"--entrypoint /h/bin/vttctl " + AgentImage + " --home /h -y build 13.351",
	} {
		if !strings.Contains(cmd, want) {
			t.Errorf("job command misses %q:\n%s", want, cmd)
		}
	}
}

func TestJobListAndPrune(t *testing.T) {
	ps := strings.Join([]string{
		`{"Names":"vttctl-job-20261220-150000-aaaaaa","Labels":"io.vttctl.job=20261220-150000-aaaaaa,io.vttctl.action=build,io.vttctl.title=Build 13.351","State":"exited","Status":"Exited (0) 1 hour ago","CreatedAt":"2026-12-20 15:00:00 +0000 UTC"}`,
		`{"Names":"vttctl-job-20261220-160000-bbbbbb","Labels":"io.vttctl.job=20261220-160000-bbbbbb,io.vttctl.action=restore,io.vttctl.title=Restore x.tar","State":"exited","Status":"Exited (1) 5 minutes ago","CreatedAt":"2026-12-20 16:00:00 +0000 UTC"}`,
		`{"Names":"vttctl-job-20261220-170000-cccccc","Labels":"io.vttctl.job=20261220-170000-cccccc,io.vttctl.action=backup,io.vttctl.title=Create backup","State":"running","Status":"Up 3 seconds","CreatedAt":"2026-12-20 17:00:00 +0000 UTC"}`,
	}, "\n")
	f := execx.NewFake().On("docker ps -a", execx.Response{Stdout: ps}).
		On("docker logs vttctl-job-20261220-150000-aaaaaa", execx.Response{Stdout: "[INFO] * built\n"})
	c := client(f)
	c.Paths.Home = t.TempDir()
	j := Jobs{C: c, Keep: 1}
	jobs, err := j.List(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(jobs) != 3 || jobs[0].ID != "20261220-170000-cccccc" || jobs[0].State != "running" ||
		jobs[1].State != "failed" || jobs[1].ExitCode != 1 || jobs[2].State != "done" || jobs[2].Title != "Build 13.351" ||
		jobs[2].Created.Hour() != 15 {
		t.Fatalf("jobs = %+v", jobs)
	}
	if err := j.Prune(context.Background()); err != nil {
		t.Fatal(err)
	}
	if _, ok := f.Find("docker rm -f vttctl-job-20261220-150000-aaaaaa"); !ok {
		t.Errorf("oldest finished job not pruned: %q", f.Commands())
	}
	if _, ok := f.Find("docker rm -f vttctl-job-20261220-170000-cccccc"); ok {
		t.Error("running job pruned")
	}
	// The pruned job's output is kept under the home, and Logs falls back
	// to it once the container is gone.
	saved, err := os.ReadFile(filepath.Join(c.Paths.JobLogs(), "20261220-150000-aaaaaa.log"))
	if err != nil || !strings.Contains(string(saved), "Build 13.351 (build), done, exit code 0") || !strings.Contains(string(saved), "built") {
		t.Fatalf("saved log: %q %v", saved, err)
	}
	f.On("docker logs --tail 2000 vttctl-job-20261220-150000-aaaaaa", execx.Response{Err: errors.New("no such container")})
	if log, err := j.Logs(context.Background(), "20261220-150000-aaaaaa"); err != nil || !strings.Contains(log, "built") {
		t.Errorf("Logs after prune: %q %v", log, err)
	}
}
