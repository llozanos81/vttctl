---
name: vttctl
description: Operate, troubleshoot and safely change a FoundryVTT server managed by the vttctl CLI (install, download, build, start/stop, backups, restore, upgrades, migration from vttctl.sh). Use when the user asks how to run or fix vttctl, or before running any vttctl command on a host.
---

# Operating vttctl

vttctl is one static Go binary. It manages FoundryVTT in Docker:

- builds the image `foundryvtt:<version>`;
- runs Compose project `foundryvtt_prod` with services `app` (FoundryVTT +
  PM2), `web` (nginx) and `ddb` (ddb-proxy);
- keeps user data in the external volume `foundryvtt_UserData`, on the
  external network `frontend`.

All files vttctl manages live in `~/.vttctl`. Use `--home DIR` or
`VTTCTL_HOME` to use another directory.

## Before running anything

1. Run `vttctl version` and `vttctl info` to find the binary, the running
   state, the version and the active world.
2. Check which home directory is in use. Is `--home` or `VTTCTL_HOME` set?
   Read `~/.vttctl/.env`, which holds the user's settings.
3. Classify the command you plan to run:
   - **Read-only, always safe:** `info`, `status [--json]`, `diag`, `web`,
     `logs`, `backup list`, `config`, `version`, `--help`.
   - **Changes state, but reversible:** `validate`, `download`, `extract`,
     `build`, `default`, `start`, `stop`, `restart`, `reload`, `backup`,
     `backup password`, `upgrade`, `migrate`.
   - **Destructive.** Ask the user every time, and name the target:
     - `clean --all` deletes the user data volumes;
     - `cleanup [ver|--all]` deletes zips, extracted files and images;
     - `restore`, `restore-tar` and `restoredev` replace the user data with the archive (`--merge` overlays it instead; a failed restore puts the previous data back);
     - `backup --cleanup` deletes backups;
     - `docker volume rm`.

     Take a `vttctl backup` before any restore, unless the user declines.
4. `-y` skips confirmations. Use it only when the user has already
   confirmed that exact action.

## Standard workflows

| Goal | Commands |
|---|---|
| Fresh install | `vttctl validate` → `vttctl download "<timed url>"` → `vttctl build` → `vttctl start` |
| Change settings | `vttctl wizard` (or edit `.env`) → `vttctl restart` |
| New FoundryVTT version | `vttctl download "<url>"` → `vttctl upgrade <ver>` |
| Switch version | `vttctl default <ver>` → `vttctl restart` |
| Back up | `vttctl backup` (`--stop` for a consistent copy while nobody plays) |
| Restore own backup | `vttctl backup inspect <file>` → `vttctl restore <file> --backup-first` |
| Restore into a newer version | `vttctl restore <file> --to <ver>` (the backup's version or newer, within `migratesFrom`) |
| Restore foreign archive | `vttctl restore-tar <file.tar[.gz/.bz2]>` |
| Process hung, container fine | `vttctl reload` (restarts only PM2's node process) |
| Move from old bash install | `vttctl migrate --from /path/to/checkout` → `vttctl validate` → `vttctl restart` |
| Backup page password | `vttctl backup password` (or `--reset`) |
| Admin page password | `vttctl admin password` (or `--reset`, `--stdin`) |
| Change settings non-interactively | `vttctl config set KEY=VALUE…` → `vttctl restart` |

Timed download URLs are personal and expire within minutes. Never echo,
log or store them. Ask the user to paste a fresh one if a download fails
with 403.

## Web administration (/admin)

`/admin/` runs the same commands from a browser (`WEB_ADMIN=true`). Its
login is separate from `/backups`:

- set it with `vttctl admin password`;
- if it is lost, run `vttctl admin password --reset`.

Each action is a job container named `vttctl-job-<id>` that runs
`~/.vttctl/bin/vttctl`.

- **A job fails at once:** read its log in the Jobs tab, or run
  `docker logs vttctl-job-<id>`.
- **"Agent is not running":** check `WEB_ADMIN` and run `vttctl start`.
  If vttctl warns that it is dynamically linked, install a release binary.
- **Upload stalls:** pick the same file and press Upload; the upload
  resumes from the server's offset. Partial uploads live in
  `~/.vttctl/backups/uploads/`.

## Files under ~/.vttctl

- `.env`: user settings. Keys are listed in `dotenv.example`. Comments are
  allowed.
- `downloads/`: release zips.
- `FoundryVTT/<version>/`: extracted releases.
- `FoundryVTT/Dockerfile`: rendered by `build`.
- `backups/FoundryVTT/`: `foundry_userdata_<ver>-<YYYYMMDD>.tar` plus
  `.md5`, `metadata.json` and `index.html`. FoundryVTT's own backups go to
  the `native/` subdirectory.
- `docker/`: Compose files, nginx config and `nginx/auth/backups.htpasswd`.

The Compose files, nginx config, entrypoint and `foundryvtt.json` are
embedded in the binary and rewritten on `validate`, `build` and `start`.
Edits there are lost. To change one of these files, change `assets/` in the
repository and release a new vttctl.

## Troubleshooting

| Symptom | Check | Fix |
|---|---|---|
| `start` says image missing | `docker image ls foundryvtt` | `vttctl build <DEFAULT_VER>` |
| `info` shows not running | `vttctl logs` | Read the entrypoint output: missing `VARS` or a bad `options.json`. Then `vttctl restart`. |
| 502 from nginx | `vttctl logs`, `docker ps` | The app container is starting or crashed. Wait for PM2, then `vttctl reload`. |
| Wrong URL in invitations | `HOSTNAME`, `DOMAIN`, `PUBLIC_PROD_PORT`, `SSL_ENABLED` in `.env` | Fix `.env`, then `vttctl restart`. The entrypoint rewrites `options.json` on each start. |
| Permission errors in user data | `FOUNDRY_UID`/`FOUNDRY_GID` | Restoring a backup chowns to these IDs. Otherwise fix with a busybox `chown -R` on the volume, after confirmation. |
| `/backups` asks for a login | expected | User `admin`. Reset with `vttctl backup password`. |
| `build` fails on `npm`/`apk` | network, Alpine mirror | Retry. Run `vttctl --debug build <ver> --force` for details. |
| Unsupported OS warning | `vttctl status` | Informational only. vttctl continues if Docker works. |
| Non-interactive error | message says pass a value or use `--yes` | Pass the version or backup name explicitly. |

`vttctl --debug <cmd>` logs every docker command before it runs (environment values are not logged).

## Developing vttctl

Follow `AGENTS.md`:

- `make lint test`, plus `make integration` when Docker is available;
- `make docs` after changing commands or flags;
- integration tests use only throwaway `vttctl-it-*` volumes;
- never touch the host's real `foundryvtt_UserData`.
