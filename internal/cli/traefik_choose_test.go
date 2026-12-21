package cli

import (
	"io"
	"strings"
	"testing"

	"github.com/llozanos81/vttctl/internal/prompt"
	"github.com/llozanos81/vttctl/internal/traefik"
)

// answering returns an App whose prompts read answers; interactive is
// false when answers is empty.
func answering(answers string) *App {
	p := prompt.New(strings.NewReader(answers), io.Discard, false)
	p.Interactive = answers != ""
	return &App{Prompt: p}
}

func TestChooseNetwork(t *testing.T) {
	two := &traefik.Instance{Name: "proxy", Networks: []string{"a", "b"}}
	tests := []struct {
		name, answers, flag, want, err string
		inst                           *traefik.Instance
	}{
		{name: "flag wins", flag: "x", inst: two, want: "x"},
		{name: "no traefik keeps current", want: "cur"},
		{name: "no networks keeps current", inst: &traefik.Instance{}, want: "cur"},
		{name: "only network", inst: &traefik.Instance{Networks: []string{"web"}}, want: "web"},
		{name: "asks", answers: "2\n", inst: two, want: "b"},
		{name: "non-interactive needs the flag", inst: two, err: "--network"},
	}
	for _, tt := range tests {
		got, err := answering(tt.answers).chooseNetwork(tt.inst, traefikOpts{network: tt.flag}, "cur", tt.answers != "")
		if got != tt.want || (tt.err != "") != (err != nil) || (err != nil && !strings.Contains(err.Error(), tt.err)) {
			t.Errorf("%s: got %q, %v", tt.name, got, err)
		}
	}
}

func TestChooseEntrypoint(t *testing.T) {
	eps := []traefik.Entrypoint{{Name: "web", Address: ":80"}, {Name: "websecure", Address: ":443"}}
	inst := &traefik.Instance{Entrypoints: eps}
	tests := []struct {
		name, answers, flag, want, addr string
		inst                            *traefik.Instance
	}{
		{name: "flag gets address", flag: "web", inst: inst, want: "web", addr: ":80"},
		{name: "unknown flag", flag: "other", inst: inst, want: "other"},
		{name: "prefers HTTPS", inst: inst, want: "websecure", addr: ":443"},
		{name: "asks among several", answers: "1\n", inst: inst, want: "web", addr: ":80"},
		{name: "asks a name", answers: "edge\n", want: "edge"},
		{name: "keeps current", want: "cur"},
	}
	for _, tt := range tests {
		ep, err := answering(tt.answers).chooseEntrypoint(tt.inst, traefikOpts{entrypoint: tt.flag}, "cur", tt.answers != "")
		if err != nil || ep.Name != tt.want || ep.Address != tt.addr {
			t.Errorf("%s: got %+v, %v", tt.name, ep, err)
		}
	}
}

func TestChooseResolver(t *testing.T) {
	one := &traefik.Instance{Resolvers: []string{"le"}}
	two := &traefik.Instance{Name: "proxy", Resolvers: []string{"le", "zerossl"}}
	tests := []struct {
		name, answers, flag, want, err string
		inst                           *traefik.Instance
	}{
		{name: "none", flag: "none", inst: one, want: ""},
		{name: "flag", flag: "x", inst: two, want: "x"},
		{name: "only resolver", inst: one, want: "le"},
		{name: "asks", answers: "2\n", inst: two, want: "zerossl"},
		{name: "asks, picks none", answers: "3\n", inst: two, want: ""},
		{name: "non-interactive needs the flag", inst: two, err: "--certresolver"},
		{name: "no traefik", want: ""},
	}
	for _, tt := range tests {
		got, err := answering(tt.answers).chooseResolver(tt.inst, traefikOpts{resolver: tt.flag}, tt.answers != "")
		if got != tt.want || (tt.err != "") != (err != nil) || (err != nil && !strings.Contains(err.Error(), tt.err)) {
			t.Errorf("%s: got %q, %v", tt.name, got, err)
		}
	}
}
