package prompt

import (
	"bytes"
	"errors"
	"reflect"
	"strings"
	"testing"
)

func interactive(input string) (*Prompter, *bytes.Buffer) {
	var out bytes.Buffer
	p := New(strings.NewReader(input), &out, false)
	p.Interactive = true
	return p, &out
}

func TestNonInteractive(t *testing.T) {
	p := New(strings.NewReader("y\n"), &bytes.Buffer{}, false)
	if _, err := p.Confirm("ok?"); !errors.Is(err, ErrNotInteractive) {
		t.Errorf("Confirm err = %v", err)
	}
	if _, err := p.Choose("t", []string{"a"}, ""); !errors.Is(err, ErrNotInteractive) {
		t.Errorf("Choose err = %v", err)
	}
	if _, err := p.Ask("q", "d"); !errors.Is(err, ErrNotInteractive) {
		t.Errorf("Ask err = %v", err)
	}
	if _, err := p.Password("p"); !errors.Is(err, ErrNotInteractive) {
		t.Errorf("Password err = %v", err)
	}
}

func TestConfirmYesFlag(t *testing.T) {
	p := New(strings.NewReader(""), &bytes.Buffer{}, true)
	if ok, err := p.Confirm("ok?"); !ok || err != nil {
		t.Errorf("Confirm with --yes = %v, %v", ok, err)
	}
}

func TestConfirm(t *testing.T) {
	for in, want := range map[string]bool{"y\n": true, "YES\n": true, "\n": false, "n\n": false, "maybe\ny\n": true, "y": true} {
		p, _ := interactive(in)
		got, err := p.Confirm("ok?")
		if err != nil || got != want {
			t.Errorf("Confirm(%q) = %v, %v; want %v", in, got, err, want)
		}
	}
	p, _ := interactive("")
	if _, err := p.Confirm("ok?"); err == nil {
		t.Error("Confirm on EOF should fail")
	}
}

func TestChoose(t *testing.T) {
	p, out := interactive("9\nx\n2\n")
	i, err := p.Choose("Pick", []string{"11.315", "13.346"}, "13.346")
	if err != nil || i != 1 {
		t.Fatalf("Choose = %d, %v", i, err)
	}
	if !strings.Contains(out.String(), "13.346 (current)") {
		t.Errorf("current item not marked:\n%s", out)
	}
	p, _ = interactive("0\n")
	if _, err := p.Choose("Pick", []string{"a"}, ""); !errors.Is(err, ErrCancelled) {
		t.Errorf("Choose 0 err = %v", err)
	}
	p, _ = interactive("1\n")
	if _, err := p.Choose("Pick", nil, ""); err == nil {
		t.Error("Choose with no items should fail")
	}
}

func TestChooseMany(t *testing.T) {
	p, _ := interactive("\n1 5\n1 3\n")
	got, err := p.ChooseMany("Pick", []string{"a", "b", "c"})
	if err != nil || !reflect.DeepEqual(got, []int{0, 2}) {
		t.Fatalf("ChooseMany = %v, %v", got, err)
	}
	p, _ = interactive("1 0\n")
	if _, err := p.ChooseMany("Pick", []string{"a"}); !errors.Is(err, ErrCancelled) {
		t.Errorf("ChooseMany cancel err = %v", err)
	}
}

func TestAsk(t *testing.T) {
	p, _ := interactive("\nvalue\n")
	if got, _ := p.Ask("q", "def"); got != "def" {
		t.Errorf("empty answer = %q", got)
	}
	if got, _ := p.Ask("q", "def"); got != "value" {
		t.Errorf("answer = %q", got)
	}
}
