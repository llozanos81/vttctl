//! nginx user files for /admin and /backups: glibc's SHA-512 crypt and
//! the password rule.

use std::io::Read;

use anyhow::{anyhow, bail};
use sha2::{Digest, Sha512};

/// The crypt(3) base64 alphabet.
pub const CRYPT_ALPHABET: &str = "./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

fn repeat(digest: &[u8], n: usize) -> Vec<u8> {
    digest.iter().copied().cycle().take(n).collect()
}

/// glibc's SHA-512 crypt ("$6$salt$hash", 5000 rounds), which nginx
/// accepts in auth_basic_user_file on Alpine (musl).
pub fn sha512_crypt(password: &str, salt: &str) -> String {
    let salt = &salt[..salt.len().min(16)];
    let (key, s) = (password.as_bytes(), salt.as_bytes());

    let alt: Vec<u8> = Sha512::new().chain_update(key).chain_update(s).chain_update(key).finalize().to_vec();
    let mut a = Sha512::new().chain_update(key).chain_update(s);
    let mut cnt = key.len();
    while cnt > 64 {
        a.update(&alt);
        cnt -= 64;
    }
    a.update(&alt[..cnt]);
    let mut cnt = key.len();
    while cnt > 0 {
        if cnt & 1 != 0 {
            a.update(&alt);
        } else {
            a.update(key);
        }
        cnt >>= 1;
    }
    let mut result = a.finalize().to_vec();

    let mut dp = Sha512::new();
    for _ in 0..key.len() {
        dp.update(key);
    }
    let p_bytes = repeat(&dp.finalize(), key.len());
    let mut ds = Sha512::new();
    for _ in 0..16 + usize::from(result[0]) {
        ds.update(s);
    }
    let s_bytes = repeat(&ds.finalize(), s.len());

    for i in 0..5000 {
        let mut c = Sha512::new();
        if i & 1 != 0 {
            c.update(&p_bytes)
        } else {
            c.update(&result)
        }
        if i % 3 != 0 {
            c.update(&s_bytes);
        }
        if i % 7 != 0 {
            c.update(&p_bytes);
        }
        if i & 1 != 0 {
            c.update(&result)
        } else {
            c.update(&p_bytes)
        }
        result = c.finalize().to_vec();
    }

    let alphabet = CRYPT_ALPHABET.as_bytes();
    let mut out = format!("$6${salt}$");
    let mut encode = |b2: u8, b1: u8, b0: u8, n: usize| {
        let mut w = (u32::from(b2) << 16) | (u32::from(b1) << 8) | u32::from(b0);
        for _ in 0..n {
            out.push(alphabet[(w & 0x3f) as usize] as char);
            w >>= 6;
        }
    };
    const ORDER: [[usize; 3]; 21] = [
        [0, 21, 42],
        [22, 43, 1],
        [44, 2, 23],
        [3, 24, 45],
        [25, 46, 4],
        [47, 5, 26],
        [6, 27, 48],
        [28, 49, 7],
        [50, 8, 29],
        [9, 30, 51],
        [31, 52, 10],
        [53, 11, 32],
        [12, 33, 54],
        [34, 55, 13],
        [56, 14, 35],
        [15, 36, 57],
        [37, 58, 16],
        [59, 17, 38],
        [18, 39, 60],
        [40, 61, 19],
        [62, 20, 41],
    ];
    for o in ORDER {
        encode(result[o[0]], result[o[1]], result[o[2]], 4);
    }
    encode(0, 0, result[63], 2);
    out
}

/// `n` bytes from the kernel's random number generator.
pub fn random_bytes(n: usize) -> anyhow::Result<Vec<u8>> {
    let mut b = vec![0u8; n];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| anyhow!("read /dev/urandom: {e}"))?;
    Ok(b)
}

/// `n` characters from `alphabet`, uniformly (rejection sampling).
pub fn random_string(n: usize, alphabet: &str) -> anyhow::Result<String> {
    let chars: Vec<char> = alphabet.chars().collect();
    if chars.is_empty() || chars.len() > 256 {
        bail!("alphabet must have 1 to 256 characters");
    }
    let limit = 256 - 256 % chars.len();
    let mut out = String::with_capacity(n);
    while out.chars().count() < n {
        for b in random_bytes(n * 2)? {
            if usize::from(b) < limit && out.chars().count() < n {
                out.push(chars[usize::from(b) % chars.len()]);
            }
        }
    }
    Ok(out)
}

/// Shortest /admin and /backups password, in characters (NIST SP 800-63B's
/// minimum for a password that is the only factor).
pub const MIN_PASSWORD: usize = 15;
/// Longest password, in characters.
pub const MAX_PASSWORD: usize = 128;

/// The one rule for new /admin and /backups passwords: 15 to 128
/// characters on one line.
pub fn check_password(pw: &str) -> anyhow::Result<()> {
    let n = pw.chars().count();
    if !(MIN_PASSWORD..=MAX_PASSWORD).contains(&n) {
        bail!(
            "the password must have {MIN_PASSWORD} to {MAX_PASSWORD} characters (a passphrase of several words is easiest to remember)"
        );
    }
    if pw.contains(['\r', '\n', '\0']) {
        bail!("the password must be on one line");
    }
    Ok(())
}

/// "user:$6$...\n" for an nginx user file.
pub fn htpasswd_line(user: &str, password: &str) -> anyhow::Result<String> {
    if user.is_empty() || user.contains([':', '\n']) {
        bail!("user name must be non-empty and contain no ':'");
    }
    check_password(password)?;
    let salt = random_string(16, CRYPT_ALPHABET)?;
    Ok(format!("{user}:{}\n", sha512_crypt(password, &salt)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crypt_vectors_and_rules() {
        // Vectors produced by glibc crypt(3).
        assert_eq!(
            sha512_crypt("Hello world!", "saltstring"),
            "$6$saltstring$svn8UoSVapNtMuq1ukKS4tPQd8iKwSMHWjl/O817G3uBnIFNjnQJuesI68u4OTLiBFdcbYEdFCoEOfaS35inz1"
        );
        assert_eq!(
            sha512_crypt("correct horse battery", "abcdefghABCDEFGH"),
            "$6$abcdefghABCDEFGH$KJfzIMOrZL2sr.w0a7t/wBomefbZiM.Ck1iN2av/cyUWupVQPhKf3K7rkiyC./pHmNxey4KTuEN7K92FkINhn0"
        );
        let line = htpasswd_line("admin", "correct horse battery").unwrap();
        assert!(line.starts_with("admin:$6$") && line.ends_with('\n'));
        let long = "x".repeat(129);
        for (u, p) in [
            ("", "password1-long-enough"),
            ("a:b", "password1-long-enough"),
            ("admin", "short"),
            ("admin", "fourteen-chars"),
            ("admin", long.as_str()),
            ("admin", "two\nlines-long-enough"),
        ] {
            assert!(htpasswd_line(u, p).is_err(), "{u:?} {p:?} accepted");
        }
        assert!(check_password("ñandú-ñandú-ñan").is_ok());
        assert!(check_password("ñandú-ñandú-ña").is_err());
        let r = random_string(32, "ab").unwrap();
        assert_eq!(r.len(), 32);
        assert!(r.chars().all(|c| c == 'a' || c == 'b'));
    }
}
