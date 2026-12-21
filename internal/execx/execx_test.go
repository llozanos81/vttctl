package execx

import (
	"context"
	"reflect"
	"testing"
)

func TestTracedReportsCommands(t *testing.T) {
	f := NewFake().On("docker ps", Response{Stdout: "id\n"})
	var lines []string
	r := Traced{Runner: f, Log: func(l string) { lines = append(lines, l) }}
	ctx := context.Background()
	if err := r.Run(ctx, Cmd{Name: "docker", Args: []string{"compose", "up"}, Env: []string{"VARS=secret"}}); err != nil {
		t.Fatal(err)
	}
	out, err := r.Output(ctx, Cmd{Name: "docker", Args: []string{"ps"}})
	if err != nil || string(out) != "id\n" {
		t.Fatalf("Output = %q, %v", out, err)
	}
	if want := []string{"docker compose up", "docker ps"}; !reflect.DeepEqual(lines, want) {
		t.Errorf("traced %q, want %q", lines, want)
	}
	if p, _ := r.LookPath("docker"); p != "/usr/bin/docker" {
		t.Errorf("LookPath not delegated: %q", p)
	}
}
