package selfupdate

import "testing"

func TestVersions(t *testing.T) {
	for _, tc := range []struct {
		a, b  string
		newer bool
	}{
		{"v1.2.0", "v1.1.9", true},
		{"v1.10.0", "v1.9.0", true},
		{"v1.2.0", "v1.2.0", false},
		{"v1.2.0", "v1.2.0-rc.1", true},
		{"v1.2.0-rc.2", "v1.2.0-rc.1", true},
		{"v2.0.0", "dev", false},
		{"v2.0.0", "v1.0.0-3-gabcdef1", false},
		{"v2.0.0", "v1.0.0-dirty", false},
		{"", "v1.0.0", false},
	} {
		if got := Newer(tc.a, tc.b); got != tc.newer {
			t.Errorf("Newer(%q, %q) = %v", tc.a, tc.b, got)
		}
	}
	if BaseURL("v1.2.3", "") != "https://github.com/llozanos81/vttctl/releases/download/v1.2.3" || BaseURL("", "https://m/x/") != "https://m/x" {
		t.Error("BaseURL")
	}
	if Asset("arm64") != "vttctl_linux_arm64" {
		t.Error("Asset")
	}
}
