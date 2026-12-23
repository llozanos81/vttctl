//! Traefik: a Traefik vttctl did not start (external) and the managed one.

use std::time::{Duration, Instant};

use crate::harness::{Env, rand_hex};
use crate::http::{self, Resp};
use crate::t;

const FQDN: &str = "vtt.e2e-vttctl.dev";

/// Removes the external Traefik and its network when dropped.
struct ExternalTraefik<'a>(&'a Env);

impl Drop for ExternalTraefik<'_> {
    fn drop(&mut self) {
        let _ = self.0.docker(&["rm", "-f", "e2e-traefik"]);
        let _ = self.0.docker(&["network", "rm", "e2e_proxy"]);
    }
}

impl Env {
    /// The traefik group: external, then managed, then back to plain nginx.
    pub fn traefik_group(&self, version: &str) {
        let _cleanup = ExternalTraefik(self);
        self.traefik_external(version);
        self.traefik_managed();
        // Back to plain nginx for the teardown.
        self.ok(&["--yes", "traefik", "setup", "--mode", "off"]);
        self.wait_running(version);
    }

    /// A request to ports 80 or 443 of the test daemon with the public host
    /// name, accepting Traefik's self-signed certificate (the tests never
    /// contact Let's Encrypt).
    fn via_traefik(&self, scheme: &str, path: &str, auth: Option<(&str, &str)>) -> Resp {
        let port = if scheme == "https" { self.https_port } else { self.http_port };
        let mut req = http::Request::new("GET", scheme, format!("127.0.0.1:{port}"), path);
        req.host = Some(FQDN);
        req.auth = auth;
        req.timeout = Duration::from_secs(30);
        http::send(&req)
    }

    /// Waits until Traefik routes `path` to FoundryVTT.
    fn wait_traefik(&self, scheme: &str, path: &str) -> Resp {
        let deadline = Instant::now() + Duration::from_secs(3 * 60);
        loop {
            let r = self.via_traefik(scheme, path, None);
            if r.code == 200 {
                return r;
            }
            if Instant::now() > deadline {
                t::fatal(format!("{scheme}://{FQDN}{path} through Traefik: {} {}", r.code, r.text()));
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    /// Fails 5 /backups logins through Traefik and checks the lockout hit
    /// the client's address, not Traefik's.
    fn lockout_comes_from_client(&self, scheme: &str, traefik_ip: &str) {
        for i in 1..=5 {
            let pw = format!("wrong-{}", rand_hex(4));
            let r = self.via_traefik(scheme, "/backups/", Some(("admin", &pw)));
            let want = if i == 5 { 429 } else { 401 };
            if r.code != want {
                t::fatal(format!("bad login {i} through Traefik: {}, want {want}", r.code));
            }
        }
        let logs = self.must_docker(&["logs", &self.container("auth")]);
        let re =
            regex::Regex::new(r"from (\S+) \(5 failures\): locked out").unwrap_or_else(|e| t::fatal(e.to_string()));
        let Some(m) = re.captures_iter(&logs).last() else { t::fatal(format!("no lockout logged:\n{logs}")) };
        let addr = &m[1];
        if addr == traefik_ip || addr == "unknown" {
            t::error(format!("the lockout hit Traefik ({addr}), so one attacker would lock everyone out"));
        }
    }

    /// Publishes vttctl through a Traefik that vttctl did not start, as on a
    /// server that already runs one.
    fn traefik_external(&self, version: &str) {
        self.must_docker(&["network", "create", "e2e_proxy"]);
        self.must_docker(&[
            "run",
            "-d",
            "--name",
            "e2e-traefik",
            "--network",
            "e2e_proxy",
            "-p",
            "80:80",
            "-v",
            "/var/run/docker.sock:/var/run/docker.sock:ro",
            vttctl::traefik::IMAGE,
            "--providers.docker=true",
            "--providers.docker.exposedbydefault=false",
            "--entrypoints.web.address=:80",
        ]);
        let out = self.ok(&[
            "--yes",
            "traefik",
            "setup",
            "--mode",
            "external",
            "--hostname",
            "vtt",
            "--domain",
            "e2e-vttctl.dev",
        ]);
        for want in ["TRAEFIK_NETWORK=e2e_proxy", "TRUSTED_PROXIES="] {
            if !out.contains(want) {
                t::error(format!("setup output misses {want:?}:\n{out}"));
            }
        }
        self.wait_running(version);
        let r = self.wait_traefik("http", "/api/status");
        if r.json["version"] != version {
            t::error(format!("status through Traefik: {}", r.text()));
        }
        let st = self.ok(&["traefik"]);
        if !st.contains("external") || !st.contains("e2e-traefik") {
            t::error(format!("traefik status:\n{st}"));
        }
        let ip = self
            .must_docker(&[
                "inspect",
                "--format",
                r#"{{(index .NetworkSettings.Networks "e2e_proxy").IPAddress}}"#,
                "e2e-traefik",
            ])
            .trim()
            .to_string();
        self.lockout_comes_from_client("http", &ip);
    }

    /// Lets vttctl run Traefik on ports 80 and 443.
    fn traefik_managed(&self) {
        // The other Traefik holds port 80: setup must refuse.
        let r = self.vttctl(
            "",
            &["--yes", "traefik", "setup", "--mode", "managed", "--hostname", "vtt", "--domain", "e2e-vttctl.dev"],
        );
        if r.ok() || !r.out.contains("port 80 is used by the container e2e-traefik") {
            t::fatal(format!("setup ignored the busy port: {:?}\n{}", r.err, r.out));
        }
        self.must_docker(&["rm", "-f", "e2e-traefik"]);
        // Never contact Let's Encrypt from tests: Traefik then serves its
        // default certificate.
        self.ok(&["config", "set", "ACME_CA_SERVER=https://127.0.0.1:1/directory"]);
        // Real FoundryVTT writes options.json on its first start; the fake
        // releases do not. The entrypoint updates it on the next start.
        self.app_exec(
            r#"mkdir -p /home/foundry/userdata/Config && printf '{"language":"en.core","proxySSL":false}' > /home/foundry/userdata/Config/options.json"#,
            &[],
        );
        self.ok(&[
            "--yes",
            "traefik",
            "setup",
            "--mode",
            "managed",
            "--hostname",
            "vtt",
            "--domain",
            "e2e-vttctl.dev",
            "--email",
            "gm@e2e-vttctl.dev",
        ]);
        let _ = self.docker(&["network", "rm", "e2e_proxy"]); // nginx left it

        let r = self.wait_traefik("https", "/api/status");
        if r.header("Strict-Transport-Security").is_empty() {
            t::error("no HSTS header over HTTPS");
        }
        let redirect = self.via_traefik("http", "/join?x=1", None);
        if redirect.code != 308 && redirect.code != 301 {
            t::error(format!("HTTP: {}, want a permanent redirect", redirect.code));
        }
        let loc = redirect.header("Location");
        if loc != format!("https://{FQDN}/join?x=1") {
            t::error(format!("redirect to {loc:?}"));
        }
        let r = self.via_traefik("https", "/backups/", Some(("admin", &self.backups_pw)));
        if r.code != 200 {
            t::error(format!("/backups over HTTPS: {}", r.code));
        }

        // nginx no longer serves plain HTTP to the network.
        let out = self.must_docker(&[
            "inspect",
            "--format",
            "{{range $p, $b := .HostConfig.PortBindings}}{{range $b}}{{.HostIp}} {{end}}{{end}}",
            &self.container("web"),
        ]);
        if out.trim() != "127.0.0.1" {
            t::error(format!("nginx published on {out:?}"));
        }
        // Traefik: read-only, no capabilities, no Docker socket.
        let tr = self.container(vttctl::traefik::SERVICE);
        let out = self.must_docker(&[
            "inspect",
            "--format",
            "{{.HostConfig.ReadonlyRootfs}} {{len .HostConfig.CapDrop}} {{range .Mounts}}{{.Destination}} {{end}}",
            &tr,
        ]);
        if !out.starts_with("true 1") || out.contains("docker.sock") {
            t::error(format!("traefik container: {out}"));
        }
        // FoundryVTT builds https:// invitation links.
        let opts = self.app_exec("cat /home/foundry/userdata/Config/options.json", &[]);
        let o: serde_json::Value = serde_json::from_str(&opts).unwrap_or_default();
        if o["proxySSL"] != true || o["proxyPort"] != 443 || o["hostname"] != FQDN {
            t::error(format!("options.json: {opts}"));
        }
        let st = self.ok(&["traefik"]);
        if !st.contains("managed") || !st.contains("Traefik:     running") || !st.contains("Certificate:") {
            t::error(format!("traefik status:\n{st}"));
        }
        let ip = self
            .must_docker(&[
                "inspect",
                "--format",
                r#"{{(index .NetworkSettings.Networks "foundryvtt_prod_backend").IPAddress}}"#,
                &tr,
            ])
            .trim()
            .to_string();
        self.lockout_comes_from_client("https", &ip);
    }
}
