package docker

import (
	"context"
	"encoding/base64"
	"errors"
	"reflect"
	"strings"
	"testing"

	"github.com/llozanos81/vttctl/internal/config"
	"github.com/llozanos81/vttctl/internal/execx"
)

func client(f *execx.Fake) *Client {
	cfg := config.Defaults()
	cfg.DefaultVer = "13.346"
	cfg.FoundryUID, cfg.FoundryGID = 1001, 1002
	return &Client{Runner: f, Paths: config.Paths{Home: "/h"}, Cfg: cfg}
}

func TestVarsContract(t *testing.T) {
	cfg := config.Defaults()
	cfg.Hostname, cfg.Domain, cfg.PublicProdPort = "vtt", "example.com", 443
	raw, err := base64.StdEncoding.DecodeString(Vars(cfg))
	if err != nil {
		t.Fatal(err)
	}
	if want := "FQDN=vtt.example.com\nPROXY_PORT=443\nUPNP=false\nPROXY_SSL=false\n"; string(raw) != want {
		t.Errorf("VARS = %q, want %q", raw, want)
	}
	cfg.SSLEnabled = true
	raw, _ = base64.StdEncoding.DecodeString(Vars(cfg))
	if want := "FQDN=vtt.example.com\nPROXY_PORT=443\nUPNP=false\nPROXY_SSL=true\n"; string(raw) != want {
		t.Errorf("VARS = %q, want %q", raw, want)
	}
}

func TestComposeUsesProjectFileAndEnv(t *testing.T) {
	f := execx.NewFake()
	c := client(f)
	if err := c.Compose(context.Background(), false, "up", "-d"); err != nil {
		t.Fatal(err)
	}
	if err := c.Compose(context.Background(), true, "stop"); err != nil {
		t.Fatal(err)
	}
	got := f.Commands()
	want := []string{
		"docker compose -p foundryvtt_prod -f /h/docker/docker-compose.yml up -d",
		"docker compose -p foundryvtt_dev -f /h/docker/docker-compose-dev.yml stop",
	}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("commands:\n%q\nwant\n%q", got, want)
	}
	env := strings.Join(f.Calls[0].Cmd.Env, "\n")
	for _, kv := range []string{"TAG=13.346", "FOUNDRY_UID=1001", "FOUNDRY_GID=1002", "NGINX_PROD_PORT=30000", "VARS="} {
		if !strings.Contains(env, kv) {
			t.Errorf("compose env misses %s:\n%s", kv, env)
		}
	}
}

func TestContainerFirstID(t *testing.T) {
	f := execx.NewFake().On("docker ps", execx.Response{Stdout: "abc\ndef\n"})
	id, err := client(f).Container(context.Background(), ProdProject, AppService)
	if err != nil || id != "abc" {
		t.Fatalf("Container = %q, %v", id, err)
	}
	cmd := f.Commands()[0]
	for _, s := range []string{"label=com.docker.compose.project=foundryvtt_prod", "label=com.docker.compose.service=app"} {
		if !strings.Contains(cmd, s) {
			t.Errorf("%q misses %s", cmd, s)
		}
	}
}

func TestImageVersionsSkipsUntagged(t *testing.T) {
	f := execx.NewFake().On("docker image ls", execx.Response{Stdout: "13.346\n<none>\n11.315\n"})
	got, err := client(f).ImageVersions(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if want := []string{"11.315", "13.346"}; !reflect.DeepEqual(got, want) {
		t.Errorf("ImageVersions = %v, want %v", got, want)
	}
}

func TestEnsureVolumeAndNetwork(t *testing.T) {
	ctx := context.Background()
	missing := errors.New("no such object")

	f := execx.NewFake()
	created, err := client(f).EnsureVolume(ctx, "v")
	if err != nil || created {
		t.Errorf("existing volume: created=%v err=%v", created, err)
	}

	f = execx.NewFake().On("docker volume inspect", execx.Response{Err: missing})
	created, err = client(f).EnsureVolume(ctx, "v")
	if err != nil || !created {
		t.Errorf("missing volume: created=%v err=%v", created, err)
	}
	if _, ok := f.Find("docker volume create v"); !ok {
		t.Error("volume was not created")
	}

	f = execx.NewFake().On("docker network inspect", execx.Response{Err: missing})
	created, err = client(f).EnsureNetwork(ctx, Network)
	if err != nil || !created {
		t.Errorf("missing network: created=%v err=%v", created, err)
	}
}

func TestBuildSortsArgs(t *testing.T) {
	f := execx.NewFake()
	err := client(f).Build(context.Background(), "/h/FoundryVTT/Dockerfile", "/h/FoundryVTT", Image("13.346"),
		map[string]string{"TIMEZONE": "UTC", "BUILD_VER": "13.346"})
	if err != nil {
		t.Fatal(err)
	}
	want := "docker build --build-arg BUILD_VER=13.346 --build-arg TIMEZONE=UTC -f /h/FoundryVTT/Dockerfile -t foundryvtt:13.346 /h/FoundryVTT"
	if got := f.Commands()[0]; got != want {
		t.Errorf("build:\n%s\nwant\n%s", got, want)
	}
}

func TestRunBusyboxInteractiveOnlyWithStdin(t *testing.T) {
	f := execx.NewFake()
	c := client(f)
	ctx := context.Background()
	if err := c.RunBusybox(ctx, []string{"vol:/data:ro"}, nil, nil, "ls", "/data"); err != nil {
		t.Fatal(err)
	}
	if err := c.RunBusybox(ctx, []string{"vol:/data"}, strings.NewReader("x"), nil, "tar", "-xf", "-"); err != nil {
		t.Fatal(err)
	}
	cmds := f.Commands()
	if strings.Contains(cmds[0], " -i ") || !strings.Contains(cmds[1], " -i ") {
		t.Errorf("-i flag handling wrong:\n%s\n%s", cmds[0], cmds[1])
	}
	if !strings.Contains(cmds[0], BusyboxImage+" ls /data") {
		t.Errorf("unexpected busybox command %q", cmds[0])
	}
	if string(f.Calls[1].Stdin) != "x" {
		t.Errorf("stdin not streamed: %q", f.Calls[1].Stdin)
	}
}

func TestShellUsesWorkdirNotShellString(t *testing.T) {
	f := execx.NewFake()
	if err := client(f).Shell(context.Background(), "abc", ContainerHome); err != nil {
		t.Fatal(err)
	}
	if got, want := f.Commands()[0], "docker exec -it -w /home/foundry abc /bin/ash -l"; got != want {
		t.Errorf("Shell = %q, want %q", got, want)
	}
}
