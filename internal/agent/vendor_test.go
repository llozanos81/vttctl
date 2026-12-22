package agent

import (
	"crypto/sha256"
	"encoding/hex"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
)

// Every vendored file must be listed in web/vendor/README.md with the
// SHA-256 it was committed with (see that file for the npm integrity).
func TestVendoredFilesMatchTheirChecksums(t *testing.T) {
	dir := filepath.Join("web", "vendor")
	readme, err := os.ReadFile(filepath.Join(dir, "README.md"))
	if err != nil {
		t.Fatal(err)
	}
	listed := map[string]string{}
	for _, m := range regexp.MustCompile(`(?m)^([0-9a-f]{64})  (\S+)$`).FindAllStringSubmatch(string(readme), -1) {
		listed[m[2]] = m[1]
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	for _, e := range entries {
		name := e.Name()
		if name == "README.md" || strings.HasPrefix(name, "LICENSE.") {
			continue
		}
		data, err := os.ReadFile(filepath.Join(dir, name))
		if err != nil {
			t.Fatal(err)
		}
		sum := sha256.Sum256(data)
		switch want, ok := listed[name]; {
		case !ok:
			t.Errorf("%s is not listed in vendor/README.md", name)
		case want != hex.EncodeToString(sum[:]):
			t.Errorf("%s: sha256 %x, README says %s", name, sum, want)
		}
		if _, ok := vendorTypes[name]; !ok {
			t.Errorf("%s is vendored but not served (vendorTypes)", name)
		}
	}
}

func TestFontsAreServed(t *testing.T) {
	f := newFixture(t)
	for _, name := range []string{"signika-latin-400-normal.woff2", "amiri-latin-700-normal.woff2", "cinzel-latin-700-normal.woff2", "fa-solid-900.woff2"} {
		resp, err := http.Get(f.ts.URL + "/admin/vendor/" + name)
		if err != nil {
			t.Fatal(err)
		}
		_ = resp.Body.Close()
		if resp.StatusCode != 200 || resp.Header.Get("Content-Type") != "font/woff2" {
			t.Errorf("%s: %d %s", name, resp.StatusCode, resp.Header.Get("Content-Type"))
		}
	}
}
