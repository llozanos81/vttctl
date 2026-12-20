# TODO

## Planned

- Integrate with Traefik
- Built-in HTTPS (Let's Encrypt), probably through Traefik
- Add support for Amazon Linux 2023
- Replace the docker CLI wrapper with the Docker Engine API if the CLI
  becomes a limitation
- Download releases with a foundryvtt.com account token instead of a timed URL

## Done

- Single Go binary for amd64 and arm64, with GitHub releases and `install.sh` (1.0)
- Shell autocompletion: bash, zsh, fish (1.0)
- Basic auth on /backups (1.0)
- Ubuntu 26.04 support (1.0)
- Everything under ~/.vttctl, with `vttctl migrate` from old checkouts (1.0)
- Atomic backups with MD5 files (1.0)
- Restore any FoundryVTT backup tar, tar.gz or tar.bz2 into the vttctl structure
- Add an option to upgrade the VTT version
- Restore backups created by vttctl
- Change logging and drop the lsb functions
- Create a public URL for each backup
- Check that the download URL is for the Linux build
- Check that vttctl supports the downloaded zip's major version
- Fix network interface detection in `info`
- Show elapsed time at the end of a backup
- Add a configuration wizard for the .env file
- Check that the downloaded file really is the FoundryVTT Node.js application
- Backup page with fonts and CSS from v9, v10 and v11
- Skip rebuilding the current or running version unless `build --force` is used
- Add support for CentOS 7, Rocky Linux 8 and 9, Debian 12, Ubuntu 20.04

## Discarded

- A flag to gzip backups. Most of Foundry's assets are already compressed
  (webp, webm, ogg, mp3, jpg), so compressing them again saves little space.
