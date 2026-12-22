package agent

import (
	"embed"
	"errors"
	"net/http"
	"os"
	"path/filepath"
)

// vendored holds third-party files served to the page from /admin/vendor/
// (xterm.js for the terminal, the Signika and Amiri fonts; see
// web/vendor/README.md for versions and checksums). Nothing is loaded from
// other sites.
//
//go:embed web/vendor/xterm.js web/vendor/xterm.css web/vendor/addon-fit.js web/vendor/*.woff2
var vendored embed.FS

var vendorTypes = map[string]string{
	"xterm.js":     "text/javascript; charset=utf-8",
	"addon-fit.js": "text/javascript; charset=utf-8",
	"xterm.css":    "text/css; charset=utf-8",

	"signika-latin-400-normal.woff2": "font/woff2",
	"signika-latin-600-normal.woff2": "font/woff2",
	"amiri-latin-400-normal.woff2":   "font/woff2",
	"amiri-latin-700-normal.woff2":   "font/woff2",
	"cinzel-latin-700-normal.woff2":  "font/woff2",
	"fa-solid-900.woff2":             "font/woff2",
}

func (s *Server) vendor(w http.ResponseWriter, r *http.Request) {
	name := r.PathValue("name")
	ct, ok := vendorTypes[name]
	if !ok {
		http.NotFound(w, r)
		return
	}
	data, err := vendored.ReadFile("web/vendor/" + name)
	if err != nil {
		http.NotFound(w, r)
		return
	}
	w.Header().Set("Content-Type", ct)
	// Embedded in this binary: they change only with vttctl itself, so the
	// browser keeps them for a day instead of fetching them on every load.
	w.Header().Set("Cache-Control", "private, max-age=86400")
	_, _ = w.Write(data) //nolint:gosec // a fixed, embedded file with its own Content-Type
}

// troubleshootReport returns the last `vttctl troubleshoot` report.
func (s *Server) troubleshootReport(w http.ResponseWriter, _ *http.Request) {
	data, err := os.ReadFile(filepath.Join(s.Reports, "report.json"))
	if errors.Is(err, os.ErrNotExist) || s.Reports == "" {
		writeError(w, http.StatusNotFound, errors.New("no troubleshooting report yet"))
		return
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	_, _ = w.Write(data)
}

// troubleshootScreenshot returns the last report's screenshot.
func (s *Server) troubleshootScreenshot(w http.ResponseWriter, _ *http.Request) {
	data, err := os.ReadFile(filepath.Join(s.Reports, "screenshot.png"))
	if err != nil || s.Reports == "" {
		writeError(w, http.StatusNotFound, errors.New("no screenshot"))
		return
	}
	w.Header().Set("Content-Type", "image/png")
	_, _ = w.Write(data)
}
