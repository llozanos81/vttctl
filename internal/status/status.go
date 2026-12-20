// Package status queries FoundryVTT's /api/status endpoint and normalizes
// the answer into vttctl's canonical status schema.
package status

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"time"
)

// Status is the canonical schema printed by `vttctl status --json`. Field
// order and names are part of the compatibility contract.
type Status struct {
	Running       string  `json:"running"`
	HTTP          int     `json:"http"`
	Active        bool    `json:"active"`
	Version       *string `json:"version"`
	World         *string `json:"world"`
	System        *string `json:"system"`
	SystemVersion *string `json:"systemVersion"`
	Timestamp     string  `json:"timestamp"`
}

// Up reports whether FoundryVTT answered.
func (s Status) Up() bool { return s.Running == "ok" }

// VersionString returns the version or "".
func (s Status) VersionString() string { return deref(s.Version) }

// WorldString returns the active world or "".
func (s Status) WorldString() string { return deref(s.World) }

// SystemString returns the game system or "".
func (s Status) SystemString() string { return deref(s.System) }

func deref(p *string) string {
	if p == nil {
		return ""
	}
	return *p
}

// foundry is the subset of FoundryVTT's /api/status we read.
type foundry struct {
	Active        bool    `json:"active"`
	Version       *string `json:"version"`
	World         *string `json:"world"`
	System        *string `json:"system"`
	SystemVersion *string `json:"systemVersion"`
}

// Fetch queries url (http://localhost:<port>/api/status). It never fails:
// connection problems produce running "error" with http 0.
func Fetch(ctx context.Context, client *http.Client, url string, now time.Time) Status {
	s := Status{Running: "error", Timestamp: now.UTC().Format(time.RFC3339)}
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil {
		return s
	}
	req.Header.Set("Accept", "application/json")
	resp, err := client.Do(req)
	if err != nil {
		return s
	}
	defer resp.Body.Close()
	s.HTTP = resp.StatusCode
	if resp.StatusCode != http.StatusOK {
		return s
	}
	var f foundry
	if err := json.NewDecoder(io.LimitReader(resp.Body, 1<<20)).Decode(&f); err != nil {
		return s
	}
	s.Running = "ok"
	s.Active = f.Active
	s.Version = f.Version
	s.World = f.World
	s.System = f.System
	s.SystemVersion = f.SystemVersion
	return s
}
