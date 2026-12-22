package config

import (
	"errors"
	"os"
	"path/filepath"
)

// DirName is the vttctl home directory inside the user's home.
const DirName = ".vttctl"

// Paths locates every file and directory vttctl manages. All of them live
// under Home (~/.vttctl by default):
//
//	.env                     configuration
//	downloads/               FoundryVTT release zips
//	FoundryVTT/<version>/    extracted releases (Docker build context)
//	FoundryVTT/*.sh, *.json  managed build assets
//	backups/FoundryVTT/      backups, metadata.json, index.html
//	docker/                  managed Compose files and nginx config
type Paths struct {
	Home string
}

// ResolveHome picks the home directory: the --home flag, then $VTTCTL_HOME,
// then ~/.vttctl.
func ResolveHome(flag string) (string, error) {
	if flag != "" {
		return filepath.Abs(flag)
	}
	if env := os.Getenv("VTTCTL_HOME"); env != "" {
		return filepath.Abs(env)
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return "", errors.New("cannot determine the user home directory; set VTTCTL_HOME or use --home")
	}
	return filepath.Join(home, DirName), nil
}

func (p Paths) join(elem ...string) string {
	return filepath.Join(append([]string{p.Home}, elem...)...)
}

// Env is the .env file.
func (p Paths) Env() string { return p.join(".env") }

// Downloads holds release zips.
func (p Paths) Downloads() string { return p.join("downloads") }

// Foundry is the Docker build context holding extracted releases.
func (p Paths) Foundry() string { return p.join("FoundryVTT") }

// VersionDir is the extracted release for version.
func (p Paths) VersionDir(version string) string { return p.join("FoundryVTT", version) }

// FoundryJSON maps FoundryVTT major versions to Node.js and Alpine.
func (p Paths) FoundryJSON() string { return p.join("FoundryVTT", "foundryvtt.json") }

// Dockerfile is the rendered Dockerfile.
func (p Paths) Dockerfile() string { return p.join("FoundryVTT", "Dockerfile") }

// DockerIgnore limits the build context to one version.
func (p Paths) DockerIgnore() string { return p.join("FoundryVTT", ".dockerignore") }

// Backups holds backup archives, metadata.json and index.html.
func (p Paths) Backups() string { return p.join("backups", "FoundryVTT") }

// NativeBackups is mounted as FoundryVTT's own Backups directory.
func (p Paths) NativeBackups() string { return p.join("backups", "FoundryVTT", "native") }

// ComposeProd is the production Compose file.
func (p Paths) ComposeProd() string { return p.join("docker", "docker-compose.yml") }

// ComposeDev is the development Compose file.
func (p Paths) ComposeDev() string { return p.join("docker", "docker-compose-dev.yml") }

// Uploads holds partial web uploads. It is next to Backups (same file
// system, so finished uploads are renamed) but not published by nginx.
func (p Paths) Uploads() string { return p.join("backups", "uploads") }

// AgentBinary is the copy of vttctl that the Compose agent service runs.
func (p Paths) AgentBinary() string { return p.join("bin", "vttctl") }

// NginxConfig lists the managed nginx files mounted into the web containers.
func (p Paths) NginxConfig() []string {
	return []string{
		p.join("docker", "nginx", "foundry.conf"), p.join("docker", "nginx", "critical_fail.html"),
		p.NginxSourcesHTTP(), p.NginxSourcesServer(),
	}
}

// NginxIncludes is the directory of generated nginx includes, mounted at
// /etc/nginx/vttctl in the web containers.
func (p Paths) NginxIncludes() string { return p.join("docker", "nginx", "vttctl") }

// NginxSourcesHTTP is the generated geo block of allowed source addresses
// (CLOUDFLARE_ONLY), included in nginx's http context.
func (p Paths) NginxSourcesHTTP() string {
	return p.join("docker", "nginx", "vttctl", "sources-http.conf")
}

// NginxSourcesServer is the generated source check and real-IP setup,
// included in the nginx server block.
func (p Paths) NginxSourcesServer() string {
	return p.join("docker", "nginx", "vttctl", "sources-server.conf")
}

// CloudflareIPs is the saved list of Cloudflare's proxy addresses.
func (p Paths) CloudflareIPs() string { return p.join("cloudflare", "ips.txt") }

// AgentBinaryVersion records the version of AgentBinary, so an older vttctl
// never replaces a newer one installed by `vttctl self-update`.
func (p Paths) AgentBinaryVersion() string { return p.join("bin", "vttctl.version") }

// Logs holds vttctl's own log (vttctl.log) and the logs of finished
// /admin jobs (jobs/<id>.log).
func (p Paths) Logs() string { return p.join("logs") }

// LockFile is taken by every vttctl command that changes the installation
// (internal/lock).
func (p Paths) LockFile() string { return p.join("vttctl.lock") }

// LogFile is the log every vttctl command appends to.
func (p Paths) LogFile() string { return p.join("logs", "vttctl.log") }

// JobLogs holds the output of finished /admin jobs.
func (p Paths) JobLogs() string { return p.join("logs", "jobs") }

// Systemd holds the generated systemd units (`vttctl service install`).
func (p Paths) Systemd() string { return p.join("systemd") }

// AdminHtpasswd protects the /admin web interface.
func (p Paths) AdminHtpasswd() string { return p.join("docker", "nginx", "auth", "admin.htpasswd") }

// Secrets holds short-lived files handed to admin jobs (download URLs).
func (p Paths) Secrets() string { return p.join("secrets") }

// Htpasswd protects the /backups page.
func (p Paths) Htpasswd() string { return p.join("docker", "nginx", "auth", "backups.htpasswd") }

// ComposeTraefik is the Compose override generated from the TRAEFIK keys.
func (p Paths) ComposeTraefik() string { return p.join("docker", "docker-compose.traefik.yml") }

// TraefikDynamic is the managed Traefik's directory of route files.
func (p Paths) TraefikDynamic() string { return p.join("traefik", "dynamic") }

// TraefikACME holds the managed Traefik's acme.json (certificates and the
// Let's Encrypt account key).
func (p Paths) TraefikACME() string { return p.join("traefik", "acme") }

// Dirs lists the directories vttctl creates.
func (p Paths) Dirs() []string {
	return []string{
		p.Home, p.Downloads(), p.Foundry(), p.Backups(), p.NativeBackups(), p.Uploads(), p.join("bin"),
		p.join("docker", "nginx", "auth"), p.NginxIncludes(), p.Logs(),
	}
}
