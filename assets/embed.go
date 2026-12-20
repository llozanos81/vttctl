// Package assets embeds the files vttctl writes into its home directory
// (Compose files, nginx config, container entrypoint) and the templates it
// renders (Dockerfile, backup index page).
package assets

import (
	"embed"
	"io/fs"
)

//go:embed home templates
var files embed.FS

// Home returns the tree that is mirrored into the vttctl home directory.
// Paths are relative to the home directory, e.g. "docker/docker-compose.yml".
func Home() fs.FS {
	sub, err := fs.Sub(files, "home")
	if err != nil {
		panic(err) // the embedded tree is fixed at build time
	}
	return sub
}

// Template returns the content of a template under assets/templates.
func Template(name string) (string, error) {
	b, err := files.ReadFile("templates/" + name)
	if err != nil {
		return "", err
	}
	return string(b), nil
}
