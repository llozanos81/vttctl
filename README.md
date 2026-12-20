# vttctl

![Platforms](https://img.shields.io/badge/platforms-amd64%20%7C%20arm64-blue)
![FoundryVTT](https://img.shields.io/badge/FoundryVTT-v9%20%E2%80%93%20v13-orange)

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
go install github.com/llozanos81/vttctl/cmd/vttctl@latest
```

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
└── docker/                  Compose files and nginx config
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
`vttctl wizard` or use a text editor. Comments are allowed. See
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

## Backups

```bash
vttctl backup               # archive the user data volume
vttctl backup --stop        # stop FoundryVTT during the backup for a consistent copy
vttctl backup list
vttctl backup --cleanup     # pick old backups to delete
```

Backups are written to `~/.vttctl/backups/FoundryVTT/` as
`foundry_userdata_<version>-<YYYYMMDD>.tar`, each with an `.md5` file. You
can download them from `http(s)://<fqdn>:<port>/backups/`. This page uses
HTTP basic auth with the user `admin`. vttctl creates a random password the
first time and prints it once. To change it:

```bash
vttctl backup password            # prompt for a new password
vttctl backup password --generate # generate and print one
```

Restore:

```bash
vttctl restore                    # choose one of your backups
vttctl restore-tar ./world.tar.gz # any FoundryVTT user-data archive
vttctl restoredev                 # latest backup into the dev instance
```

A restore extracts the archive over the user data volume. Files in the
archive overwrite the current ones. Files that are not in the archive, such
as worlds created after the backup, are kept. vttctl asks for confirmation
first. It also stops FoundryVTT during the restore and starts it again
afterwards.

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
make lint          # gofmt, go vet, golangci-lint
make docs          # regenerate docs/commands.md
make dist          # dist/vttctl_linux_{amd64,arm64} + checksums.txt
```

CI runs these on every push and pull request. Pushing a `v*` tag builds
both binaries and publishes a GitHub release with `checksums.txt`.
Contributors and AI agents should read [AGENTS.md](AGENTS.md).

## License

[MIT](https://choosealicense.com/licenses/mit/)
