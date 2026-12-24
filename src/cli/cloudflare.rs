//! `vttctl cloudflare` (port of `internal/cli/cloudflare.go`).

use std::fs;
use std::io;

use anyhow::Result;

use super::app::{App, GROUP_SETUP};
use super::cmd::{Args, Command, Flag, Matches};
use crate::cloudflare;
use crate::config;
use crate::ctx::Ctx;
use crate::netip::Prefix;

impl App {
    fn cloudflare_url(&self) -> String {
        if self.cloudflare_url.is_empty() { cloudflare::API_URL.to_string() } else { self.cloudflare_url.clone() }
    }

    fn cloudflare_status(&self) -> Result<()> {
        let l = self.cloudflare_list()?;
        let state = if self.cfg.cloudflare_only && self.cfg.traefik == config::TRAEFIK_MANAGED {
            "on, checked by vttctl's Traefik"
        } else if self.cfg.cloudflare_only {
            "on, checked by nginx"
        } else {
            "off (every address may connect)"
        };
        let mut s = format!("CLOUDFLARE_ONLY: {state}\n");
        s.push_str(&format!("List:            {}", l.source));
        if let Some(t) = l.updated {
            s.push_str(&format!(", saved {}", t.to_zoned(self.tz.clone()).strftime("%Y-%m-%d %H:%M")));
        }
        s.push_str(&format!(" ({} ranges)\n", l.ranges.len()));
        for r in l.strings() {
            s.push_str(&format!("  {r}\n"));
        }
        s.push_str(&format!("Always allowed:  {}\n", cloudflare::LOCAL.join(" ")));
        self.out(s);
        Ok(())
    }

    /// Save a new list if it differs from the current one and apply it.
    fn save_cloudflare(&mut self, ctx: &Ctx, ranges: &[Prefix], source: &str) -> Result<()> {
        let path = self.paths.cloudflare_ips();
        if let Ok(cur) = cloudflare::load(&path)
            && cur.source == source
            && cur.ranges == ranges
        {
            self.log.ok(format!("The address list is already up to date ({} ranges).", ranges.len()));
            return Ok(());
        }
        config::write_file_atomic(&path, &cloudflare::format(ranges, source, self.now()), 0o644)?;
        self.log.ok(format!("Saved {} address ranges ({source}) to {}.", ranges.len(), path.display()));
        self.apply_cloudflare(ctx)
    }

    /// Rewrite the rules and recreate the running services that use them.
    fn apply_cloudflare(&mut self, ctx: &Ctx) -> Result<()> {
        if !self.cfg.cloudflare_only {
            self.log.info(
                "CLOUDFLARE_ONLY is off: the list is used once you turn it on (`vttctl traefik setup --mode cloudflare`).",
            );
            return Ok(());
        }
        self.reload_config()?;
        self.ensure_runtime(ctx)?;
        self.apply_services(ctx)?;
        self.log.ok("The address list is in use.");
        Ok(())
    }
}

fn status(a: &mut App, _: &Ctx, _: &Matches) -> Result<()> {
    a.cloudflare_status()
}

fn update(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    if m.bool("if-enabled") && !a.cfg.cloudflare_only {
        a.log.debug("CLOUDFLARE_ONLY is off: nothing to update.");
        return Ok(());
    }
    let ranges = cloudflare::fetch(ctx, &a.cloudflare_url())?;
    a.save_cloudflare(ctx, &ranges, "cloudflare")
}

fn set(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let ranges = cloudflare::parse(&m.args.join("\n"))?;
    a.save_cloudflare(ctx, &ranges, "custom")
}

fn reset(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    match fs::remove_file(a.paths.cloudflare_ips()) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    a.log.ok(format!("Using the address list built into vttctl {}.", a.version));
    a.apply_cloudflare(ctx)
}

/// `vttctl cloudflare`.
pub fn cloudflare_cmd() -> Command<App> {
    Command::new("cloudflare", "Show the Cloudflare address list used by CLOUDFLARE_ONLY")
        .group(GROUP_SETUP)
        .long(
            "Show whether CLOUDFLARE_ONLY is on and the Cloudflare addresses it allows.

With a DNS record proxied by Cloudflare, Cloudflare serves HTTPS to the
players and connects to this server. CLOUDFLARE_ONLY=true (set it with
`vttctl traefik setup --mode cloudflare`) refuses every connection that
does not come from Cloudflare, this server or a private network, so nobody
can bypass Cloudflare's protection by connecting to the server directly.

The list lives in ~/.vttctl/cloudflare/ips.txt. Until it is saved, vttctl
uses the list it was released with.",
        )
        .env()
        .run(status)
        .subs([
            Command::new("update", "Download Cloudflare's current address list and apply it")
                .long(format!(
                    "Download Cloudflare's address list from {},
check it, save it and, if FoundryVTT is running with CLOUDFLARE_ONLY, apply
it (nginx and the login service are recreated; FoundryVTT keeps running).
The vttctl service runs it every day (`vttctl service install`).",
                    cloudflare::API_URL
                ))
                .env()
                .flag(Flag::bool("if-enabled", "do nothing unless CLOUDFLARE_ONLY=true (for timers)"))
                .run(update),
            Command::new("set CIDR...", "Replace the address list with your own CIDR ranges and apply it")
                .long(
                    "Replace the allowed addresses with the given CIDR ranges (IPv4 at least
/8, IPv6 at least /16) and apply them. Loopback and private networks are
always allowed. `vttctl cloudflare update` replaces the list with
Cloudflare's again.",
                )
                .example("  vttctl cloudflare set 173.245.48.0/20 103.21.244.0/22 2400:cb00::/32")
                .args(Args::Min(1))
                .env()
                .run(set),
            Command::new("reset", "Go back to the address list built into vttctl and apply it").env().run(reset),
        ])
}
