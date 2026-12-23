//! Download and verify vttctl releases for `vttctl self-update`, with the
//! same checks as install.sh: the SHA-256 checksum from checksums.txt and,
//! when cosign is installed, the Sigstore signature of checksums.txt made by
//! the release workflow.

use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::ctx::Ctx;
use crate::encoding::hex;
use crate::execx::{Cmd, Runner};

/// The GitHub repository vttctl is released from.
pub const REPO: &str = "llozanos81/vttctl";

/// The API URL of the newest release.
pub const LATEST_API: &str = "https://api.github.com/repos/llozanos81/vttctl/releases/latest";

/// The signer of checksums.txt (see install.sh).
const SIGNER_RE: &str = r"^https://github.com/llozanos81/vttctl/\.github/workflows/release\.yml@refs/tags/v";
const ISSUER: &str = "https://token.actions.githubusercontent.com";

const MAX_BINARY: u64 = 256 << 20;
const MAX_CHECKSUMS: u64 = 1 << 20;

/// The directory with a release's files: tag "latest" or e.g. "v1.2.3".
/// `mirror` (VTTCTL_DOWNLOAD_URL) overrides it.
pub fn base_url(tag: &str, mirror: &str) -> String {
    if !mirror.is_empty() {
        return mirror.trim_end_matches('/').to_string();
    }
    if tag.is_empty() || tag == "latest" {
        return format!("https://github.com/{REPO}/releases/latest/download");
    }
    format!("https://github.com/{REPO}/releases/download/{tag}")
}

/// The release architecture name (Go's GOARCH) of this binary.
pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

/// The release file for an architecture (`amd64`, `arm64`).
pub fn asset(arch: &str) -> String {
    format!("vttctl_linux_{arch}")
}

/// A release version vX.Y.Z[-pre].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Version {
    /// X.
    pub major: u64,
    /// Y.
    pub minor: u64,
    /// Z.
    pub patch: u64,
    /// The pre-release, "" for a release.
    pub pre: String,
}

static VERSION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^v?(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$").unwrap_or_else(|_| unreachable!()));

/// `git describe` suffixes (commits after a tag, dirty trees), which are
/// not releases.
static DEV_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|-)\d+-g[0-9a-f]+|dirty").unwrap_or_else(|_| unreachable!()));

/// Parse a release version. Development builds ("dev", a commit hash,
/// "v1.2.3-4-gabcdef") are not releases and return `None`.
pub fn parse_version(s: &str) -> Option<Version> {
    let m = VERSION_RE.captures(s.trim())?;
    let pre = m.get(4).map_or("", |p| p.as_str());
    if DEV_RE.is_match(pre) {
        return None;
    }
    let n = |i: usize| m.get(i).and_then(|x| x.as_str().parse().ok()).unwrap_or(0);
    Some(Version { major: n(1), minor: n(2), patch: n(3), pre: pre.to_string() })
}

/// Order versions; a pre-release sorts before its release.
pub fn compare(a: &Version, b: &Version) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    (a.major, a.minor, a.patch).cmp(&(b.major, b.minor, b.patch)).then_with(|| match (a.pre.as_str(), b.pre.as_str()) {
        (x, y) if x == y => Equal,
        ("", _) => Greater,
        (_, "") => Less,
        (x, y) => x.cmp(y),
    })
}

/// Whether `candidate` is a release newer than `current`. False when
/// either is not a release version.
pub fn newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(c), Some(v)) => compare(&c, &v).is_gt(),
        _ => false,
    }
}

fn get(ctx: &Ctx, url: &str, user_agent: &str) -> anyhow::Result<crate::http::Response> {
    let resp = crate::http::get_with(ctx, url, &[("User-Agent", user_agent)])?;
    let st = resp.status();
    if st != 200 {
        bail!("GET {}: {} {}", crate::http::redact(url), st.as_u16(), st.canonical_reason().unwrap_or(""));
    }
    Ok(resp)
}

/// The newest release's tag from GitHub's API.
pub fn latest(ctx: &Ctx, api_url: &str, user_agent: &str) -> anyhow::Result<String> {
    let ctx = ctx.with_timeout(Duration::from_secs(30));
    let resp = get(&ctx, api_url, user_agent).context("find the latest vttctl release")?;
    let body = crate::http::read_limited(resp, 1 << 20).context("find the latest vttctl release")?;
    #[derive(serde::Deserialize)]
    struct Rel {
        #[serde(default)]
        tag_name: String,
    }
    let rel: Rel = serde_json::from_slice(&body).context("parse the latest vttctl release")?;
    if parse_version(&rel.tag_name).is_none() {
        bail!("the latest release has an unexpected tag {:?}", rel.tag_name);
    }
    Ok(rel.tag_name)
}

fn download(ctx: &Ctx, url: &str, dst: &Path, user_agent: &str, limit: u64) -> anyhow::Result<()> {
    let resp = get(ctx, url, user_agent)?;
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(dst)
        .with_context(|| format!("create {}", dst.display()))?;
    let n = io::copy(&mut resp.into_body().into_reader().take(limit + 1), &mut f)
        .with_context(|| format!("download {}", crate::http::redact(url)))?;
    f.sync_all()?;
    if n > limit {
        bail!("{} is larger than {} MiB", crate::http::redact(url), limit >> 20);
    }
    Ok(())
}

/// Fetch `asset` and checksums.txt from `base` into `dir` and check the
/// asset's SHA-256. Returns the asset's path.
pub fn download_release(ctx: &Ctx, base: &str, asset: &str, dir: &Path, user_agent: &str) -> anyhow::Result<PathBuf> {
    let bin = dir.join(asset);
    download(ctx, &format!("{base}/{asset}"), &bin, user_agent, MAX_BINARY)
        .with_context(|| format!("download {asset}"))?;
    let sums = dir.join("checksums.txt");
    download(ctx, &format!("{base}/checksums.txt"), &sums, user_agent, MAX_CHECKSUMS)
        .context("download checksums.txt")?;
    let want = checksum_for(&std::fs::read_to_string(&sums)?, asset)?;
    if file_sha256(&bin)? != want {
        bail!("checksum mismatch for {asset}: do not install this file");
    }
    Ok(bin)
}

fn checksum_for(sums: &str, asset: &str) -> anyhow::Result<String> {
    for line in sums.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() == 2 && fields[1].strip_prefix('*').unwrap_or(fields[1]) == asset {
            if fields[0].len() != 64 || !fields[0].bytes().all(|b| b.is_ascii_hexdigit()) {
                bail!("checksums.txt: bad checksum for {asset}");
            }
            return Ok(fields[0].to_ascii_lowercase());
        }
    }
    bail!("checksums.txt has no entry for {asset}")
}

fn file_sha256(path: &Path) -> anyhow::Result<String> {
    let mut f = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut h = Sha256::new();
    io::copy(&mut f, &mut h)?;
    Ok(hex(&h.finalize()))
}

/// Check the signature when cosign is there (VTTCTL_VERIFY in install.sh).
pub const VERIFY_AUTO: &str = "auto";
/// Fail without cosign or a signature.
pub const VERIFY_REQUIRE: &str = "require";
/// Do not check the signature.
pub const VERIFY_SKIP: &str = "skip";

/// Why [`verify_signature`] did not check anything in mode auto.
#[derive(Debug)]
pub struct NoCosign;

impl std::fmt::Display for NoCosign {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cosign is not installed")
    }
}

impl std::error::Error for NoCosign {}

/// Check the Sigstore bundle of checksums.txt (already in `dir`) with
/// cosign. In mode auto, returns a [`NoCosign`] error for the caller to
/// report when cosign is missing or the release has no bundle.
pub fn verify_signature(
    ctx: &Ctx,
    r: &dyn Runner,
    base: &str,
    dir: &Path,
    mode: &str,
    user_agent: &str,
) -> anyhow::Result<()> {
    match mode {
        VERIFY_SKIP => return Ok(()),
        VERIFY_AUTO | VERIFY_REQUIRE => {}
        _ => bail!("--verify must be auto, require or skip, not {mode:?}"),
    }
    if r.look_path("cosign").is_err() {
        if mode == VERIFY_REQUIRE {
            bail!(
                "cosign is required to verify the signature (https://docs.sigstore.dev/cosign/system_config/installation/)"
            );
        }
        return Err(NoCosign.into());
    }
    let bundle = dir.join("checksums.txt.sigstore.json");
    if let Err(e) = download(ctx, &format!("{base}/checksums.txt.sigstore.json"), &bundle, user_agent, MAX_CHECKSUMS) {
        if mode == VERIFY_REQUIRE {
            return Err(e.context("this release has no signature"));
        }
        return Err(NoCosign.into());
    }
    let args = [
        "verify-blob".to_string(),
        "--bundle".into(),
        bundle.display().to_string(),
        "--certificate-identity-regexp".into(),
        SIGNER_RE.into(),
        "--certificate-oidc-issuer".into(),
        ISSUER.into(),
        dir.join("checksums.txt").display().to_string(),
    ];
    r.output(ctx, Cmd::new("cosign", args))
        .map_err(|e| anyhow!("signature check failed for checksums.txt: do not install this release: {e:#}"))?;
    Ok(())
}

/// Whether `err` is a [`NoCosign`].
pub fn is_no_cosign(err: &anyhow::Error) -> bool {
    err.downcast_ref::<NoCosign>().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execx::{Fake, Response};

    #[test]
    fn versions() {
        for (a, b, want) in [
            ("v1.2.0", "v1.1.9", true),
            ("v1.10.0", "v1.9.0", true),
            ("v1.2.0", "v1.2.0", false),
            ("v1.2.0", "v1.2.0-rc.1", true),
            ("v1.2.0-rc.2", "v1.2.0-rc.1", true),
            ("v2.0.0", "dev", false),
            ("v2.0.0", "v1.0.0-3-gabcdef1", false),
            ("v2.0.0", "v1.0.0-dirty", false),
            ("", "v1.0.0", false),
        ] {
            assert_eq!(newer(a, b), want, "newer({a:?}, {b:?})");
        }
        assert_eq!(base_url("v1.2.3", ""), "https://github.com/llozanos81/vttctl/releases/download/v1.2.3");
        assert_eq!(base_url("", "https://m/x/"), "https://m/x");
        assert_eq!(base_url("latest", ""), "https://github.com/llozanos81/vttctl/releases/latest/download");
        assert_eq!(asset("arm64"), "vttctl_linux_arm64");
        assert_eq!(LATEST_API, format!("https://api.github.com/repos/{REPO}/releases/latest"));
    }

    fn release_server(binary: &'static [u8], sums: String) -> String {
        let sums: &'static str = Box::leak(sums.into_boxed_str());
        crate::http::testserver::serve(move |p| match p {
            "/vttctl_linux_amd64" => (200, binary.to_vec()),
            "/checksums.txt" => (200, sums.as_bytes().to_vec()),
            "/latest" => (200, br#"{"tag_name":"v1.3.0"}"#.to_vec()),
            "/badtag" => (200, br#"{"tag_name":"nightly"}"#.to_vec()),
            _ => (404, Vec::new()),
        })
    }

    #[test]
    fn download_checks_the_checksum() {
        let ctx = Ctx::background();
        let dir = crate::testutil::tempdir("selfupdate");
        let good = hex(&Sha256::digest(b"binary"));
        let base = release_server(b"binary", format!("{good}  *vttctl_linux_amd64\n{good}  other\n"));
        let bin = download_release(&ctx, &base, "vttctl_linux_amd64", &dir, "ua").unwrap();
        assert_eq!(std::fs::read(&bin).unwrap(), b"binary");

        let base = release_server(b"tampered", format!("{good}  vttctl_linux_amd64\n"));
        let err = download_release(&ctx, &base, "vttctl_linux_amd64", &dir, "ua").unwrap_err();
        assert!(format!("{err:#}").contains("checksum mismatch"), "{err:#}");

        let err = download_release(&ctx, &base, "vttctl_linux_arm64", &dir, "ua").unwrap_err();
        assert!(format!("{err:#}").contains("download vttctl_linux_arm64: GET"), "{err:#}");
        assert!(format!("{err:#}").contains("404"), "{err:#}");

        assert_eq!(latest(&ctx, &format!("{base}/latest"), "ua").unwrap(), "v1.3.0");
        assert!(latest(&ctx, &format!("{base}/badtag"), "ua").is_err());
        assert!(checksum_for("abc  vttctl_linux_amd64\n", "vttctl_linux_amd64").is_err());
    }

    #[test]
    fn signature_modes() {
        let ctx = Ctx::background();
        let dir = crate::testutil::tempdir("selfupdate-sig");
        let base = release_server(b"binary", String::new());
        let f = Fake::new();
        f.missing("cosign");
        assert!(verify_signature(&ctx, &f, &base, &dir, VERIFY_SKIP, "ua").is_ok());
        assert!(is_no_cosign(&verify_signature(&ctx, &f, &base, &dir, VERIFY_AUTO, "ua").unwrap_err()));
        let err = verify_signature(&ctx, &f, &base, &dir, VERIFY_REQUIRE, "ua").unwrap_err();
        assert!(err.to_string().contains("cosign is required"));
        assert!(verify_signature(&ctx, &f, &base, &dir, "maybe", "ua").is_err());

        // cosign is there but the release has no bundle.
        let f = Fake::new();
        assert!(is_no_cosign(&verify_signature(&ctx, &f, &base, &dir, VERIFY_AUTO, "ua").unwrap_err()));
        let err = verify_signature(&ctx, &f, &base, &dir, VERIFY_REQUIRE, "ua").unwrap_err();
        assert!(format!("{err:#}").starts_with("this release has no signature"), "{err:#}");
    }

    #[test]
    fn cosign_argv() {
        let ctx = Ctx::background();
        let dir = crate::testutil::tempdir("selfupdate-cosign");
        let base = crate::http::testserver::serve(|_| (200, b"{}".to_vec()));
        let f = Fake::new();
        verify_signature(&ctx, &f, &base, &dir, VERIFY_REQUIRE, "ua").unwrap();
        let call = f.find("cosign").unwrap();
        assert_eq!(call.args[0], "verify-blob");
        assert_eq!(call.args[4], SIGNER_RE);
        assert_eq!(call.args[6], ISSUER);
        assert!(call.args[7].ends_with("checksums.txt"));
        f.on("cosign", Response::fail("bad"));
        let err = verify_signature(&ctx, &f, &base, &dir, VERIFY_REQUIRE, "ua").unwrap_err();
        assert!(err.to_string().contains("do not install this release"), "{err:#}");
    }
}
