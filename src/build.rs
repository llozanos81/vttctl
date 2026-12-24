//! Renders the FoundryVTT Dockerfile and its build context filter.

use crate::tmpl::{Escape, Template, Value, data};

/// pm2 installed in the image, pinned so a rebuild does not pull whatever
/// npm publishes that day.
pub const PM2_VERSION: &str = "7.1.4";
/// pm2 for FoundryVTT 9 and 10 images (Node.js 16; pm2 7 needs Node.js 18).
pub const PM2_VERSION_NODE16: &str = "6.0.14";

/// Feeds `Dockerfile.tmpl`.
#[derive(Debug, Clone, Default)]
pub struct Data {
    /// Major FoundryVTT version.
    pub major: i64,
    /// Full version, e.g. "13.346".
    pub full_version: String,
    /// Node.js line, e.g. "22.x.x".
    pub node_js: String,
    /// Alpine release; "3.22" when empty.
    pub alpine: String,
    /// YYYY-MM-DD.
    pub date: String,
    /// HH:MM:SS.
    pub time: String,
}

impl Data {
    /// The pm2 version for this image.
    pub fn pm2(&self) -> &'static str {
        if self.major > 0 && self.major < 11 { PM2_VERSION_NODE16 } else { PM2_VERSION }
    }
}

/// The Dockerfile for one version. The template uses `[[ ]]` delimiters
/// because the Dockerfile contains literal Handlebars `{{ }}`.
pub fn render_dockerfile(d: &Data) -> anyhow::Result<String> {
    let src = crate::assets::template("Dockerfile.tmpl")?;
    let t = Template::parse(src, "[[", "]]", Escape::None)
        .map_err(|e| anyhow::anyhow!("parse Dockerfile template: {e:#}"))?;
    let alpine = if d.alpine.is_empty() { "3.22" } else { &d.alpine };
    t.render(&data([
        ("Major", Value::Int(d.major)),
        ("FullVersion", d.full_version.as_str().into()),
        ("NodeJS", d.node_js.as_str().into()),
        ("Alpine", alpine.into()),
        ("Date", d.date.as_str().into()),
        ("Time", d.time.as_str().into()),
        ("PM2", d.pm2().into()),
    ]))
}

/// Limits the build context (FoundryVTT/) to one extracted version and the
/// entrypoint, instead of sending every version to the daemon. For the
/// Electron "Linux" build it also drops the desktop runtime (Chromium,
/// ~700 MB): the server only runs resources/app.
pub fn docker_ignore(version: &str, electron: bool) -> String {
    let mut lines = vec![
        "# Managed by vttctl: rewritten on every build.".to_string(),
        "*".into(),
        format!("!{version}"),
        "!docker-entrypoint.sh".into(),
    ];
    if electron {
        lines.extend([
            "# Electron build: keep only the Node.js application.".to_string(),
            format!("{version}/*"),
            format!("!{version}/package.json"),
            format!("!{version}/resources"),
            format!("{version}/resources/*"),
            format!("!{version}/resources/app"),
        ]);
    }
    lines.push(String::new());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn cases() -> Vec<Data> {
        [(9, "9.280", "16.x", "3.16"), (10, "10.312", "16.x", "3.16"), (11, "11.315", "18.x.x", "3.18")]
            .into_iter()
            .chain([
                (12, "12.331", "20.x.x", "3.20"),
                (13, "13.346", "22.x.x", "3.22"),
                (14, "14.371", "24.x.x", "3.24"),
            ])
            .map(|(m, v, n, a)| Data {
                major: m,
                full_version: v.into(),
                node_js: n.into(),
                alpine: a.into(),
                date: "2026-01-02".into(),
                time: "03:04:05".into(),
            })
            .collect()
    }

    fn testdata(rel: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/build").join(rel)
    }

    /// Drops whitespace-only differences and the intended changes against
    /// the old Jinja2 template (see the Go test of the same name).
    fn normalize(s: &str) -> String {
        let mut out: Vec<String> = Vec::new();
        for l in s.split('\n') {
            let l = l.trim();
            if l.is_empty()
                || l == "ARG BUILD_VER"
                || l.contains(".npmrc")
                || l.starts_with("# Remove obsolete npmrc")
                || l == r"&& npm install -g npm@latest \"
            {
                continue;
            }
            if l.starts_with("&& npm install -g ") || l == r"&& npm cache clean --force \" {
                if out.last().map(String::as_str) != Some("<npm>") {
                    out.push("<npm>".into());
                }
                continue;
            }
            out.push(l.into());
        }
        out.join("\n")
    }

    fn before_final_run(s: &str) -> &str {
        &s[..s.find("USER foundry").unwrap()]
    }

    #[test]
    fn matches_jinja() {
        for d in cases().into_iter().filter(|d| d.major <= 13) {
            let got = render_dockerfile(&d).unwrap();
            let want = std::fs::read_to_string(testdata(&format!("jinja/Dockerfile.{}", d.major))).unwrap();
            assert_eq!(normalize(before_final_run(&got)), normalize(before_final_run(&want)), "v{}", d.major);
        }
    }

    #[test]
    fn update_patches() {
        for d in cases() {
            let got = render_dockerfile(&d).unwrap();
            let fin = &got[got.find("USER foundry").unwrap()..];
            assert_eq!(fin.contains("Update Disabled"), d.major < 12, "v{} en.json patch", d.major);
            assert_eq!(
                fin.contains("setup-menu.hbs") && fin.contains("update-notes.hbs"),
                d.major >= 11,
                "v{}",
                d.major
            );
            for l in fin.lines() {
                assert!(
                    !(l.contains("sed -i") && l.contains("/home/foundry/vtt/")),
                    "v{}: unguarded sed: {l}",
                    d.major
                );
            }
            assert!(fin.contains("       done \\\n    && touch /home/foundry/.firstboot"), "v{}", d.major);
        }
    }

    #[test]
    fn golden() {
        let update = std::env::var_os("UPDATE_GOLDEN").is_some();
        for d in cases() {
            let got = render_dockerfile(&d).unwrap();
            let path = testdata(&format!("Dockerfile.{}", d.major));
            if update {
                std::fs::write(&path, &got).unwrap();
            }
            let want = std::fs::read_to_string(&path).unwrap();
            assert!(
                got == want,
                "v{} does not match {}; run with UPDATE_GOLDEN=1 if intended",
                d.major,
                path.display()
            );
        }
    }

    #[test]
    fn final_stage_declares_build_ver() {
        for d in &cases()[..3] {
            let got = render_dockerfile(d).unwrap();
            let fin = &got[got.rfind("FROM alpine").unwrap()..];
            assert!(fin.contains("ARG BUILD_VER") && fin.contains("COPY --chown=foundry:foundry ./${BUILD_VER}/ ."));
        }
    }

    #[test]
    fn optional_work_never_fails_and_no_empty_continuations() {
        for d in cases() {
            let got = render_dockerfile(&d).unwrap();
            assert!(!got.contains("npm@latest"));
            let lines: Vec<&str> = got.split('\n').collect();
            for (i, l) in lines.iter().enumerate() {
                assert!(!(l.contains("find / ") && !l.contains("|| true")), "v{}: fatal find: {l}", d.major);
                if i > 0 && lines[i - 1].ends_with('\\') {
                    assert!(!l.trim().is_empty(), "v{}: empty continuation at line {}", d.major, i + 1);
                }
            }
        }
    }

    #[test]
    fn dockerignore() {
        let got = docker_ignore("13.346", false);
        for want in ["\n*\n", "!13.346\n", "!docker-entrypoint.sh\n"] {
            assert!(got.contains(want));
        }
        assert!(!got.contains("resources"));
        assert!(docker_ignore("12.343", true).ends_with(
            "12.343/*\n!12.343/package.json\n!12.343/resources\n12.343/resources/*\n!12.343/resources/app\n"
        ));
    }

    #[test]
    fn pm2_pinned() {
        for d in cases() {
            let got = render_dockerfile(&d).unwrap();
            let want = format!("npm install -g --ignore-scripts --no-audit --no-fund pm2@{} ", d.pm2());
            assert!(got.contains(&want) && !got.contains("@latest") && !got.contains("uuid"), "v{}", d.major);
        }
        assert_eq!(Data { major: 10, ..Default::default() }.pm2(), PM2_VERSION_NODE16);
        assert_eq!(Data { major: 11, ..Default::default() }.pm2(), PM2_VERSION);
    }
}
