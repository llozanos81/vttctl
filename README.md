# vttctl

![Platforms](https://img.shields.io/badge/platforms-amd64%20%7C%20arm64-blue)
![FoundryVTT](https://img.shields.io/badge/FoundryVTT-v9%20%E2%80%93%20v14-orange)

`vttctl` installs and runs [FoundryVTT](https://foundryvtt.com) on a Linux
server with Docker. It is a single static binary. It downloads a FoundryVTT
release and builds a Docker image for that version. It then runs the image
behind nginx with Docker Compose. It also backs up and restores your worlds.

## Requirements

- Linux on `x86_64` or `aarch64`.
- Docker Engine with the Compose v2 plugin (`docker compose`). Run vttctl as
  root or as a user in the `docker` group.
- A FoundryVTT license.

Nothing else is needed. vttctl does not need Python, jq, unzip or bash.

Tested distributions:

| Distribution | Versions |
| --- | --- |
| Ubuntu | 20.04, 22.04, 24.04, 26.04 |
| Debian | 10, 11, 12 |
| CentOS | 7 |
| Rocky Linux | 8, 9 |

On other distributions vttctl warns, and continues if Docker works.

## Install

### One-liner

```bash
curl -fsSL https://raw.githubusercontent.com/llozanos81/vttctl/main/install.sh | sh
```

The script finds your CPU architecture and downloads the matching binary
from the latest GitHub release. It checks the binary against the release's
`checksums.txt` and installs it to `/usr/local/bin`, using `sudo` if needed.
Two variables change this:

```bash
curl -fsSL https://raw.githubusercontent.com/llozanos81/vttctl/main/install.sh \
  | VTTCTL_VERSION=v1.0.0 PREFIX="$HOME/.local/bin" sh
```

### Manual

```bash
ARCH=$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')
curl -fLO "https://github.com/llozanos81/vttctl/releases/latest/download/vttctl_linux_${ARCH}"
curl -fLO "https://github.com/llozanos81/vttctl/releases/latest/download/checksums.txt"
sha256sum --check --ignore-missing checksums.txt
sudo install -m 0755 "vttctl_linux_${ARCH}" /usr/local/bin/vttctl
vttctl version
```

### From source

Requires Go 1.27 or newer.

```bash
CGO_ENABLED=0 go install github.com/llozanos81/vttctl/cmd/vttctl@latest
```

`CGO_ENABLED=0` makes a static binary. The `/admin` agent runs the same
binary inside an Alpine container, where a glibc-linked build cannot start.

### Shell completion

```bash
vttctl completion bash | sudo tee /etc/bash_completion.d/vttctl >/dev/null
# zsh:  vttctl completion zsh  > "${fpath[1]}/_vttctl"
# fish: vttctl completion fish > ~/.config/fish/completions/vttctl.fish
```

## Quick start

```bash
vttctl validate          # check the host, create ~/.vttctl and .env
vttctl download "<TIMED_URL>"
vttctl build             # build foundryvtt:<version>
vttctl start
vttctl info              # is it up? which world is active?
```

To get the timed URL, log in to foundryvtt.com and open **Purchased Licenses**.
Select the **Linux/NodeJS** operating system and copy the link. The link
expires after a few minutes and is personal. vttctl never prints or logs it.

The first `build` sets `DEFAULT_VER`. FoundryVTT is then served at
`http://<HOSTNAME>.<DOMAIN>:<PUBLIC_PROD_PORT>`.

## Where files live

vttctl keeps all its files in `~/.vttctl`. Use `--home <dir>` or
`VTTCTL_HOME=<dir>` to use another directory.

```text
~/.vttctl/
├── .env                     configuration
├── downloads/               FoundryVTT release zips
├── FoundryVTT/
│   ├── <version>/           extracted releases (Docker build context)
│   ├── Dockerfile           rendered by `vttctl build`
│   └── docker-entrypoint.sh, foundryvtt.json, topdirsize.sh
├── backups/FoundryVTT/      backups, *.md5, metadata.json, index.html
├── backups/uploads/         unfinished /admin uploads (resumable)
├── bin/vttctl               copy of vttctl run by the /admin agent
└── docker/                  Compose files, nginx config and logins
```

The Compose files, nginx config, entrypoint and version table are built
into the binary. vttctl rewrites them on `validate`, `build` and `start`, so
upgrading vttctl updates them too. Do not edit them by hand; your changes
will be overwritten.

User data (worlds, systems, modules) lives in the Docker volume
`foundryvtt_UserData`, not in `~/.vttctl`.

## Configuration

`vttctl validate` creates `~/.vttctl/.env`. On a terminal it starts a
wizard; otherwise it writes the defaults. To edit the file later, run
`vttctl wizard`, `vttctl config set KEY=VALUE…`, the Settings tab in
`/admin`, or a text editor. Comments are allowed. See
[`dotenv.example`](dotenv.example).

| Key | Default | Meaning |
| --- | --- | --- |
| `HOSTNAME` | `vtt` | Host part of the public name. Leave it empty to use just `DOMAIN`. |
| `DOMAIN` | `localhost` | Domain part of the public name. |
| `SSL_ENABLED` | `false` | Set to `true` when a proxy in front terminates HTTPS. |
| `NGINX_PROD_PORT` | `30000` | Host port nginx listens on. |
| `PUBLIC_PROD_PORT` | `30000` | Port users connect to, if a proxy sits in front. |
| `NGINX_DEV_PORT` | `9043` | Host port of the development instance. |
| `DEFAULT_VER` | *(empty)* | FoundryVTT version that `start` runs. |
| `DEV_ENABLED` | `false` | Also start a development instance with its own volume. |
| `TIMEZONE` | `UTC` | Timezone set in the image. |
| `FOUNDRY_UID` / `FOUNDRY_GID` | `3000` | User and group FoundryVTT runs as. |
| `WEB_ADMIN` | `true` | Run the `/admin` web interface. |

After changing `.env`, run `vttctl restart`.

## Everyday use

```bash
vttctl info                 # running?, version, active world
vttctl status --json        # same as JSON, for monitoring
vttctl logs -f              # follow container logs
vttctl reload               # restart only the Node.js process
vttctl restart              # stop + start (applies .env changes)
vttctl stop
```

Use `-y` / `--yes` to answer yes to every confirmation, for example in
cron jobs. Commands that need a choice fail when not run on a terminal,
unless you pass the value as an argument.

## Web administration (/admin)

`http(s)://<fqdn>:<port>/admin/` runs vttctl from a browser:

- **Dashboard:** FoundryVTT status, active world, versions, containers
  and free disk space.
- **Actions:** start, stop, restart and reload; download, build, upgrade,
  set the default version and delete versions; create, restore and delete
  backups; logs, host information and diagnostics.
- **Backups:** upload archives and restore or delete them. Uploads are sent
  in 64 MiB pieces and resume after an interruption, so archives of tens of
  GiB are fine. vttctl checks free disk space first. Uploaded files appear
  on `/backups`.
- **Settings:** edit `.env`.
- **Jobs:** every action runs as a job; its live log stays available.

Each action runs the same vttctl binary in a short-lived container. It
behaves exactly like the CLI, and a job keeps running while nginx or the
page restarts (for example during `restart` or `upgrade`). Dangerous actions
ask you to type the file name or version. Interactive-only commands
(`attach`, `monitor`, `wizard`, `migrate`) stay on the CLI.

`/admin` has its own login, separate from `/backups`. vttctl creates it with
a random password on the first `validate` or `start` and prints it once.
Set or reset it on the server:

```bash
vttctl admin password             # type a new password
vttctl admin password --reset     # forgot it: generate and print a new one
echo "$PW" | vttctl admin password --stdin
```

The agent behind `/admin` can control Docker, so treat this password like
root access. Use a strong one, serve the site over HTTPS, and set
`WEB_ADMIN=false` if you do not need the page.

## Backups

```bash
vttctl backup               # archive the user data volume
vttctl backup --stop        # stop FoundryVTT during the backup for a consistent copy
vttctl backup list
vttctl backup --cleanup     # pick old backups to delete
```

Backups are written to `~/.vttctl/backups/FoundryVTT/` as
`foundry_userdata_<version>-<YYYYMMDD>.tar`, each with an `.md5` file. The
first entry of the archive, `vttctl-backup.json` (also kept next to it as
`<file>.json`), records the FoundryVTT version that ran on the data and,
for each world, the version that last migrated it. `vttctl backup inspect
<file>` shows them and the installed versions the backup can be restored
into. You
can download them from `http(s)://<fqdn>:<port>/backups/`. This page uses
HTTP basic auth with the user `admin`. vttctl creates a random password the
first time and prints it once. To change it:

```bash
vttctl backup password            # prompt for a new password
vttctl backup password --reset    # generate and print one
```

To upload a backup made elsewhere, use the Backups tab in `/admin`.

Restore:

```bash
vttctl restore                          # choose one of your backups
vttctl restore <file> --to 13.351       # restore into a newer version (it becomes the default)
vttctl restore <file> --backup-first    # keep a copy of the current data first
vttctl restore-tar ./world.tar.gz       # any FoundryVTT user-data archive
vttctl restoredev                       # latest backup into the dev instance
```

A restore **replaces** the user data: the current files are moved aside,
the archive is extracted, and if anything fails the previous data is put
back. Use `--merge` to extract over the current files instead. vttctl asks
for confirmation first, and stops FoundryVTT during the restore.

The target version (`DEFAULT_VER`, or `--to`) must be able to read the
backup:

- it must be the backup's version or newer, because FoundryVTT never
  downgrades data;
- it must migrate the oldest world in the backup. Each FoundryVTT release
  keeps migrations for about two generations (v14 reads data from v12 and
  v13), as set by `migratesFrom` in `foundryvtt.json`. Older backups are
  upgraded in steps: restore into an intermediate version, launch every
  world once, take a backup, and repeat.

Worlds migrate the first time they are launched in the new version, so
launch each one and then take a new backup. `vttctl upgrade` applies the
same check to the current worlds. `--force` skips the check.

Archives made outside vttctl have no manifest: vttctl reads them once to
find their worlds' versions. Symbolic links, device files and paths with
`..` are never restored.

## Upgrading FoundryVTT

```bash
vttctl download "<TIMED_URL>"     # the newer release
vttctl upgrade 13.346             # build it, make it the default, restart
vttctl cleanup 12.331             # optionally delete an old version
```

FoundryVTT's built-in update button is disabled in the image on purpose:
an in-place update would be lost when the container is recreated.

## Moving from vttctl.sh

Versions before 1.0 were a bash script run from a git checkout. To move an
existing install to the binary:

```bash
cd /path/to/old/vttctl
vttctl migrate --from "$PWD"
vttctl validate
vttctl restart
```

`migrate` moves these into `~/.vttctl`:

- `.env`
- `downloads/`
- `backups/FoundryVTT/`
- the extracted `FoundryVTT/<version>/` directories

It never overwrites existing files. The Docker volume, images and network
names are the same as before, so your worlds stay where they are. In the old
checkout, `./vttctl.sh` now just runs `vttctl`.

## Commands

Run `vttctl --help` or `vttctl <command> --help`, or see
[docs/commands.md](docs/commands.md).

## Development

```bash
make build         # ./vttctl for this machine
make test          # unit tests with the race detector
make integration   # Docker-backed tests (uses throwaway volumes only)
make e2e           # full end-to-end suite in Docker-in-Docker (see below)
make lint          # gofmt, go vet, golangci-lint
make docs          # regenerate docs/commands.md
make dist          # dist/vttctl_linux_{amd64,arm64} + checksums.txt
```

`make e2e` builds vttctl and starts its own Docker-in-Docker daemon, so it
never touches the host's containers. It then:

1. installs FoundryVTT;
2. upgrades through every supported major (9 → 14), checking that world
   data survives each step;
3. exercises backups and restores;
4. drives the `/admin` API, including a resumable upload and a restore.

It generates small fake releases by default. To test real releases, put
FoundryVTT zips in a directory and set `VTTCTL_E2E_ZIPS=/that/dir`. To also
drive the page in jsdom, set `VTTCTL_E2E_JSDOM` to a directory where
`npm install jsdom` was run. Other options are documented in
`e2e/harness_test.go`.

CI runs these on every push and pull request. Pushing a `v*` tag builds
both binaries and publishes a GitHub release with `checksums.txt`.
Contributors and AI agents should read [AGENTS.md](AGENTS.md).

## License

[MIT](https://choosealicense.com/licenses/mit/)
