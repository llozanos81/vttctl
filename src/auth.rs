//! Checks the /admin and /backups logins for nginx and limits failed
//! attempts per client address.
//!
//! nginx sends every request for a protected location here as an
//! auth_request subrequest. The verdict is 204 (allow), 401 (ask for a
//! login) or 403 with a Retry-After header while the client is locked out;
//! foundry.conf turns that 403 into a 429 page.
//!
//! The policy follows OWASP's authentication guidance and NIST SP 800-63B
//! §5.2.2: a few free attempts, then an exponentially growing lockout,
//! keyed by client address so an attacker cannot lock the owner out from
//! elsewhere. During a lockout every attempt is refused without checking
//! the password, so the lockout cannot be used to test guesses.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

use crate::backup::sha512_crypt;
use crate::encoding::base64_decode;
use crate::httpd::{self, Request, Response};
use crate::netip::{Prefix, parse_addr, unmap};

/// The failed-login policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// Consecutive failures that start the first lockout.
    pub free_attempts: u32,
    /// The first lockout; each further failure doubles it.
    pub base_delay: Duration,
    /// Caps the lockout.
    pub max_delay: Duration,
    /// Resets a client's failures after this long without one.
    pub forget: Duration,
    /// Bounds memory; the stalest entries are dropped first.
    pub max_clients: usize,
    /// How long a verified login is remembered, so downloads and /admin
    /// polling do not recompute the password hash on every request.
    pub cache_ttl: Duration,
}

impl Default for Policy {
    /// 1 minute after 5 consecutive failures, doubling up to 1 hour;
    /// forgotten after a success or 24 hours without failures.
    fn default() -> Self {
        Policy {
            free_attempts: 5,
            base_delay: Duration::from_secs(60),
            max_delay: Duration::from_secs(3600),
            forget: Duration::from_secs(24 * 3600),
            max_clients: 10_000,
            cache_ttl: Duration::from_secs(300),
        }
    }
}

impl Policy {
    /// The lockout after `failures` consecutive failures.
    pub fn delay(&self, failures: u32) -> Duration {
        let Some(n) = failures.checked_sub(self.free_attempts) else { return Duration::ZERO };
        let mut d = self.base_delay;
        for _ in 0..n {
            if d >= self.max_delay {
                break;
            }
            d *= 2;
        }
        d.min(self.max_delay)
    }
}

/// One protected area and its htpasswd file.
#[derive(Debug, Clone)]
pub struct Realm {
    /// Shown in the browser's login dialog.
    pub name: String,
    /// htpasswd path.
    pub file: PathBuf,
}

#[derive(Default)]
struct Client {
    failures: u32,
    last_failure: Option<SystemTime>,
    locked_until: Option<SystemTime>,
    seen: HashSet<[u8; 32]>,
    busy: Arc<Mutex<()>>,
}

struct UserFile {
    mod_time: SystemTime,
    size: u64,
    users: Arc<HashMap<String, String>>,
}

#[derive(Default)]
struct State {
    clients: HashMap<String, Client>,
    files: HashMap<PathBuf, UserFile>,
    ok: HashMap<[u8; 32], SystemTime>,
}

/// Resolves trusted proxy names.
pub type Lookup = Box<dyn Fn(&str) -> anyhow::Result<Vec<IpAddr>> + Send + Sync>;

/// Decides auth_request subrequests.
pub struct Server {
    /// The realm in the request path (/auth/<realm>) to its login.
    pub realms: HashMap<String, Realm>,
    /// Failed-login policy.
    pub policy: Policy,
    /// Reverse proxies whose X-Forwarded-For is believed.
    pub trusted_proxies: Vec<Prefix>,
    /// DNS names of trusted proxies (the managed Traefik), resolved again
    /// every [`HOST_REFRESH`].
    pub trusted_hosts: Vec<String>,
    /// Resolves `trusted_hosts`; `None` uses the system resolver.
    pub lookup_host: Option<Lookup>,
    /// The clock.
    pub now: Box<dyn Fn() -> SystemTime + Send + Sync>,
    /// Log lines (never passwords).
    pub logf: Box<dyn Fn(&str) + Send + Sync>,
    key: [u8; 32],
    state: Mutex<State>,
    hosts: Mutex<(Vec<IpAddr>, Option<SystemTime>)>,
}

/// How long resolved trusted host addresses are reused.
pub const HOST_REFRESH: Duration = Duration::from_secs(30);

fn hmac_sha256(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let mut k = [0u8; 64];
    k[..32].copy_from_slice(key);
    let (mut ipad, mut opad) = ([0x36u8; 64], [0x5cu8; 64]);
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new().chain_update(ipad);
    for p in parts {
        inner.update(p);
    }
    Sha256::new().chain_update(opad).chain_update(inner.finalize()).finalize().into()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Checked for unknown users so they take as long as known ones.
static DUMMY_HASH: LazyLock<String> = LazyLock::new(|| sha512_crypt("vttctl-no-such-user", "vttctlvttctlvttc"));

/// The unit failures are counted for: one IPv4 address, or the /64 of an
/// IPv6 address (every IPv6 client controls at least a /64).
pub fn client_key(addr: &str) -> String {
    match parse_addr(addr) {
        Some(a @ IpAddr::V6(_)) => Prefix::new(a, 64).map_or_else(|| addr.to_string(), |p| p.masked().to_string()),
        _ => addr.to_string(),
    }
}

fn clip(s: &str) -> String {
    match s.char_indices().nth(64) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// Verifies a Basic Authorization header; returns the user and whether the
/// password matched.
fn verify(users: &HashMap<String, String>, header: &str) -> (String, bool) {
    let Some((scheme, enc)) = header.split_once(' ') else { return (String::new(), false) };
    if !scheme.eq_ignore_ascii_case("Basic") {
        return (String::new(), false);
    }
    let Some(raw) = base64_decode(enc.trim()) else { return (String::new(), false) };
    let raw = String::from_utf8_lossy(&raw).into_owned();
    let Some((user, pw)) = raw.split_once(':') else { return (raw, false) };
    let (hash, known) = match users.get(user) {
        Some(h) => (h.as_str(), true),
        None => (DUMMY_HASH.as_str(), false),
    };
    let salt = hash.trim_start_matches("$6$").split('$').next().unwrap_or("");
    let got = sha512_crypt(pw, salt);
    let ok = constant_time_eq(got.as_bytes(), hash.as_bytes());
    (user.to_string(), known && ok)
}

fn challenge(realm: &Realm) -> Response {
    Response::status(401).header("WWW-Authenticate", format!("Basic realm=\"{}\", charset=\"UTF-8\"", realm.name))
}

fn locked(wait: Duration) -> Response {
    let secs = wait.as_nanos().div_ceil(1_000_000_000);
    Response::status(403).header("Retry-After", secs.to_string())
}

fn since(now: SystemTime, t: SystemTime) -> Duration {
    now.duration_since(t).unwrap_or(Duration::ZERO)
}

fn until(t: Option<SystemTime>, now: SystemTime) -> Duration {
    t.and_then(|t| t.duration_since(now).ok()).unwrap_or(Duration::ZERO)
}

impl Server {
    /// A server for `realms` with the default policy and clock.
    pub fn new(realms: HashMap<String, Realm>) -> Self {
        let mut key = [0u8; 32];
        if let Ok(b) = crate::backup::htpasswd::random_bytes(32) {
            key.copy_from_slice(&b);
        }
        Server {
            realms,
            policy: Policy::default(),
            trusted_proxies: Vec::new(),
            trusted_hosts: Vec::new(),
            lookup_host: None,
            now: Box::new(SystemTime::now),
            logf: Box::new(|_| {}),
            key,
            state: Mutex::new(State::default()),
            hosts: Mutex::new((Vec::new(), None)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The address a request is attributed to: X-Real-IP (set by nginx to
    /// the peer), or, when that peer is a trusted proxy, the right-most
    /// untrusted address in X-Forwarded-For.
    pub fn client_addr(&self, real_ip: &str, xff: &str) -> String {
        let Some(mut peer) = parse_addr(real_ip.trim()).map(unmap) else { return "unknown".into() };
        if !self.trusted(peer) {
            return peer.to_string();
        }
        for hop in xff.split(',').rev() {
            let Some(a) = parse_addr(hop.trim()).map(unmap) else { break };
            if !self.trusted(a) {
                return a.to_string();
            }
            peer = a;
        }
        peer.to_string()
    }

    fn trusted(&self, a: IpAddr) -> bool {
        self.trusted_proxies.iter().any(|p| p.contains(a)) || self.trusted_host_addrs().contains(&a)
    }

    fn trusted_host_addrs(&self) -> Vec<IpAddr> {
        if self.trusted_hosts.is_empty() {
            return Vec::new();
        }
        let mut h = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let now = (self.now)();
        if let Some(at) = h.1
            && since(now, at) < HOST_REFRESH
        {
            return h.0.clone();
        }
        let mut addrs = Vec::new();
        for host in &self.trusted_hosts {
            let found = match &self.lookup_host {
                Some(l) => l(host),
                None => (host.as_str(), 0)
                    .to_socket_addrs()
                    .map(|it| it.map(|s| s.ip()).collect())
                    .map_err(|e| anyhow::anyhow!("{e}")),
            };
            match found {
                Ok(f) => addrs.extend(f.into_iter().map(unmap)),
                Err(e) => {
                    (self.logf)(&format!("resolve trusted proxy {host}: {e:#}"));
                    return h.0.clone();
                }
            }
        }
        *h = (addrs.clone(), Some(now));
        addrs
    }

    fn fingerprint(&self, realm: &str, header: &str) -> [u8; 32] {
        hmac_sha256(&self.key, &[realm.as_bytes(), &[0], header.as_bytes()])
    }

    /// Forgets old failures and returns whether `addr` has state.
    fn forget_stale(&self, st: &mut State, addr: &str, now: SystemTime) {
        if let Some(c) = st.clients.get(addr)
            && let Some(last) = c.last_failure
            && since(now, last) > self.policy.forget
            && until(c.locked_until, now).is_zero()
        {
            st.clients.remove(addr);
        }
    }

    fn evict(st: &mut State) {
        let victim = st
            .clients
            .iter()
            .min_by_key(|(_, c)| c.locked_until.max(c.last_failure).unwrap_or(SystemTime::UNIX_EPOCH))
            .map(|(a, _)| a.clone());
        if let Some(v) = victim {
            st.clients.remove(&v);
        }
    }

    /// The logins in an htpasswd file, re-read when it changes (a password
    /// change applies at once and drops the cached logins).
    fn users(&self, st: &mut State, path: &PathBuf) -> anyhow::Result<Arc<HashMap<String, String>>> {
        let base = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let info = std::fs::metadata(path).map_err(|e| anyhow::anyhow!("read {base}: {e}"))?;
        let mod_time = info.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if let Some(f) = st.files.get(path)
            && f.mod_time == mod_time
            && f.size == info.len()
        {
            return Ok(f.users.clone());
        }
        let data = std::fs::read_to_string(path).map_err(|e| anyhow::anyhow!("read {base}: {e}"))?;
        let mut users = HashMap::new();
        for line in data.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((u, h)) = line.split_once(':') else { continue };
            if !h.starts_with("$6$") || h.starts_with("$6$rounds=") {
                (self.logf)(&format!(
                    "auth: {base}: user {u:?} has an unsupported password hash; set it again with vttctl"
                ));
                continue;
            }
            users.insert(u.to_string(), h.to_string());
        }
        if st.files.contains_key(path) {
            st.ok.clear();
        }
        let users = Arc::new(users);
        st.files.insert(path.clone(), UserFile { mod_time, size: info.len(), users: users.clone() });
        Ok(users)
    }

    /// Decides one request: `GET /healthz`, or `/auth/<realm>` with any
    /// method (nginx must never get a 405 for an upload or a HEAD).
    pub fn handle(&self, path: &str, method: &str, header: &dyn Fn(&str) -> String) -> Response {
        if path == "/healthz" {
            return if method == "GET" || method == "HEAD" {
                Response::status(204)
            } else {
                httpd::error(405, "Method Not Allowed")
            };
        }
        let Some(name) = path.strip_prefix("/auth/").filter(|n| !n.is_empty() && !n.contains('/')) else {
            return httpd::error(404, "404 page not found");
        };
        let resp = self.check(name, header);
        resp.header("Cache-Control", "no-store")
    }

    fn check(&self, name: &str, header: &dyn Fn(&str) -> String) -> Response {
        let Some(realm) = self.realms.get(name) else { return httpd::error(404, "404 page not found") };
        let addr = client_key(&self.client_addr(&header("X-Real-IP"), &header("X-Forwarded-For")));
        let mut now = (self.now)();

        let mut st = self.lock();
        self.forget_stale(&mut st, &addr, now);
        if let Some(c) = st.clients.get(&addr) {
            let wait = until(c.locked_until, now);
            if !wait.is_zero() {
                return locked(wait);
            }
        }
        let authz = header("Authorization");
        if authz.is_empty() {
            return challenge(realm);
        }
        let users = match self.users(&mut st, &realm.file) {
            Ok(u) => u,
            Err(e) => {
                drop(st);
                (self.logf)(&format!("auth: {e:#}"));
                return httpd::error(500, "login file unavailable");
            }
        };
        let fp = self.fingerprint(name, &authz);
        if st.ok.get(&fp).is_some_and(|exp| now < *exp) {
            st.clients.remove(&addr);
            return Response::status(204);
        }
        if !st.clients.contains_key(&addr) && st.clients.len() >= self.policy.max_clients {
            Self::evict(&mut st);
        }
        let busy = st.clients.entry(addr.clone()).or_default().busy.clone();
        drop(st);

        // One password check per client at a time: parallel guesses cannot
        // race past the counter.
        let _turn = busy.lock().unwrap_or_else(|e| e.into_inner());
        {
            let st = self.lock();
            now = (self.now)();
            if let Some(c) = st.clients.get(&addr) {
                let wait = until(c.locked_until, now);
                if !wait.is_zero() {
                    return locked(wait);
                }
            }
        }
        let (user, good) = verify(&users, &authz);

        let mut st = self.lock();
        now = (self.now)();
        if good {
            if let Some(c) = st.clients.get(&addr)
                && c.failures > 0
            {
                (self.logf)(&format!(
                    "auth: {name} login for {user:?} from {addr} after {} failed attempts",
                    c.failures
                ));
            }
            st.clients.remove(&addr);
            st.ok.insert(fp, now + self.policy.cache_ttl);
            if st.ok.len() >= 1024 {
                st.ok.retain(|_, exp| now < *exp);
            }
            return Response::status(204);
        }
        let free = self.policy.free_attempts;
        let delay = |f| self.policy.delay(f);
        let c = st.clients.entry(addr.clone()).or_insert_with(|| Client { busy: busy.clone(), ..Default::default() });
        if c.seen.contains(&fp) {
            // The browser resent a login that already failed: count it once.
            return challenge(realm);
        }
        if c.seen.len() < 64 {
            c.seen.insert(fp);
        }
        c.failures += 1;
        c.last_failure = Some(now);
        let d = delay(c.failures);
        let failures = c.failures;
        if !d.is_zero() {
            c.locked_until = Some(now + d);
            drop(st);
            (self.logf)(&format!(
                "auth: {name} login failed for {:?} from {addr} ({failures} failures): locked out for {}",
                clip(&user),
                go_duration(d)
            ));
            return locked(d);
        }
        drop(st);
        (self.logf)(&format!(
            "auth: {name} login failed for {:?} from {addr} ({failures} of {free} free attempts)",
            clip(&user)
        ));
        challenge(realm)
    }

    /// The handler for [`httpd::serve`].
    pub fn handler(self: &Arc<Self>) -> httpd::Handler {
        let s = self.clone();
        Arc::new(move |r: &mut Request<'_>| {
            let hdr = |n: &str| r.header_or_empty(n).to_string();
            s.handle(&r.path, &r.method, &hdr)
        })
    }
}

/// A duration like Go's `time.Duration.String` for whole seconds: "1m0s",
/// "1h0m0s".
pub fn go_duration(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, sec) = (s / 3600, s % 3600 / 60, s % 60);
    if h > 0 {
        format!("{h}h{m}m{sec}s")
    } else if m > 0 {
        format!("{m}m{sec}s")
    } else {
        format!("{sec}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::base64_encode;

    struct Clock(Arc<Mutex<SystemTime>>);

    impl Clock {
        fn add(&self, d: Duration) {
            *self.0.lock().unwrap() += d;
        }
    }

    fn new_server(name: &str) -> (Arc<Server>, Clock, PathBuf) {
        let dir = crate::testutil::tempdir(name);
        let file = dir.join("admin.htpasswd");
        std::fs::write(&file, crate::backup::htpasswd_line("admin", "correct-horse-battery").unwrap()).unwrap();
        let t = Arc::new(Mutex::new(SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_000_000)));
        let tc = t.clone();
        let mut s =
            Server::new(HashMap::from([("admin".into(), Realm { name: "VTTctl admin".into(), file: file.clone() })]));
        s.now = Box::new(move || *tc.lock().unwrap());
        (Arc::new(s), Clock(t), file)
    }

    fn basic(user: &str, pw: &str) -> String {
        format!("Basic {}", base64_encode(format!("{user}:{pw}").as_bytes()))
    }

    fn req(s: &Server, method: &str, path: &str, ip: &str, authz: &str) -> Response {
        let hdr = |n: &str| match n {
            "X-Real-IP" => ip.to_string(),
            "Authorization" => authz.to_string(),
            _ => String::new(),
        };
        s.handle(path, method, &hdr)
    }

    fn get(s: &Server, ip: &str, authz: &str) -> Response {
        req(s, "GET", "/auth/admin", ip, authz)
    }

    #[test]
    fn login_and_challenge() {
        let (s, _, _) = new_server("auth-login");
        let w = get(&s, "203.0.113.1", "");
        assert_eq!(w.status, 401);
        assert!(w.get_header("WWW-Authenticate").unwrap().contains("realm=\"VTTctl admin\""));
        assert_eq!(get(&s, "203.0.113.1", &basic("admin", "correct-horse-battery")).status, 204);
        assert_eq!(get(&s, "203.0.113.1", &basic("nobody", "correct-horse-battery")).status, 401);
        assert_eq!(req(&s, "GET", "/auth/other", "203.0.113.1", "").status, 404);
        assert_eq!(req(&s, "GET", "/healthz", "", "").status, 204);
    }

    #[test]
    fn lockout_grows_and_blocks_correct_password() {
        let (s, clk, _) = new_server("auth-lockout");
        let ip = "203.0.113.7";
        for i in 1..=4 {
            assert_eq!(get(&s, ip, &basic("admin", &format!("guess{i}"))).status, 401, "attempt {i}");
        }
        let w = get(&s, ip, &basic("admin", "guess5"));
        assert_eq!((w.status, w.get_header("Retry-After")), (403, Some("60")));
        assert_eq!(get(&s, ip, &basic("admin", "correct-horse-battery")).status, 403);
        assert_eq!(get(&s, "198.51.100.2", &basic("admin", "correct-horse-battery")).status, 204);
        clk.add(Duration::from_secs(61));
        let w = get(&s, ip, &basic("admin", "guess6"));
        assert_eq!((w.status, w.get_header("Retry-After")), (403, Some("120")));
        clk.add(Duration::from_secs(121));
        assert_eq!(get(&s, ip, &basic("admin", "correct-horse-battery")).status, 204);
        assert_eq!(get(&s, ip, &basic("admin", "again")).status, 401);
    }

    #[test]
    fn repeated_failed_login_counts_once_and_failures_are_forgotten() {
        let (s, clk, _) = new_server("auth-repeat");
        for _ in 0..20 {
            assert_eq!(get(&s, "203.0.113.9", &basic("admin", "stale-password")).status, 401);
        }
        for i in 0..4 {
            get(&s, "203.0.113.4", &basic("admin", &format!("x{i}")));
        }
        clk.add(Duration::from_secs(25 * 3600));
        assert_eq!(get(&s, "203.0.113.4", &basic("admin", "later")).status, 401);
    }

    #[test]
    fn parallel_guesses_cannot_race_past_the_limit() {
        let (s, _, _) = new_server("auth-parallel");
        let codes: Vec<u16> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..40)
                .map(|i| {
                    let s = &s;
                    sc.spawn(move || get(s, "203.0.113.5", &basic("admin", &format!("p{}", "x".repeat(i)))).status)
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(codes.iter().filter(|c| **c == 401).count(), 4, "{codes:?}");
    }

    #[test]
    fn password_change_applies_at_once() {
        let (s, _, file) = new_server("auth-change");
        assert_eq!(get(&s, "203.0.113.3", &basic("admin", "correct-horse-battery")).status, 204);
        std::fs::write(&file, crate::backup::htpasswd_line("admin", "new-password-12345").unwrap()).unwrap();
        let f = std::fs::File::options().write(true).open(&file).unwrap();
        f.set_modified(SystemTime::now() + Duration::from_secs(60)).unwrap();
        assert_eq!(get(&s, "203.0.113.3", &basic("admin", "correct-horse-battery")).status, 401);
        assert_eq!(get(&s, "203.0.113.3", &basic("admin", "new-password-12345")).status, 204);
    }

    #[test]
    fn policy_delay() {
        let p = Policy::default();
        let m = |n: u64| Duration::from_secs(60 * n);
        for (f, d) in [(0, m(0)), (4, m(0)), (5, m(1)), (6, m(2)), (10, m(32)), (11, m(60)), (50, m(60))] {
            assert_eq!(p.delay(f), d, "delay({f})");
        }
        assert_eq!(go_duration(m(1)), "1m0s");
        assert_eq!(go_duration(m(60)), "1h0m0s");
    }

    #[test]
    fn client_addr() {
        let mut s = Server::new(HashMap::new());
        s.trusted_proxies = vec![Prefix::parse("172.16.0.0/12").unwrap()];
        for (real, xff, want) in [
            ("203.0.113.1", "1.2.3.4", "203.0.113.1"),
            ("172.18.0.5", "198.51.100.7", "198.51.100.7"),
            ("172.18.0.5", "6.6.6.6, 198.51.100.7", "198.51.100.7"),
            ("172.18.0.5", "198.51.100.7, 172.18.0.9", "198.51.100.7"),
            ("172.18.0.5", "", "172.18.0.5"),
            ("", "", "unknown"),
        ] {
            assert_eq!(s.client_addr(real, xff), want, "{real:?} {xff:?}");
        }
    }

    #[test]
    fn trusted_hosts_follow_the_container() {
        let now = Arc::new(Mutex::new(SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_225_600)));
        let addr = Arc::new(Mutex::new("172.20.0.2".to_string()));
        let lookups = Arc::new(Mutex::new(0));
        let mut s = Server::new(HashMap::new());
        s.trusted_hosts = vec!["traefik".into()];
        let n = now.clone();
        s.now = Box::new(move || *n.lock().unwrap());
        let (a, l) = (addr.clone(), lookups.clone());
        s.lookup_host = Some(Box::new(move |host| {
            *l.lock().unwrap() += 1;
            assert_eq!(host, "traefik");
            let a = a.lock().unwrap().clone();
            if a.is_empty() {
                anyhow::bail!("no such host");
            }
            Ok(vec![a.parse().unwrap()])
        }));
        let client = |real: &str| s.client_addr(real, "198.51.100.7");
        assert_eq!(client("172.20.0.2"), "198.51.100.7");
        assert_eq!(client("172.20.0.3"), "172.20.0.3");
        assert_eq!(*lookups.lock().unwrap(), 1);
        *addr.lock().unwrap() = "172.20.0.9".into();
        *now.lock().unwrap() += HOST_REFRESH + Duration::from_secs(1);
        assert_eq!(client("172.20.0.9"), "198.51.100.7");
        assert_eq!(client("172.20.0.2"), "172.20.0.2");
        addr.lock().unwrap().clear();
        *now.lock().unwrap() += HOST_REFRESH + Duration::from_secs(1);
        assert_eq!(client("172.20.0.9"), "198.51.100.7");
    }

    #[test]
    fn any_method() {
        let (s, _, _) = new_server("auth-methods");
        for m in ["PUT", "HEAD", "POST"] {
            assert_eq!(
                req(&s, m, "/auth/admin", "203.0.113.20", &basic("admin", "correct-horse-battery")).status,
                204,
                "{m}"
            );
        }
    }

    #[test]
    fn ipv6_lockout_covers_the_slash64() {
        let (s, _, _) = new_server("auth-ipv6");
        for i in 1..=5 {
            get(&s, &format!("2001:db8:1:2::{i:x}"), &basic("admin", &format!("guess{i}")));
        }
        assert_eq!(get(&s, "2001:db8:1:2:ffff::1", &basic("admin", "correct-horse-battery")).status, 403);
        assert_eq!(get(&s, "2001:db8:1:3::1", &basic("admin", "correct-horse-battery")).status, 204);
        for i in 1..=5 {
            get(&s, "::ffff:198.51.100.7", &basic("admin", &format!("guess{i}")));
        }
        assert_eq!(get(&s, "198.51.100.7", &basic("admin", "correct-horse-battery")).status, 403);
        assert_eq!(get(&s, "198.51.100.8", &basic("admin", "correct-horse-battery")).status, 204);
    }

    #[test]
    fn served_over_http() {
        let (s, _, _) = new_server("auth-http");
        let srv = crate::httpd::testing::start(s.handler());
        let ctx = crate::ctx::Ctx::background();
        let r =
            crate::http::get_with(&ctx, &format!("{}/auth/admin", srv.url), &[("X-Real-IP", "203.0.113.30")]).unwrap();
        assert_eq!(r.status(), 401);
        assert_eq!(r.headers().get("cache-control").unwrap(), "no-store");
        let ok = basic("admin", "correct-horse-battery");
        let r = crate::http::get_with(
            &ctx,
            &format!("{}/auth/admin", srv.url),
            &[("X-Real-IP", "203.0.113.30"), ("Authorization", &ok)],
        )
        .unwrap();
        assert_eq!(r.status(), 204);
    }
}
