//! Restores an archive into a volume. The content is untrusted: every
//! entry goes through [`sanitize`] before it reaches tar, and a failed
//! restore puts the previous data back.

use std::collections::HashSet;
use std::io::{BufReader, Read, Write};
use std::path::Path;

use anyhow::{anyhow, bail};

use super::manifest::{MANIFEST_NAME, strip_name};
use super::tar;
use crate::ctx::Ctx;
use crate::docker::Client;

/// Holds the volume's data while a restore runs: removed when it succeeds,
/// moved back when it fails.
pub const PREVIOUS_DIR: &str = ".vttctl-restore-previous";

/// How an archive is restored.
#[derive(Default)]
pub struct RestoreOptions<'a> {
    /// Extract over the existing files instead of replacing the whole user
    /// data (the behaviour of vttctl before 1.0).
    pub merge: bool,
    /// Receives progress messages.
    pub log: Option<&'a dyn Fn(&str)>,
}

impl RestoreOptions<'_> {
    fn logf(&self, msg: &str) {
        if let Some(l) = self.log {
            l(msg);
        }
    }
}

fn busybox(ctx: &Ctx, d: &Client, volume: &str, args: &[&str]) -> anyhow::Result<()> {
    d.run_busybox(ctx, &[format!("{volume}:/source")], None, None, args)
}

/// Extracts an archive into a volume and gives the files to uid:gid. By
/// default the volume's content is replaced: moved aside first and put back
/// if anything fails, even when `ctx` is cancelled.
pub fn restore(
    ctx: &Ctx,
    d: &Client,
    archive: &Path,
    volume: &str,
    uid: i64,
    gid: i64,
    opts: &RestoreOptions<'_>,
) -> anyhow::Result<()> {
    let strip = super::detect_strip(archive)?;
    if !opts.merge {
        prepare_replace(ctx, d, volume, opts)?;
    }
    let st = match extract(ctx, d, archive, volume, strip) {
        Ok(st) => st,
        Err(e) => {
            if !opts.merge {
                opts.logf("Restore failed; putting the previous data back ...");
                if let Err(re) = rollback(&ctx.without_cancel(), d, volume) {
                    bail!(
                        "{e:#}; rollback also failed (the previous data is in {PREVIOUS_DIR} inside volume {volume}): {re:#}"
                    );
                }
            }
            return Err(e);
        }
    };
    if st.symlinks > 0 {
        opts.logf(&format!(
            "Skipped {} symbolic link(s): FoundryVTT does not need them and they could expose files outside Data.",
            st.symlinks
        ));
    }
    if st.special > 0 {
        opts.logf(&format!("Skipped {} device or FIFO entr(ies).", st.special));
    }
    if !opts.merge {
        busybox(ctx, d, volume, &["rm", "-rf", &format!("/source/{PREVIOUS_DIR}")])
            .map_err(|e| anyhow!("remove the previous data: {e:#}"))?;
    }
    busybox(ctx, d, volume, &["chown", "-R", &format!("{uid}:{gid}"), "/source"])
        .map_err(|e| anyhow!("chown volume {volume}: {e:#}"))?;
    // Archives made elsewhere may carry directories without the execute
    // bit; FoundryVTT then cannot create Data/systems and does not start.
    busybox(ctx, d, volume, &["chmod", "-R", "u+rwX", "/source"])
        .map_err(|e| anyhow!("chmod volume {volume}: {e:#}"))?;
    Ok(())
}

fn list(ctx: &Ctx, d: &Client, volume: &str, dir: &str) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    d.run_busybox(ctx, &[format!("{volume}:/source")], None, Some(&mut out), &["ls", "-A", dir])
        .map_err(|e| anyhow!("list {dir} in volume {volume}: {e:#}"))?;
    Ok(String::from_utf8_lossy(&out).lines().map(str::trim).filter(|n| !n.is_empty()).map(String::from).collect())
}

fn prepare_replace(ctx: &Ctx, d: &Client, volume: &str, opts: &RestoreOptions<'_>) -> anyhow::Result<()> {
    let mut names = list(ctx, d, volume, "/source")?;
    if names.iter().any(|n| n == PREVIOUS_DIR) {
        opts.logf("An interrupted restore left the previous data aside; putting it back first ...");
        rollback(ctx, d, volume)?;
        names = list(ctx, d, volume, "/source")?;
    }
    busybox(ctx, d, volume, &["mkdir", &format!("/source/{PREVIOUS_DIR}")])
        .map_err(|e| anyhow!("prepare volume {volume}: {e:#}"))?;
    if names.is_empty() {
        return Ok(());
    }
    let mut args = vec!["mv".to_string(), "--".into()];
    args.extend(names.iter().map(|n| format!("/source/{n}")));
    args.push(format!("/source/{PREVIOUS_DIR}/"));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Err(e) = busybox(ctx, d, volume, &args) {
        if let Err(re) = rollback(&ctx.without_cancel(), d, volume) {
            bail!("move the current data aside: {e:#} (rollback: {re:#})");
        }
        bail!("move the current data aside: {e:#}");
    }
    Ok(())
}

fn rollback(ctx: &Ctx, d: &Client, volume: &str) -> anyhow::Result<()> {
    let names = list(ctx, d, volume, "/source")?;
    let mut rm = vec!["rm".to_string(), "-rf".into(), "--".into()];
    rm.extend(names.iter().filter(|n| *n != PREVIOUS_DIR).map(|n| format!("/source/{n}")));
    if rm.len() > 3 {
        busybox(ctx, d, volume, &rm.iter().map(String::as_str).collect::<Vec<_>>())?;
    }
    let prev = list(ctx, d, volume, &format!("/source/{PREVIOUS_DIR}"))?;
    if !prev.is_empty() {
        let mut mv = vec!["mv".to_string(), "--".into()];
        mv.extend(prev.iter().map(|n| format!("/source/{PREVIOUS_DIR}/{n}")));
        mv.push("/source/".into());
        busybox(ctx, d, volume, &mv.iter().map(String::as_str).collect::<Vec<_>>())?;
    }
    busybox(ctx, d, volume, &["rmdir", &format!("/source/{PREVIOUS_DIR}")])
}

fn extract(ctx: &Ctx, d: &Client, archive: &Path, volume: &str, strip: usize) -> anyhow::Result<SanitizeStats> {
    let rc = super::open(archive)?;
    let (mut pr, pw) = std::io::pipe()?;
    std::thread::scope(|s| {
        let h = s.spawn(move || {
            let mut pw = pw;
            let r = sanitize(BufReader::with_capacity(1 << 20, rc), &mut pw, strip);
            drop(pw);
            r
        });
        let err = d.run_busybox(
            ctx,
            &[format!("{volume}:/source")],
            Some(&mut pr),
            None,
            &["tar", "-xf", "-", "-C", "/source"],
        );
        drop(pr);
        let res = h.join().map_err(|_| anyhow!("sanitize panicked"))?;
        let st = res.map_err(|e| anyhow!("{}: {e:#}", super::base(archive)))?;
        err.map_err(|e| anyhow!("extract into volume {volume}: {e:#}"))?;
        Ok(st)
    })
}

/// What [`sanitize`] kept and dropped.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SanitizeStats {
    /// Entries copied.
    pub entries: usize,
    /// Skipped: they could expose files outside Data to players.
    pub symlinks: usize,
    /// Skipped: devices, FIFOs.
    pub special: usize,
}

fn has_dot_dot(name: &str) -> bool {
    name.split('/').any(|p| p == "..")
}

/// Copies a tar stream, dropping `strip` leading path components and the
/// vttctl manifest. Paths with ".." are rejected. Symbolic links, devices
/// and FIFOs are skipped; hard links must point to a file already copied;
/// setuid, setgid and sticky bits are cleared.
pub fn sanitize(r: impl Read, w: &mut impl Write, strip: usize) -> anyhow::Result<SanitizeStats> {
    let mut tr = tar::Reader::new(r);
    let mut tw = tar::Writer::new(w);
    let mut st = SanitizeStats::default();
    let mut files = HashSet::new();
    while let Some((h, mut e)) = tr.next_entry()? {
        if h.name.trim_matches('/') == MANIFEST_NAME {
            continue;
        }
        if has_dot_dot(&h.name) {
            bail!("unsafe path {:?}", h.name);
        }
        let Some(name) = strip_name(&h.name, strip) else { continue };
        let mut out = tar::Header {
            name: name.clone(),
            mode: h.mode & 0o777,
            mtime: h.mtime,
            uid: h.uid,
            gid: h.gid,
            typeflag: h.typeflag,
            ..Default::default()
        };
        match h.typeflag {
            tar::TYPE_REG | tar::TYPE_REG_A => {
                out.typeflag = tar::TYPE_REG;
                out.size = h.size;
            }
            tar::TYPE_DIR => {}
            tar::TYPE_SYMLINK => {
                st.symlinks += 1;
                continue;
            }
            tar::TYPE_LINK => {
                let target = strip_name(&h.linkname, strip);
                match target {
                    Some(t) if !has_dot_dot(&h.linkname) && files.contains(&t) => out.linkname = t,
                    _ => bail!("unsafe hard link {:?} -> {:?}", h.name, h.linkname),
                }
            }
            _ => {
                st.special += 1;
                continue;
            }
        }
        tw.write_header(&out)?;
        if out.typeflag == tar::TYPE_REG {
            let n = std::io::copy(&mut e, &mut tw)?;
            if n != out.size {
                bail!("archive/tar: unexpected EOF");
            }
            files.insert(name);
        }
        st.entries += 1;
    }
    if st.entries == 0 {
        bail!("the archive is empty");
    }
    tw.finish()?;
    Ok(st)
}
