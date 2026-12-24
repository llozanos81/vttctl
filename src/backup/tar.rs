//! A small tar reader and writer for backups. Input is untrusted: headers
//! are checksummed, sizes bounded by the stream, and long names (GNU `L`
//! and `K` entries, PAX `path`/`linkpath`/`size`) are read with limits.
//! The writer emits USTAR headers, with a PAX extended header when a name
//! or number does not fit.

use std::io::{self, Read, Write};

use anyhow::{anyhow, bail};

const BLOCK: usize = 512;
/// Long names and PAX records are at most this big.
const MAX_META: u64 = 1 << 20;

/// Regular file.
pub const TYPE_REG: u8 = b'0';
/// Regular file (old archives).
pub const TYPE_REG_A: u8 = 0;
/// Hard link.
pub const TYPE_LINK: u8 = b'1';
/// Symbolic link.
pub const TYPE_SYMLINK: u8 = b'2';
/// Character device.
pub const TYPE_CHAR: u8 = b'3';
/// Directory.
pub const TYPE_DIR: u8 = b'5';

/// One entry's header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Header {
    /// Path in the archive.
    pub name: String,
    /// Link target (hard and symbolic links).
    pub linkname: String,
    /// Permission bits (and setuid/setgid/sticky).
    pub mode: u32,
    /// Owner.
    pub uid: u64,
    /// Group.
    pub gid: u64,
    /// Content size.
    pub size: u64,
    /// Modification time, Unix seconds.
    pub mtime: i64,
    /// Entry type (`TYPE_*`).
    pub typeflag: u8,
}

fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

fn number(b: &[u8]) -> anyhow::Result<u64> {
    if b.first().is_some_and(|&c| c & 0x80 != 0) {
        // GNU base-256: big-endian, first byte's top bit set.
        if b[0] & 0x40 != 0 {
            bail!("archive/tar: negative number in header");
        }
        let mut n: u64 = u64::from(b[0] & 0x3f);
        for &c in &b[1..] {
            n = n
                .checked_mul(256)
                .and_then(|n| n.checked_add(u64::from(c)))
                .ok_or_else(|| anyhow!("archive/tar: number too big"))?;
        }
        return Ok(n);
    }
    let s = cstr(b);
    let s = s.trim_matches([' ', '\0']);
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|_| anyhow!("archive/tar: invalid header number {s:?}"))
}

fn checksum(block: &[u8; BLOCK]) -> (u64, i64) {
    let (mut u, mut s) = (0u64, 0i64);
    for (i, &c) in block.iter().enumerate() {
        let c = if (148..156).contains(&i) { b' ' } else { c };
        u += u64::from(c);
        s += i64::from(c as i8);
    }
    (u, s)
}

/// Reads entries from a tar stream.
pub struct Reader<R> {
    r: R,
    /// Bytes left in the current entry, then its padding.
    left: u64,
    pad: u64,
    done: bool,
}

/// The content of the current entry.
pub struct Entry<'a, R> {
    r: &'a mut Reader<R>,
}

impl<R: Read> Read for Entry<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.r.left == 0 {
            return Ok(0);
        }
        let n = buf.len().min(usize::try_from(self.r.left).unwrap_or(usize::MAX));
        let n = self.r.r.read(&mut buf[..n])?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "archive/tar: unexpected EOF"));
        }
        self.r.left -= n as u64;
        Ok(n)
    }
}

fn skip(r: &mut impl Read, n: u64) -> io::Result<()> {
    let copied = io::copy(&mut r.take(n), &mut io::sink())?;
    if copied != n {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "archive/tar: unexpected EOF"));
    }
    Ok(())
}

fn parse_pax(data: &[u8]) -> anyhow::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let sp = rest.iter().position(|&c| c == b' ').ok_or_else(|| anyhow!("archive/tar: invalid PAX record"))?;
        let len: usize = std::str::from_utf8(&rest[..sp])
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&l| l > sp + 1 && l <= rest.len())
            .ok_or_else(|| anyhow!("archive/tar: invalid PAX record"))?;
        let rec = &rest[sp + 1..len];
        let rec = rec.strip_suffix(b"\n").ok_or_else(|| anyhow!("archive/tar: invalid PAX record"))?;
        let eq = rec.iter().position(|&c| c == b'=').ok_or_else(|| anyhow!("archive/tar: invalid PAX record"))?;
        out.push((
            String::from_utf8_lossy(&rec[..eq]).into_owned(),
            String::from_utf8_lossy(&rec[eq + 1..]).into_owned(),
        ));
        rest = &rest[len..];
    }
    Ok(out)
}

impl<R: Read> Reader<R> {
    /// Reads from `r`.
    pub fn new(r: R) -> Self {
        Reader { r, left: 0, pad: 0, done: false }
    }

    fn read_block(&mut self) -> anyhow::Result<Option<[u8; BLOCK]>> {
        let mut b = [0u8; BLOCK];
        let mut got = 0;
        while got < BLOCK {
            let n = self.r.read(&mut b[got..])?;
            if n == 0 {
                if got == 0 {
                    return Ok(None);
                }
                bail!("archive/tar: unexpected EOF");
            }
            got += n;
        }
        Ok(Some(b))
    }

    fn read_meta(&mut self, size: u64) -> anyhow::Result<Vec<u8>> {
        if size > MAX_META {
            bail!("archive/tar: header entry too large");
        }
        let mut data = Vec::new();
        (&mut self.r).take(size).read_to_end(&mut data)?;
        if data.len() as u64 != size {
            bail!("archive/tar: unexpected EOF");
        }
        skip(&mut self.r, (BLOCK as u64 - size % BLOCK as u64) % BLOCK as u64)?;
        Ok(data)
    }

    /// The next entry's header, or `None` at the end of the archive. The
    /// previous entry's unread content is skipped.
    pub fn next_entry(&mut self) -> anyhow::Result<Option<(Header, Entry<'_, R>)>> {
        if self.done {
            return Ok(None);
        }
        skip(&mut self.r, self.left + self.pad)?;
        self.left = 0;
        self.pad = 0;
        let (mut long_name, mut long_link) = (None::<String>, None::<String>);
        let mut pax: Vec<(String, String)> = Vec::new();
        loop {
            let Some(b) = self.read_block()? else {
                self.done = true;
                return Ok(None);
            };
            if b.iter().all(|&c| c == 0) {
                // End of archive (the second zero block is optional).
                self.done = true;
                return Ok(None);
            }
            let want = number(&b[148..156])?;
            let (u, s) = checksum(&b);
            if want != u && i64::try_from(want).ok() != Some(s) {
                bail!("archive/tar: invalid header");
            }
            let typeflag = b[156];
            let size = number(&b[124..136])?;
            match typeflag {
                b'L' => {
                    long_name = Some(cstr(&self.read_meta(size)?));
                    continue;
                }
                b'K' => {
                    long_link = Some(cstr(&self.read_meta(size)?));
                    continue;
                }
                b'x' => {
                    pax = parse_pax(&self.read_meta(size)?)?;
                    continue;
                }
                b'g' => {
                    self.read_meta(size)?;
                    continue;
                }
                _ => {}
            }
            let mut name = cstr(&b[0..100]);
            if &b[257..262] == b"ustar" {
                let prefix = cstr(&b[345..500]);
                if !prefix.is_empty() && &b[257..263] == b"ustar\0" {
                    name = format!("{prefix}/{name}");
                }
            }
            let mut h = Header {
                name: long_name.take().unwrap_or(name),
                linkname: long_link.take().unwrap_or_else(|| cstr(&b[157..257])),
                mode: u32::try_from(number(&b[100..108])? & 0o7777).unwrap_or(0),
                uid: number(&b[108..116])?,
                gid: number(&b[116..124])?,
                size,
                mtime: i64::try_from(number(&b[136..148])?).unwrap_or(0),
                typeflag,
            };
            for (k, v) in pax.drain(..) {
                match k.as_str() {
                    "path" => h.name = v,
                    "linkpath" => h.linkname = v,
                    "size" => h.size = v.parse().map_err(|_| anyhow!("archive/tar: invalid PAX size"))?,
                    "uid" => h.uid = v.parse().unwrap_or(h.uid),
                    "gid" => h.gid = v.parse().unwrap_or(h.gid),
                    "mtime" => h.mtime = v.split('.').next().and_then(|s| s.parse().ok()).unwrap_or(h.mtime),
                    _ => {}
                }
            }
            if matches!(h.typeflag, TYPE_LINK | TYPE_SYMLINK | b'3' | b'4' | TYPE_DIR | b'6') {
                // Header-only types have no content (like Go's archive/tar).
                h.size = 0;
            }
            self.left = h.size;
            self.pad = (BLOCK as u64 - h.size % BLOCK as u64) % BLOCK as u64;
            return Ok(Some((h, Entry { r: self })));
        }
    }
}

fn octal(field: &mut [u8], n: u64) -> bool {
    let s = format!("{n:o}");
    if s.len() > field.len() - 1 {
        return false;
    }
    let len = field.len();
    let start = len - 1 - s.len();
    field[..start].fill(b'0');
    field[start..len - 1].copy_from_slice(s.as_bytes());
    field[len - 1] = 0;
    true
}

fn pax_record(k: &str, v: &str) -> String {
    // "<len> k=v\n" where len counts itself.
    let body = format!(" {k}={v}\n");
    let mut len = body.len() + 1;
    while format!("{len}").len() + body.len() != len {
        len = format!("{len}").len() + body.len();
    }
    format!("{len}{body}")
}

fn header_block(h: &Header, name: &str, link: &str, size: u64) -> [u8; BLOCK] {
    let mut b = [0u8; BLOCK];
    let n = name.as_bytes();
    b[..n.len().min(100)].copy_from_slice(&n[..n.len().min(100)]);
    octal(&mut b[100..108], u64::from(h.mode & 0o7777));
    octal(&mut b[108..116], h.uid.min(0o7777777));
    octal(&mut b[116..124], h.gid.min(0o7777777));
    octal(&mut b[124..136], size);
    octal(&mut b[136..148], u64::try_from(h.mtime.max(0)).unwrap_or(0).min(0o77777777777));
    b[156] = h.typeflag;
    let l = link.as_bytes();
    b[157..157 + l.len().min(100)].copy_from_slice(&l[..l.len().min(100)]);
    b[257..263].copy_from_slice(b"ustar\0");
    b[263..265].copy_from_slice(b"00");
    b[148..156].fill(b' ');
    let (sum, _) = checksum(&b);
    let s = format!("{sum:06o}\0 ");
    b[148..156].copy_from_slice(s.as_bytes());
    b
}

/// Writes a tar stream.
pub struct Writer<W> {
    w: W,
    left: u64,
    pad: u64,
}

impl<W: Write> Writer<W> {
    /// Writes to `w`.
    pub fn new(w: W) -> Self {
        Writer { w, left: 0, pad: 0 }
    }

    fn finish_entry(&mut self) -> io::Result<()> {
        if self.left != 0 {
            return Err(io::Error::other("archive/tar: missed writing bytes"));
        }
        let zeros = [0u8; BLOCK];
        self.w.write_all(&zeros[..usize::try_from(self.pad).unwrap_or(0)])?;
        self.pad = 0;
        Ok(())
    }

    /// Starts an entry; then write exactly `h.size` bytes of content.
    pub fn write_header(&mut self, h: &Header) -> io::Result<()> {
        self.finish_entry()?;
        let size = if matches!(h.typeflag, TYPE_REG | TYPE_REG_A) { h.size } else { 0 };
        let mut pax = String::new();
        if h.name.len() > 100 {
            pax.push_str(&pax_record("path", &h.name));
        }
        if h.linkname.len() > 100 {
            pax.push_str(&pax_record("linkpath", &h.linkname));
        }
        if size > 0o77777777777 {
            pax.push_str(&pax_record("size", &size.to_string()));
        }
        if h.uid > 0o7777777 {
            pax.push_str(&pax_record("uid", &h.uid.to_string()));
        }
        if h.gid > 0o7777777 {
            pax.push_str(&pax_record("gid", &h.gid.to_string()));
        }
        if !pax.is_empty() {
            let ph = Header {
                name: "PaxHeaders/entry".into(),
                mode: 0o644,
                mtime: h.mtime,
                typeflag: b'x',
                ..Header::default()
            };
            self.w.write_all(&header_block(&ph, &ph.name, "", pax.len() as u64))?;
            self.w.write_all(pax.as_bytes())?;
            let pad = (BLOCK - pax.len() % BLOCK) % BLOCK;
            self.w.write_all(&[0u8; BLOCK][..pad])?;
        }
        self.w.write_all(&header_block(h, &h.name, &h.linkname, size.min(0o77777777777)))?;
        self.left = size;
        self.pad = (BLOCK as u64 - size % BLOCK as u64) % BLOCK as u64;
        Ok(())
    }

    /// Pads the current entry without writing the end-of-archive blocks,
    /// so another tar stream can follow.
    pub fn flush_entry(&mut self) -> io::Result<()> {
        self.finish_entry()?;
        self.w.flush()
    }

    /// Ends the archive (two zero blocks) and returns the writer.
    pub fn finish(mut self) -> io::Result<W> {
        self.finish_entry()?;
        self.w.write_all(&[0u8; BLOCK * 2])?;
        self.w.flush()?;
        Ok(self.w)
    }
}

impl<W: Write> Write for Writer<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() as u64 > self.left {
            return Err(io::Error::other("archive/tar: write too long"));
        }
        let n = self.w.write(buf)?;
        self.left -= n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(data: &[u8]) -> Vec<(Header, Vec<u8>)> {
        let mut r = Reader::new(data);
        let mut out = Vec::new();
        while let Some((h, mut e)) = r.next_entry().unwrap() {
            let mut b = Vec::new();
            e.read_to_end(&mut b).unwrap();
            out.push((h, b));
        }
        out
    }

    #[test]
    fn round_trip_with_long_names() {
        let long = format!("Data/{}/file.txt", "x".repeat(150));
        let mut w = Writer::new(Vec::new());
        for (name, body, t) in
            [("Data/", "", TYPE_DIR), ("Data/a.txt", "hello", TYPE_REG), (long.as_str(), "long", TYPE_REG)]
        {
            let h = Header {
                name: name.into(),
                mode: 0o644,
                size: body.len() as u64,
                mtime: 1_700_000_000,
                typeflag: t,
                ..Default::default()
            };
            w.write_header(&h).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        let link = Header {
            name: "Data/b.txt".into(),
            linkname: "Data/a.txt".into(),
            typeflag: TYPE_LINK,
            ..Default::default()
        };
        w.write_header(&link).unwrap();
        let data = w.finish().unwrap();
        let got = entries(&data);
        assert_eq!(got.len(), 4);
        assert_eq!(
            (got[1].0.name.as_str(), got[1].1.as_slice(), got[1].0.mtime),
            ("Data/a.txt", b"hello".as_slice(), 1_700_000_000)
        );
        assert_eq!((got[2].0.name.as_str(), got[2].1.as_slice()), (long.as_str(), b"long".as_slice()));
        assert_eq!((got[3].0.typeflag, got[3].0.linkname.as_str()), (TYPE_LINK, "Data/a.txt"));
    }

    #[test]
    fn rejects_corrupt_headers() {
        let mut w = Writer::new(Vec::new());
        w.write_header(&Header { name: "a".into(), size: 1, typeflag: TYPE_REG, ..Default::default() }).unwrap();
        w.write_all(b"x").unwrap();
        let mut data = w.finish().unwrap();
        data[0] = b'b';
        assert!(Reader::new(data.as_slice()).next_entry().is_err());
        // Truncated content.
        let mut w = Writer::new(Vec::new());
        w.write_header(&Header { name: "a".into(), size: 1000, typeflag: TYPE_REG, ..Default::default() }).unwrap();
        w.write_all(&[1u8; 1000]).unwrap();
        let data = w.finish().unwrap();
        let mut r = Reader::new(&data[..700]);
        let (_, mut e) = r.next_entry().unwrap().unwrap();
        assert!(e.read_to_end(&mut Vec::new()).is_err());
        assert_eq!(pax_record("path", "x"), "9 path=x\n");
        assert_eq!(pax_record("path", &"y".repeat(5)), "14 path=yyyyy\n");
    }

    /// Interoperability with the system's tar (GNU or busybox), when there
    /// is one: it reads what we write, and we read what it writes.
    #[test]
    fn system_tar_interop() {
        let Ok(tar) = crate::execx::look_path("tar", std::env::var_os("PATH").unwrap_or_default()) else { return };
        let dir = crate::testutil::tempdir("tar-interop");
        let long = format!("Data/{}/w.json", "d".repeat(120));
        let mut w = Writer::new(Vec::new());
        for (name, body) in [("Data/a.txt", "hello"), (long.as_str(), "{}")] {
            w.write_header(&Header {
                name: name.into(),
                mode: 0o644,
                size: body.len() as u64,
                typeflag: TYPE_REG,
                ..Default::default()
            })
            .unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        std::fs::write(dir.join("ours.tar"), w.finish().unwrap()).unwrap();
        let out = std::process::Command::new(&tar).arg("-tf").arg(dir.join("ours.tar")).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let listed = String::from_utf8_lossy(&out.stdout);
        assert!(listed.contains("Data/a.txt") && listed.contains(&long), "{listed}");

        let src = dir.join("src");
        std::fs::create_dir_all(src.join("d".repeat(120))).unwrap();
        std::fs::write(src.join("d".repeat(120)).join("f.txt"), "content").unwrap();
        let st = std::process::Command::new(&tar)
            .arg("-cf")
            .arg(dir.join("theirs.tar"))
            .arg("-C")
            .arg(&dir)
            .arg("src")
            .status()
            .unwrap();
        assert!(st.success());
        let data = std::fs::read(dir.join("theirs.tar")).unwrap();
        let mut r = Reader::new(data.as_slice());
        let mut found = false;
        while let Some((h, mut e)) = r.next_entry().unwrap() {
            if h.name.ends_with("f.txt") {
                let mut b = String::new();
                e.read_to_string(&mut b).unwrap();
                assert_eq!(b, "content");
                assert!(h.name.len() > 100, "{}", h.name);
                found = true;
            }
        }
        assert!(found);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
