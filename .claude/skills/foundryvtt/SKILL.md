---
name: foundryvtt
description: How FoundryVTT works inside the vttctl Docker stack - release types and timed URLs, version to Node.js/Alpine mapping, world migration rules, container layout, user data (Data/Config/Logs, options.json), the entrypoint and VARS, /api/status, PM2, ports, HTTPS and reverse proxies (nginx, Traefik, Cloudflare, proxySSL, websockets), the dev instance, disabled in-app updates, and common FoundryVTT failures. Use for questions about FoundryVTT behaviour, versions, worlds or data, HTTPS or invitation links, or when editing the Dockerfile template or entrypoint.
---

# FoundryVTT in the vttctl stack

## Releases

- On foundryvtt.com → Purchased Licenses, choose the **Linux/NodeJS** build.
  The zip is the Node.js app:
  - v9–v12: `resources/app/main.js`, with `package.json` under
    `resources/app/`;
  - v13 and v14: `main.js` at the root.

  The Windows (`.exe`) and macOS (`.app`) builds are rejected. The Electron
  "Linux" build is accepted: vttctl copies its `resources/app/package.json`
  to the root, and `.dockerignore` keeps the Electron runtime (Chromium,
  ~700 MB) out of the image.
- Download links are **timed** (a few minutes) and **personal**. They carry
  a license token. Never print, log or commit them.
- Version strings are `<major>.<build>` (`11.315`, `13.346`). vttctl
  normalizes `13.346.0` to `13.346`. The zip name is
  `FoundryVTT[-Node|-Linux]-<version>.zip`.
- Generation names: v9, v10, v11, v12, v13 and v14. Each major changes the data
  format. Worlds migrate forward when first opened in a newer major, and
  never go back. **Take a backup before switching majors.**

## Version → runtime mapping

The source is `assets/home/FoundryVTT/foundryvtt.json`. Add a row here
before supporting a new major.

| Major | Node.js | Alpine |
|---|---|---|
| 9 | 16.5.x | 3.16 |
| 10 | 16.13.x | 3.16 |
| 11 | 18.x | 3.18 |
| 12 | 20.x | 3.20 |
| 13 | 22.x | 3.22 |
| 14 | 24.x (needs ≥ 24.22.3) | 3.24 |

`migratesFrom` (default: major − 2) is the oldest generation whose world
data a major still migrates. It follows FoundryVTT's compatibility shims
(`{since: N, until: N+2}`); worlds record the version that last migrated
them in `world.json` `coreVersion`, and FoundryVTT refuses data from a
newer core ("cannot be migrated"). vttctl uses both rules for restores and
upgrades.

Do not run `npm install -g npm@latest` in the image. New npm releases
require newer Node versions and break older majors.

## Container layout

| Path | Contents |
|---|---|
| `/home/foundry/vtt` | the application (read-only, from the image) |
| `/home/foundry/userdata` | volume `foundryvtt_UserData` |
| `/home/foundry/userdata/Data` | `worlds/`, `systems/`, `modules/`, assets |
| `/home/foundry/userdata/Config` | `options.json`, `license.json`, `admin.txt` |
| `/home/foundry/userdata/Logs` | FoundryVTT logs, `diagnostics.json` on newer versions |
| `/home/foundry/userdata/Backups` | FoundryVTT's own (v11+) backups → `~/.vttctl/backups/FoundryVTT/native` |

- The process runs as `FOUNDRY_UID:FOUNDRY_GID` (default 3000:3000) under
  `pm2-runtime` with the app name `foundry`. `vttctl reload` restarts it.
  `vttctl monitor` opens `pm2 monit`.
- FoundryVTT listens on **30000** inside the container and is never
  published directly. Only nginx publishes it:
  - `TRAEFIK` external or off: on `NGINX_PROD_PORT`;
  - `TRAEFIK=managed`: on `127.0.0.1:NGINX_PROD_PORT`, with vttctl's
    Traefik on 80/443 in front.

## Entrypoint and options.json

`docker-entrypoint.sh` decodes `VARS` (base64 of `FQDN`, `PROXY_PORT`,
`UPNP`, `PROXY_SSL`). The entrypoint is baked into the image at build time:
older images ignore `PROXY_SSL`. On every start it rewrites these fields in
`Config/options.json`, if the file exists (FoundryVTT creates it on its
first start):

- `hostname` = FQDN;
- `proxyPort` = `PUBLIC_PROD_PORT`;
- `upnp` = false;
- `proxySSL` = `SSL_ENABLED` (images built by vttctl 1.0 or later).

Do not edit these fields inside the container; they are overwritten. Change
`.env` and run `vttctl restart` instead. Other keys, such as `language`,
`routePrefix` and `compressStatic`, are left alone.

## HTTPS and reverse proxies

The request path is: player → (Traefik) → nginx `web` → `app:30000`.

- **Setup.** `vttctl traefik setup` either uses an existing Traefik or runs
  one on 80/443 with Let's Encrypt. Behind any other proxy, set
  `SSL_ENABLED=true` and `PUBLIC_PROD_PORT=443`.
- **Invitation links.** FoundryVTT builds them from `hostname`,
  `proxyPort` and `proxySSL`. With HTTPS they must read
  `https://<fqdn>/join`. If they still show `http://`, the image predates
  `proxySSL`: run `vttctl build --force <ver>`, then `vttctl restart`.
- **Scheme.** nginx forwards `X-Forwarded-Proto` from Traefik, or `http`
  when there is no proxy.
- **WebSockets** (`/socket.io/`) work through nginx (`Upgrade` headers)
  and through Traefik, which needs nothing extra. A game that loads but
  never connects usually means a proxy in front strips `Upgrade`.
- **Upload limits.** nginx accepts 300 MB per request for FoundryVTT
  uploads (`client_max_body_size`). The managed Traefik allows 15 minutes
  per request.
- **Login lockout.** The `/admin` and `/backups` lockout uses the client
  address from `X-Forwarded-For`, but only from trusted proxies
  (`TRUSTED_PROXIES`, or the managed Traefik by name).
- **Cloudflare.** With the orange cloud, Cloudflare ends TLS and talks
  HTTP to nginx (`vttctl traefik setup --mode cloudflare`): invitation links
  still need `SSL_ENABLED=true` and `PUBLIC_PROD_PORT=443`, which that mode
  sets. Cloudflare proxies WebSockets by default; its 100 MB request limit
  (free plan) caps FoundryVTT uploads through it. `CLOUDFLARE_ONLY` makes
  nginx refuse non-Cloudflare sources.
- **Dev instance.** It listens on `NGINX_DEV_PORT` over plain HTTP
  (`PROXY_SSL=false`, `proxyPort` = that port) and may run another version
  (`DEV_VER`). Worlds opened in a newer dev version migrate there; promote
  them only to that version or newer.
- **Checking from outside.** `vttctl troubleshoot --screenshot` requests
  `/api/status` and renders the page at the public name with headless
  Chromium; a screenshot of the setup or join screen means the whole chain
  works.
- **FoundryVTT's own TLS.** Do not set `sslCert`/`sslKey` in
  `options.json`: TLS ends at Traefik, and FoundryVTT itself speaks plain
  HTTP to nginx.

## Status API

`GET /api/status` on the app returns:

- `active`: whether a world is running;
- `version`;
- `world`;
- `system`;
- `systemVersion`;
- `users`;
- `uptime`.

vttctl normalizes this into the `status --json` contract and adds
`running`, `http` and `timestamp`. When no world is loaded, `world` and
`system` are empty. If the endpoint does not answer, vttctl reports
the HTTP code it got (0 when unreachable).

## In-app updates are disabled

Updating inside the container would be lost when the container is
recreated. The image:

- disables the update button in `setup-menu.hbs` (v11+);
- patches the update texts in `en.json` and `setup-config.html` (older
  versions);
- has nginx redirect `/update` to `/setup`.

Always upgrade with `vttctl download` and then `vttctl upgrade <ver>`.

## Common FoundryVTT problems

| Symptom | Cause | Action |
|---|---|---|
| "Invalid license key" after a restore | `Config/license.json` from another install | Enter the license again on `/license`. |
| World will not open after an upgrade | system or modules not compatible with the new major | Update the system and modules from setup, or go back to the old version with `vttctl default <old>` and restore the pre-upgrade backup. |
| Admin password lost | `Config/admin.txt` holds a hash | With the user's OK, delete `admin.txt` through `vttctl attach`, then `vttctl reload`. |
| Port 30000 used by something else | host conflict | Change `NGINX_PROD_PORT`/`PUBLIC_PROD_PORT`, then `vttctl restart`. |
| Uploads fail with a large file | nginx body size | Change `client_max_body_size` in `assets/home/docker/nginx/foundry.conf` and release a new vttctl. |
| Invitation links show `http://` or the wrong port | `options.json` `proxySSL`/`proxyPort`, `.env` | Fix `SSL_ENABLED`/`PUBLIC_PROD_PORT`, rebuild images older than `proxySSL` support, `vttctl restart`. |
| Players load the page but never connect | browser console: websocket errors | A proxy in front drops `Upgrade`; with Traefik check the router and entry point (`vttctl traefik`). |
| Slow first start | v13 builds static assets on first boot (`compressStatic`) | Wait, and watch `vttctl logs -f`. |

## Editing the image

The template is `assets/templates/Dockerfile.tmpl`, rendered with `[[ ]]`
delimiters because the file contains literal Handlebars `{{ }}`. After a
change:

1. Run `go test ./internal/build -update`.
2. Review the golden diff.
3. Run `docker build --check -f internal/build/testdata/Dockerfile.<major> .`
4. Build one fake release per affected major under `--home /tmp/...`.
