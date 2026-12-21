package build

import (
	"bytes"
	"flag"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
)

var update = flag.Bool("update", false, "rewrite golden files")

var cases = []Data{
	{Major: 9, FullVersion: "9.280", NodeJS: "16.x", Alpine: "3.16"},
	{Major: 10, FullVersion: "10.312", NodeJS: "16.x", Alpine: "3.16"},
	{Major: 11, FullVersion: "11.315", NodeJS: "18.x.x", Alpine: "3.18"},
	{Major: 12, FullVersion: "12.331", NodeJS: "20.x.x", Alpine: "3.20"},
	{Major: 13, FullVersion: "13.346", NodeJS: "22.x.x", Alpine: "3.22"},
	{Major: 14, FullVersion: "14.371", NodeJS: "24.x.x", Alpine: "3.24"},
}

func render(t *testing.T, d Data) string {
	t.Helper()
	d.Date, d.Time = "2026-01-02", "03:04:05"
	var b bytes.Buffer
	if err := RenderDockerfile(&b, d); err != nil {
		t.Fatal(err)
	}
	return b.String()
}

// normalize drops whitespace-only differences and the intended changes
// against the old Jinja2 template:
//   - ARG BUILD_VER in the final stage (COPY ./${BUILD_VER}/ expanded to
//     the whole build context for v9-v11);
//   - the .npmrc cleanup moved after `apk add` and made non-fatal (it broke
//     builds on hosts where find exits non-zero);
//   - `npm install -g npm@latest` removed (npm 12 needs Node 22+ and broke
//     every v9-v12 build);
//   - pm2 pinned and installed without lifecycle scripts, and the unused
//     `uuid@latest` dropped (supply-chain hardening). Every npm line is
//     replaced by one marker; TestPM2Pinned checks the new line.
func normalize(s string) string {
	var out []string
	for _, l := range strings.Split(s, "\n") {
		l = strings.TrimSpace(l)
		switch {
		case l == "", l == "ARG BUILD_VER", strings.Contains(l, ".npmrc"),
			strings.HasPrefix(l, "# Remove obsolete npmrc"), l == `&& npm install -g npm@latest \`:
			continue
		case strings.HasPrefix(l, "&& npm install -g ") || l == `&& npm cache clean --force \`:
			if len(out) == 0 || out[len(out)-1] != "<npm>" {
				out = append(out, "<npm>")
			}
			continue
		}
		out = append(out, l)
	}
	return strings.Join(out, "\n")
}

// beforeFinalRun returns the Dockerfile up to the last RUN step, which
// holds the in-app update patches tested separately.
func beforeFinalRun(s string) string {
	return s[:strings.Index(s, "USER foundry")]
}

func TestDockerfileMatchesJinja(t *testing.T) {
	for _, d := range cases {
		if d.Major > 13 {
			continue // released after the Jinja2 renderer was removed
		}
		got := render(t, d)
		want, err := os.ReadFile(filepath.Join("testdata", "jinja", "Dockerfile."+strconv.Itoa(d.Major)))
		if err != nil {
			t.Fatal(err)
		}
		if g, w := normalize(beforeFinalRun(got)), normalize(beforeFinalRun(string(want))); g != w {
			t.Errorf("v%d differs from the Jinja2 output:\n--- go\n%s\n--- jinja\n%s", d.Major, g, w)
		}
	}
}

func TestUpdatePatches(t *testing.T) {
	for _, d := range cases {
		got := render(t, d)
		final := got[strings.Index(got, "USER foundry"):]
		if has := strings.Contains(final, "Update Disabled"); has != (d.Major < 12) {
			t.Errorf("v%d: en.json patch present=%v", d.Major, has)
		}
		// Restores the v11 setup-menu.hbs patch lost in commit f286639.
		// v13 and v14 render the update button from update-notes.hbs.
		if has := strings.Contains(final, "setup-menu.hbs") && strings.Contains(final, "update-notes.hbs"); has != (d.Major >= 11) {
			t.Errorf("v%d: update button patch present=%v", d.Major, has)
		}
		for _, l := range strings.Split(final, "\n") {
			if strings.Contains(l, "sed -i") && strings.Contains(l, "/home/foundry/vtt/") {
				t.Errorf("v%d: unguarded sed on a fixed path: %s", d.Major, l)
			}
		}
		if !strings.Contains(final, `       done \`+"\n    && touch /home/foundry/.firstboot") {
			t.Errorf("v%d: patches are not chained into the RUN step:\n%s", d.Major, final)
		}
	}
}

func TestDockerfileGolden(t *testing.T) {
	for _, d := range cases {
		got := render(t, d)
		path := filepath.Join("testdata", "Dockerfile."+strconv.Itoa(d.Major))
		if *update {
			if err := os.WriteFile(path, []byte(got), 0o644); err != nil {
				t.Fatal(err)
			}
		}
		want, err := os.ReadFile(path)
		if err != nil {
			t.Fatalf("%v (run go test ./internal/build -update)", err)
		}
		if got != string(want) {
			t.Errorf("v%d does not match %s; run with -update if intended", d.Major, path)
		}
	}
}

func TestFinalStageDeclaresBuildVer(t *testing.T) {
	for _, d := range cases[:3] {
		got := render(t, d)
		final := got[strings.LastIndex(got, "FROM alpine"):]
		if !strings.Contains(final, "ARG BUILD_VER") || !strings.Contains(final, "COPY --chown=foundry:foundry ./${BUILD_VER}/ .") {
			t.Errorf("v%d final stage:\n%s", d.Major, final)
		}
	}
}

func TestBuildStepsNeverFailOnOptionalWork(t *testing.T) {
	for _, d := range cases {
		got := render(t, d)
		if strings.Contains(got, "npm@latest") {
			t.Errorf("v%d installs npm@latest", d.Major)
		}
		for _, l := range strings.Split(got, "\n") {
			if strings.Contains(l, "find / ") && !strings.Contains(l, "|| true") {
				t.Errorf("v%d: fatal find: %s", d.Major, l)
			}
		}
	}
}

func TestNoEmptyContinuationLines(t *testing.T) {
	for _, d := range cases {
		lines := strings.Split(render(t, d), "\n")
		for i := 1; i < len(lines); i++ {
			if strings.HasSuffix(lines[i-1], `\`) && strings.TrimSpace(lines[i]) == "" {
				t.Errorf("v%d: empty continuation at line %d", d.Major, i+1)
			}
		}
	}
}

func TestDockerIgnore(t *testing.T) {
	got := DockerIgnore("13.346", false)
	for _, want := range []string{"\n*\n", "!13.346\n", "!docker-entrypoint.sh\n"} {
		if !strings.Contains(got, want) {
			t.Errorf("missing %q in %q", want, got)
		}
	}
	if strings.Contains(got, "resources") {
		t.Errorf("Node.js build must not filter resources/: %q", got)
	}
	got = DockerIgnore("12.343", true)
	if !strings.HasSuffix(got, "12.343/*\n!12.343/package.json\n!12.343/resources\n12.343/resources/*\n!12.343/resources/app\n") {
		t.Errorf("Electron build keeps its desktop runtime: %q", got)
	}
}

func TestPM2Pinned(t *testing.T) {
	for _, d := range cases {
		got := render(t, d)
		want := "npm install -g --ignore-scripts --no-audit --no-fund pm2@" + d.PM2() + " "
		if !strings.Contains(got, want) || strings.Contains(got, "@latest") || strings.Contains(got, "uuid") {
			t.Errorf("v%d: pm2 not pinned:\n%s", d.Major, got)
		}
	}
	if (Data{Major: 10}).PM2() != PM2VersionNode16 || (Data{Major: 11}).PM2() != PM2Version {
		t.Error("pm2 version by Node.js generation")
	}
}
