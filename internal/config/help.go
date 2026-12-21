package config

// KeyInfo describes a .env key for forms such as the /admin Settings tab.
type KeyInfo struct {
	// Group is the section the key is shown in.
	Group string `json:"group"`
	// Help is one sentence for the user.
	Help string `json:"help"`
	// Type is "port", "bool", "choice", "text" or "list".
	Type string `json:"type"`
	// Options are the values of a "choice" key.
	Options []string `json:"options,omitempty"`
	// Restart is true when the change needs `vttctl restart`.
	Restart bool `json:"restart"`
}

// Help describes every key in Keys.
var Help = map[string]KeyInfo{
	"HOSTNAME":         {Group: "Public address", Type: "text", Restart: true, Help: "Host part of the public name (vtt in vtt.example.com). Empty: just DOMAIN."},
	"DOMAIN":           {Group: "Public address", Type: "text", Restart: true, Help: "Domain part of the public name."},
	"SSL_ENABLED":      {Group: "Public address", Type: "bool", Restart: true, Help: "A proxy in front (Traefik or Cloudflare) terminates HTTPS; invitation links use https://."},
	"PUBLIC_PROD_PORT": {Group: "Public address", Type: "port", Restart: true, Help: "Port players connect to (443 behind HTTPS)."},
	"NGINX_PROD_PORT":  {Group: "Ports", Type: "port", Restart: true, Help: "Host port nginx listens on."},
	"NGINX_DEV_PORT":   {Group: "Ports", Type: "port", Restart: true, Help: "Host port of the development instance."},
	"DEFAULT_VER":      {Group: "FoundryVTT", Type: "text", Restart: true, Help: "FoundryVTT version that start runs (use Releases → Make default)."},
	"DEV_ENABLED":      {Group: "FoundryVTT", Type: "bool", Restart: true, Help: "Also run a development instance with its own user data (the Dev tab)."},
	"DEV_VER":          {Group: "FoundryVTT", Type: "text", Restart: true, Help: "FoundryVTT version of the development instance; empty runs DEFAULT_VER. Try a new version in dev before upgrading production."},
	"TIMEZONE":         {Group: "FoundryVTT", Type: "text", Help: "Time zone baked into the image at the next build (e.g. Europe/Madrid)."},
	"FOUNDRY_UID":      {Group: "FoundryVTT", Type: "port", Restart: true, Help: "User ID FoundryVTT runs as (1000-65535); restores chown to it."},
	"FOUNDRY_GID":      {Group: "FoundryVTT", Type: "port", Restart: true, Help: "Group ID FoundryVTT runs as (1000-65535)."},
	"WEB_ADMIN":        {Group: "Security", Type: "bool", Restart: true, Help: "Run this /admin page. Setting it to false turns this page off after the restart."},
	"TRUSTED_PROXIES":  {Group: "Security", Type: "list", Restart: true, Help: "Reverse proxies in front of vttctl (IPs or CIDRs, comma-separated), so the login lockout sees the players' addresses."},
	"TRAEFIK": {Group: "HTTPS (Traefik)", Type: "choice", Options: []string{TraefikExternal, TraefikManaged, TraefikOff}, Restart: true,
		Help: "external: a Traefik already on the server; managed: vttctl runs Traefik on 80/443 with Let's Encrypt; off: no Traefik. The HTTPS tab sets this up for you."},
	"TRAEFIK_NETWORK":      {Group: "HTTPS (Traefik)", Type: "text", Restart: true, Help: "external: Docker network shared with your Traefik."},
	"TRAEFIK_ENTRYPOINT":   {Group: "HTTPS (Traefik)", Type: "text", Restart: true, Help: "external: your Traefik's entry point."},
	"TRAEFIK_CERTRESOLVER": {Group: "HTTPS (Traefik)", Type: "text", Restart: true, Help: "external: your Traefik's certificate resolver; empty uses its default certificate."},
	"ACME_EMAIL":           {Group: "HTTPS (Traefik)", Type: "text", Restart: true, Help: "managed: optional contact email for Let's Encrypt."},
	"ACME_CA_SERVER":       {Group: "HTTPS (Traefik)", Type: "text", Restart: true, Help: "managed: ACME directory; empty is Let's Encrypt production."},
	"CLOUDFLARE_ONLY": {Group: "Security", Type: "bool", Restart: true,
		Help: "Accept connections only from Cloudflare's proxies (plus this server and private networks). For a DNS record proxied by Cloudflare; needs TRAEFIK off or managed. Edit the address list below."},
}
