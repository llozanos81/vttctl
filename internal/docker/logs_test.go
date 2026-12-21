package docker

import (
	"context"
	"strings"
	"testing"

	"github.com/llozanos81/vttctl/internal/execx"
)

func TestContainerLogs(t *testing.T) {
	ps := "abc\tfoundryvtt_prod\tapp\trunning\tUp 2 hours\n" +
		"def\tfoundryvtt_dev\tweb\texited\tExited (0) 1 day ago\n" +
		"zzz\tsomeone_else\tdb\trunning\tUp 1 hour\n" +
		"ghi\tfoundryvtt_prod\tweb\trunning\tUp 2 hours\n"
	f := execx.NewFake().
		On("docker ps -a --filter label=com.docker.compose.project", execx.Response{Stdout: ps}).
		On("docker logs --timestamps --tail 200 abc", execx.Response{Stdout: "out\nerr\n"})
	l := ContainerLogs{C: client(f)}
	cs, err := l.Containers(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	var got []string
	for _, c := range cs {
		got = append(got, c.Project+"/"+c.Service+"/"+c.ID+"/"+c.State+"/"+c.Status)
	}
	// Other projects are never listed; production first, by service.
	if strings.Join(got, " ") != "foundryvtt_prod/app/abc/running/Up 2 hours foundryvtt_prod/web/ghi/running/Up 2 hours foundryvtt_dev/web/def/exited/Exited (0) 1 day ago" {
		t.Errorf("containers = %v", got)
	}
	text, err := l.Logs(context.Background(), "abc", 200)
	if err != nil || !strings.Contains(text, "out") || !strings.Contains(text, "err") {
		t.Errorf("logs = %q, %v", text, err)
	}
}
