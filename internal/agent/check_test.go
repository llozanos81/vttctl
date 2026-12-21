package agent

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestActionCheckKinds(t *testing.T) {
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "foundry_userdata_13.351-20260101.tar"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	tests := []struct {
		kind, in, want, err string
		options             []string
	}{
		{kind: KindVersion, in: " 13.351 ", want: "13.351"},
		{kind: KindVersion, in: "13", err: "must look like 13.351"},
		{kind: KindName, in: "my-world_1", want: "my-world_1"},
		{kind: KindName, in: "../x", err: "may only contain"},
		{kind: KindTag, in: "v1.4.0", want: "v1.4.0"},
		{kind: KindTag, in: "latest", err: "must look like v1.4.0"},
		{kind: KindEmail, in: "a@b.example", want: "a@b.example"},
		{kind: KindEmail, in: "a@b", err: "not an email"},
		{kind: KindInt, in: "100000", want: "100000"},
		{kind: KindInt, in: "0", err: "between 1 and 100000"},
		{kind: KindInt, in: "x", err: "between 1 and 100000"},
		{kind: KindPort, in: "65535", want: "65535"},
		{kind: KindPort, in: "65536", err: "between 1 and 65535"},
		{kind: KindBool, in: "true", want: "true"},
		{kind: KindBool, in: "yes", err: "true or false"},
		{kind: KindChoice, in: "b", want: "b", options: []string{"a", "b"}},
		{kind: KindChoice, in: "c", err: "one of a, b", options: []string{"a", "b"}},
		{kind: KindURL, in: "https://example.com/x?y=1", want: "https://example.com/x?y=1"},
		{kind: KindURL, in: "http://example.com/x", err: "https:// timed URL"},
		{kind: KindBackup, in: "foundry_userdata_13.351-20260101.tar", want: "foundry_userdata_13.351-20260101.tar"},
		{kind: KindBackup, in: "foundry_userdata_13.351-20260102.tar", err: "not found"},
		{kind: KindBackup, in: "../etc/passwd", err: ""},
		{kind: KindCIDRs, in: "10.0.0.0/8\n192.0.2.1/32", want: "10.0.0.0/8 192.0.2.1/32"},
		{kind: KindCIDRs, in: "nope", err: "P"},
		{kind: KindWorlds, in: "a-world, b\nc", want: "a-world b c"},
		{kind: KindWorlds, in: "a/b", err: "not a world ID"},
		{kind: KindPassword, in: "  spaced pass  ", want: "  spaced pass  "},
		{kind: KindPassword, in: "short", err: "characters"},
		{kind: KindPassword, in: "line one\nline two", err: "one line"},
	}
	for _, tt := range tests {
		a := Action{ID: "x", Params: []Param{{Name: "p", Label: "P", Kind: tt.kind, Options: tt.options}}}
		p := map[string]string{"p": tt.in}
		err := a.check(p, dir)
		switch {
		case tt.want != "" && (err != nil || p["p"] != tt.want):
			t.Errorf("%s %q: got %q, %v; want %q", tt.kind, tt.in, p["p"], err, tt.want)
		case tt.want == "" && (err == nil || !strings.Contains(err.Error(), tt.err)):
			t.Errorf("%s %q: err = %v; want %q", tt.kind, tt.in, err, tt.err)
		}
	}
}

func TestActionCheckPresence(t *testing.T) {
	a := Action{ID: "x", Params: []Param{
		{Name: "v", Label: "Version", Kind: KindVersion, Required: true},
		{Name: "o", Label: "Optional", Kind: KindPassword},
	}}
	if err := a.check(map[string]string{"v": "13.351", "zz": "1"}, ""); err == nil || !strings.Contains(err.Error(), `unexpected parameter "zz"`) {
		t.Errorf("unknown parameter: %v", err)
	}
	if err := a.check(map[string]string{"v": "  "}, ""); err == nil || !strings.Contains(err.Error(), "Version is required") {
		t.Errorf("required: %v", err)
	}
	p := map[string]string{"v": "13.351", "o": "   "}
	if err := a.check(p, ""); err != nil || p["o"] != "" {
		t.Errorf("blank optional password: %q, %v", p["o"], err)
	}
}
