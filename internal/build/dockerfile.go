// Package build renders the FoundryVTT Dockerfile and its build context
// filter.
package build

import (
	"fmt"
	"io"
	"strings"
	"text/template"

	"github.com/llozanos81/vttctl/assets"
)

// Data feeds Dockerfile.tmpl.
type Data struct {
	Major       int
	FullVersion string
	NodeJS      string
	Alpine      string
	Date        string // YYYY-MM-DD
	Time        string // HH:MM:SS
}

// RenderDockerfile writes the Dockerfile for one version. The template uses
// [[ ]] delimiters because the Dockerfile contains literal Handlebars {{ }}.
func RenderDockerfile(w io.Writer, d Data) error {
	src, err := assets.Template("Dockerfile.tmpl")
	if err != nil {
		return err
	}
	if d.Alpine == "" {
		d.Alpine = "3.22"
	}
	t, err := template.New("Dockerfile").Delims("[[", "]]").Option("missingkey=error").Parse(src)
	if err != nil {
		return fmt.Errorf("parse Dockerfile template: %w", err)
	}
	return t.Execute(w, d)
}

// DockerIgnore limits the build context (FoundryVTT/) to one extracted
// version and the entrypoint, instead of sending every version to the
// daemon.
func DockerIgnore(version string) string {
	return strings.Join([]string{
		"# Managed by vttctl: rewritten on every build.",
		"*",
		"!" + version,
		"!docker-entrypoint.sh",
		"",
	}, "\n")
}
