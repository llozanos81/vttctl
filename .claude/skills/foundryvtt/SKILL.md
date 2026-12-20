---
name: foundryvtt
description: How FoundryVTT works inside the vttctl Docker stack - release types and timed URLs, version to Node.js/Alpine mapping, container layout, user data (Data/Config/Logs, options.json), /api/status, PM2, ports and reverse proxy, disabled in-app updates, and common FoundryVTT failures. Use for questions about FoundryVTT behaviour, versions, worlds or data, or when editing the Dockerfile template or entrypoint.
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
- FoundryVTT listens on **30000** inside the container. Only the `web`
  (nginx) service publishes a host port: `NGINX_PROD_PORT`.

## Entrypoint and options.json

`docker-entrypoint.sh` decodes `VARS` (base64 of `FQDN`, `PROXY_PORT`,
`UPNP`). On every start it rewrites these fields in `Config/options.json`:

- `hostname` = FQDN;
- `proxyPort` = `PUBLIC_PROD_PORT`;
- `upnp` = false.

Do not edit these fields inside the container; they are overwritten. Change
`.env` and run `vttctl restart` instead. Other keys, such as `language`,
`routePrefix`, `compressStatic` and `proxySSL`, are left alone.

For HTTPS behind another proxy, set `SSL_ENABLED=true` and
`PUBLIC_PROD_PORT=443`. If FoundryVTT itself must report SSL, set
`proxySSL: true` in `options.json`.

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
| Slow first start | v13 builds static assets on first boot (`compressStatic`) | Wait, and watch `vttctl logs -f`. |

## Editing the image

The template is `assets/templates/Dockerfile.tmpl`, rendered with `[[ ]]`
delimiters because the file contains literal Handlebars `{{ }}`. After a
change:

1. Run `go test ./internal/build -update`.
2. Review the golden diff.
3. Run `docker build --check -f internal/build/testdata/Dockerfile.<major> .`
4. Build one fake release per affected major under `--home /tmp/...`.
