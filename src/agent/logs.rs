//! The log viewer: vttctl's own log, the Compose containers and saved job
//! logs, by fixed source IDs only.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::json;

use super::{JOB_ID_RE, Server, err500, write_error, write_json};
use crate::ctx::Ctx;
use crate::docker::LogContainer;
use crate::httpd::{Request, Response};

const DEFAULT_LOG_TAIL: usize = 500;
const MAX_LOG_TAIL: usize = 20000;
const DOWNLOAD_LOG_TAIL: usize = 100_000;
const MAX_JOB_LOGS: usize = 50;
const READ_BLOCK: u64 = 64 << 10;
pub(super) const MAX_TAIL_BYTES: usize = 8 << 20;

/// Lists vttctl's Compose containers and reads their logs.
pub trait ContainerLogger: Send + Sync {
    /// Both projects' containers.
    fn containers(&self, ctx: &Ctx) -> anyhow::Result<Vec<LogContainer>>;
    /// A container's last `tail` lines.
    fn logs(&self, ctx: &Ctx, id: &str, tail: usize) -> anyhow::Result<String>;
}

impl ContainerLogger for std::sync::Arc<crate::docker::Client> {
    fn containers(&self, ctx: &Ctx) -> anyhow::Result<Vec<LogContainer>> {
        crate::docker::containers(self, ctx)
    }
    fn logs(&self, ctx: &Ctx, id: &str, tail: usize) -> anyhow::Result<String> {
        crate::docker::container_logs(self, ctx, id, tail)
    }
}

/// One log the page can show. Only these IDs are accepted, so a request
/// can never name an arbitrary file or container.
#[derive(Debug, Clone, Serialize, Default)]
pub struct LogSource {
    /// `vttctl`, `vttctl.1`, `container:<project>:<service>` or `job:<id>`.
    pub id: String,
    /// The page's section.
    pub group: String,
    /// Shown in the list.
    pub title: String,
    /// File size in bytes.
    #[serde(skip_serializing_if = "is_zero")]
    pub size: u64,
    /// The container's state.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub state: String,
    #[serde(skip)]
    path: Option<PathBuf>,
    #[serde(skip)]
    container: String,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn saved_job_logs(dir: &Path) -> Vec<LogSource> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<LogSource> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".log")?;
            let meta = e.metadata().ok()?;
            if !JOB_ID_RE.is_match(id) || !meta.is_file() {
                return None;
            }
            Some(LogSource {
                id: format!("job:{id}"),
                group: "Finished jobs".into(),
                title: id.into(),
                size: meta.len(),
                path: Some(e.path()),
                ..LogSource::default()
            })
        })
        .collect();
    // Job IDs start with the date: newest first.
    out.sort_by(|a, b| b.id.cmp(&a.id));
    out.truncate(MAX_JOB_LOGS);
    out
}

/// The last `n` lines of a file, reading it backwards in blocks so a
/// large log costs only what is shown, and never more than
/// [`MAX_TAIL_BYTES`]. The flag reports that earlier lines exist.
pub(super) fn tail_lines(path: &Path, n: usize) -> std::io::Result<(Vec<String>, bool)> {
    let mut f = File::open(path)?;
    let mut end = f.metadata()?.len();
    let mut buf: Vec<u8> = Vec::new();
    while end > 0 && buf.len() < MAX_TAIL_BYTES && buf.iter().filter(|&&b| b == b'\n').count() <= n {
        let want = READ_BLOCK.min((MAX_TAIL_BYTES - buf.len()) as u64);
        let start = end.saturating_sub(want);
        let mut block = vec![0u8; usize::try_from(end - start).unwrap_or(0)];
        f.seek(SeekFrom::Start(start))?;
        f.read_exact(&mut block)?;
        block.extend_from_slice(&buf);
        buf = block;
        end = start;
    }
    let mut all = split_lines(&String::from_utf8_lossy(&buf));
    if end > 0 && !all.is_empty() {
        all.remove(0); // the first line may be partial
    }
    if all.len() > n {
        return Ok((all.split_off(all.len() - n), true));
    }
    Ok((all, end > 0))
}

fn split_lines(s: &str) -> Vec<String> {
    let s = s.strip_suffix('\n').unwrap_or(s);
    if s.is_empty() {
        return Vec::new();
    }
    s.split('\n').map(String::from).collect()
}

fn level(name: &str) -> Option<u8> {
    match name {
        "DEBUG" => Some(0),
        "INFO" => Some(1),
        "WARN" => Some(2),
        "ERROR" => Some(3),
        _ => None,
    }
}

/// Lines containing `q` (case-insensitive) and, when `lvl` is set, vttctl
/// lines of that level or higher.
pub(super) fn filter_lines(lines: Vec<String>, q: &str, lvl: &str) -> Vec<String> {
    let q = q.to_lowercase();
    let min = level(&lvl.to_uppercase());
    if min.is_none() && q.is_empty() {
        return lines;
    }
    lines
        .into_iter()
        .filter(|l| q.is_empty() || l.to_lowercase().contains(&q))
        .filter(|l| min.is_none_or(|m| line_level(l) >= m))
        .collect()
}

/// Reads "[ts] [LEVEL] …"; other lines count as INFO.
fn line_level(l: &str) -> u8 {
    l.split_once("] [").and_then(|(_, rest)| rest.split_once(']')).and_then(|(lv, _)| level(lv)).unwrap_or(1)
}

/// A source ID as a download name made only of letters, digits, '.', '_'
/// and '-', safe inside a quoted header value.
pub(super) fn log_file_name(id: &str) -> String {
    let mut s: String =
        id.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    s.push_str(".log");
    s
}

impl Server {
    fn log_sources(&self, ctx: &Ctx) -> anyhow::Result<Vec<LogSource>> {
        let mut out = Vec::new();
        if let Some(dir) = &self.log_dir {
            for (id, name) in [("vttctl", "vttctl.log"), ("vttctl.1", "vttctl.log.1")] {
                let path = dir.join(name);
                if let Ok(m) = std::fs::metadata(&path) {
                    out.push(LogSource {
                        id: id.into(),
                        group: "vttctl".into(),
                        title: name.into(),
                        size: m.len(),
                        path: Some(path),
                        ..LogSource::default()
                    });
                }
            }
        }
        if let Some(cl) = &self.container_logs {
            for c in cl.containers(ctx)? {
                out.push(LogSource {
                    id: format!("container:{}:{}", c.project, c.service),
                    group: "Containers".into(),
                    title: format!("{} / {}", c.project, c.service),
                    state: c.state,
                    container: c.id,
                    ..LogSource::default()
                });
            }
        }
        if let Some(dir) = &self.log_dir {
            out.extend(saved_job_logs(&dir.join("jobs")));
        }
        Ok(out)
    }

    pub(super) fn list_logs(&self, req: &mut Request<'_>) -> Response {
        match self.log_sources(&req.ctx) {
            Ok(src) => write_json(200, &json!({"sources": src})),
            Err(e) => err500(e),
        }
    }

    /// The last lines of one source, optionally filtered by a
    /// case-insensitive text and a minimum level, or the whole of it.
    pub(super) fn read_log(&self, req: &mut Request<'_>) -> Response {
        let q = |k: &str| req.query_param(k).unwrap_or_default();
        let mut tail = DEFAULT_LOG_TAIL;
        let t = q("tail");
        if !t.is_empty() {
            match t.parse::<usize>() {
                Ok(n) if n >= 1 => tail = n.min(MAX_LOG_TAIL),
                _ => return write_error(400, "tail must be a positive number"),
            }
        }
        let sources = match self.log_sources(&req.ctx) {
            Ok(s) => s,
            Err(e) => return err500(e),
        };
        let want = q("source");
        let Some(src) = sources.into_iter().rfind(|s| s.id == want) else {
            return write_error(404, format!("unknown log {want:?}"));
        };
        if q("download") == "1" {
            return self.download_log(&req.ctx, &src);
        }
        let read = match &src.path {
            Some(p) => tail_lines(p, tail).map_err(anyhow::Error::from),
            None => self.container_text(&req.ctx, &src.container, tail).map(|t| {
                let lines = split_lines(&t);
                let truncated = lines.len() >= tail;
                (lines, truncated)
            }),
        };
        let (lines, truncated) = match read {
            Ok(r) => r,
            Err(e) => return err500(e),
        };
        let lines = filter_lines(lines, &q("q"), &q("level"));
        let mut text = lines.join("\n");
        if !text.is_empty() {
            text.push('\n');
        }
        write_json(200, &json!({"source": src, "text": text, "lines": lines.len(), "truncated": truncated}))
    }

    fn container_text(&self, ctx: &Ctx, id: &str, tail: usize) -> anyhow::Result<String> {
        match &self.container_logs {
            Some(cl) => cl.logs(ctx, id, tail),
            None => Ok(String::new()),
        }
    }

    fn download_log(&self, ctx: &Ctx, src: &LogSource) -> Response {
        let name = src
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or_else(|| log_file_name(&src.id), |n| n.to_string_lossy().into_owned());
        let body = match &src.path {
            Some(p) => std::fs::read(p).map_err(anyhow::Error::from),
            None => self.container_text(ctx, &src.container, DOWNLOAD_LOG_TAIL).map(String::into_bytes),
        };
        match body {
            Ok(b) => Response::status(200)
                .header("Content-Type", "text/plain; charset=utf-8")
                .header("Content-Disposition", format!("attachment; filename=\"{name}\""))
                .bytes(b),
            Err(e) => err500(e),
        }
    }
}
