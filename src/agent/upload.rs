//! Resumable, chunked backup uploads. Chunks are appended to
//! `uploads/<name>` while the MD5 is computed on the way, so the checksum
//! never needs a second pass over tens of GiB. The digest state lives in
//! memory; after an agent restart the partial file is hashed once to
//! resume.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use md5::{Digest, Md5};
use serde_json::json;

use super::{Server, lock, valid_name, write_error, write_json};
use crate::backup;
use crate::httpd::{Request, Response};

/// An upload's digest of its first `size` bytes.
#[derive(Clone)]
pub(super) struct State {
    size: u64,
    h: Md5,
}

fn file_size(p: &std::path::Path) -> io::Result<u64> {
    match std::fs::metadata(p) {
        Ok(m) => Ok(m.len()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

/// Copies to two writers.
struct Tee<'a> {
    f: &'a mut File,
    h: &'a mut Md5,
}

impl Write for Tee<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.f.write(b)?;
        self.h.update(&b[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.f.flush()
    }
}

fn query_int(req: &Request<'_>, key: &str) -> Result<u64, String> {
    let v = req.query_param(key).unwrap_or_default();
    if v.is_empty() {
        return Err(format!("missing {key}"));
    }
    v.parse::<u64>().map_err(|_| format!("invalid {key} {v:?}"))
}

impl Server {
    pub(super) fn partial_path(&self, name: &str) -> PathBuf {
        self.uploads.join(name)
    }

    /// Where the Go agent kept the digest state; removed with the upload.
    pub(super) fn state_path(&self, name: &str) -> PathBuf {
        self.uploads.join(format!("{name}.md5state"))
    }

    pub(super) fn upload_status(&self, name: &str) -> Response {
        if let Err(e) = valid_name(name) {
            return write_error(400, e);
        }
        let _g = lock(&self.upload);
        match file_size(&self.partial_path(name)) {
            Ok(size) => write_json(200, &json!({"size": size, "exists": self.dir.join(name).exists()})),
            Err(e) => write_error(500, e),
        }
    }

    /// The digest of the first `size` bytes of an upload.
    fn load_state(
        &self,
        states: &mut std::collections::HashMap<String, State>,
        name: &str,
        size: u64,
    ) -> io::Result<Md5> {
        if size == 0 {
            return Ok(Md5::new());
        }
        if let Some(st) = states.get(name)
            && st.size == size
        {
            return Ok(st.h.clone());
        }
        let mut h = Md5::new();
        let n = io::copy(&mut File::open(self.partial_path(name))?.take(size), &mut h)?;
        if n != size {
            return Err(io::Error::other("the partial file is shorter than expected; restart the upload"));
        }
        Ok(h)
    }

    /// Append the body at `?offset=N` of an upload of `?total=T` bytes. A
    /// wrong offset answers 409 with the current size.
    pub(super) fn upload_chunk(&self, req: &mut Request<'_>, name: &str) -> Response {
        if let Err(e) = valid_name(name) {
            return write_error(400, e);
        }
        let offset = match query_int(req, "offset") {
            Ok(n) => n,
            Err(e) => return write_error(400, e),
        };
        let total = match query_int(req, "total") {
            Ok(n) if n > 0 => n,
            _ => return write_error(400, "total must be the file size in bytes"),
        };
        let mut states = lock(&self.upload);
        if self.dir.join(name).exists() {
            return write_error(409, format!("{name} already exists; rename the file or delete the old backup first"));
        }
        if let Err(e) = std::fs::DirBuilder::new().recursive(true).create(&self.uploads) {
            return write_error(500, e);
        }
        let partial = self.partial_path(name);
        let cur = match file_size(&partial) {
            Ok(n) => n,
            Err(e) => return write_error(500, e),
        };
        if offset != cur {
            return write_json(409, &json!({"error": "offset does not match the uploaded size", "size": cur}));
        }
        if req.header("Content-Length").and_then(|v| v.trim().parse::<u64>().ok()).is_some_and(|n| n > self.max_chunk) {
            return write_error(413, format!("chunks are limited to {} bytes", self.max_chunk));
        }
        if offset == 0 {
            match self.free(&self.uploads) {
                Err(e) => return write_error(500, format!("check free space: {e:#}")),
                Ok(free) if total > free => {
                    return write_error(
                        507,
                        format!(
                            "not enough disk space: the file needs {}, {} is free",
                            backup::human_size(total),
                            backup::human_size(free)
                        ),
                    );
                }
                Ok(_) => {}
            }
        }
        let mut h = match self.load_state(&mut states, name, cur) {
            Ok(h) => h,
            Err(e) => return write_error(409, e),
        };
        let mut f = match OpenOptions::new().create(true).append(true).mode(0o640).open(&partial) {
            Ok(f) => f,
            Err(e) => return write_error(500, e),
        };
        let limit = self.max_chunk.min(total - offset);
        let res = (|| -> io::Result<u64> {
            let n = io::copy(&mut req.body().take(limit), &mut Tee { f: &mut f, h: &mut h })?;
            let mut extra = [0u8; 1];
            if n == limit && req.body().read(&mut extra)? > 0 {
                return Err(io::Error::other("http: request body too large"));
            }
            f.sync_all()?;
            Ok(n)
        })();
        drop(f);
        match res {
            Ok(n) => {
                states.insert(name.to_string(), State { size: offset + n, h });
                write_json(200, &json!({"size": offset + n}))
            }
            Err(e) => {
                // Drop the incomplete chunk so the client can resend it.
                if let Ok(f) = OpenOptions::new().write(true).open(&partial) {
                    let _ = f.set_len(offset);
                }
                write_error(400, format!("chunk at {offset} not stored: {e}"))
            }
        }
    }

    /// Check the finished upload, move it into the backups directory with
    /// an .md5 sidecar and refresh the listing.
    pub(super) fn upload_complete(&self, req: &mut Request<'_>, name: &str) -> Response {
        if let Err(e) = valid_name(name) {
            return write_error(400, e);
        }
        let total = match query_int(req, "total") {
            Ok(n) => n,
            Err(e) => return write_error(400, e),
        };
        let mut states = lock(&self.upload);
        let (partial, fin) = (self.partial_path(name), self.dir.join(name));
        let cur = match file_size(&partial) {
            Ok(n) => n,
            Err(e) => return write_error(500, e),
        };
        if cur != total {
            return write_json(409, &json!({"error": "upload is incomplete", "size": cur}));
        }
        if fin.exists() {
            return write_error(409, format!("{name} already exists"));
        }
        let h = match self.load_state(&mut states, name, cur) {
            Ok(h) => h,
            Err(e) => return write_error(409, e),
        };
        if let Err(e) = backup::detect_strip(&partial) {
            self.discard(&mut states, name);
            return write_error(422, format!("upload discarded: {e:#}"));
        }
        if let Err(e) = std::fs::set_permissions(&partial, std::os::unix::fs::PermissionsExt::from_mode(0o644)) {
            return write_error(500, e);
        }
        // A hard link, unlike rename, fails if another upload or a backup
        // created the name meanwhile: an existing backup is never replaced.
        // File systems without hard links (CIFS, some FUSE) fall back to
        // rename after the exists check above.
        match std::fs::hard_link(&partial, &fin) {
            Ok(()) => {
                let _ = std::fs::remove_file(&partial);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return write_error(409, format!("{name} already exists"));
            }
            Err(_) => {
                if let Err(e) = std::fs::rename(&partial, &fin) {
                    return write_error(500, e);
                }
            }
        }
        states.remove(name);
        let _ = std::fs::remove_file(self.state_path(name));
        let sum = crate::encoding::hex(&h.finalize());
        let mut side = fin.into_os_string();
        side.push(".md5");
        if let Err(e) =
            crate::config::write_file_atomic(std::path::Path::new(&side), format!("{sum}  {name}\n").as_bytes(), 0o644)
        {
            return write_error(500, format!("{e:#}"));
        }
        if let Some(refresh) = &self.refresh
            && let Err(e) = refresh()
        {
            return write_error(500, format!("uploaded, but the listing was not updated: {e:#}"));
        }
        write_json(200, &json!({"file": name, "size": total, "md5": sum}))
    }

    fn discard(&self, states: &mut std::collections::HashMap<String, State>, name: &str) {
        states.remove(name);
        let _ = std::fs::remove_file(self.partial_path(name));
        let _ = std::fs::remove_file(self.state_path(name));
    }

    pub(super) fn upload_abort(&self, name: &str) -> Response {
        if let Err(e) = valid_name(name) {
            return write_error(400, e);
        }
        let mut states = lock(&self.upload);
        self.discard(&mut states, name);
        write_json(200, &json!({"size": 0}))
    }
}
