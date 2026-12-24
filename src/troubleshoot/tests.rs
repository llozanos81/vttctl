use std::sync::{Arc, Mutex};

use super::*;
use crate::execx::{Fake, Response as FakeResponse};
use crate::httpd::{self, Response, testing::TestServer};

const OK_STATUS: &str = r#"{"active":true,"version":"13.351","world":"w1"}"#;

fn status_server() -> TestServer {
    httpd::testing::start(Arc::new(|_req| Response::json(200, OK_STATUS)))
}

/// Probes for a server that works; tests break one layer. Every dial and
/// HTTP request goes to `port` on 127.0.0.1, whatever the host.
fn env(port: u16) -> Env<'static> {
    let mut c = Config::defaults();
    c.hostname = "vtt".into();
    c.domain = "example.com".into();
    c.traefik = config::TRAEFIK_OFF.into();
    let up = |svc: &str| Container {
        service: svc.into(),
        state: "running".into(),
        status: "Up".into(),
        ..Default::default()
    };
    let list = vec![up("app"), up("web"), up("auth")];
    Env {
        cfg: c,
        cloudflare: Vec::new(),
        containers: Box::new(move |_| Ok(list.clone())),
        logs: Box::new(|_, _| "boom".into()),
        app_status: Box::new(|_| Ok(OK_STATUS.into())),
        traefik: None,
        lookup_host: Box::new(|_, _| Ok(vec!["203.0.113.7".into()])),
        public_lookup: Some(Box::new(|_, _| Ok(vec!["203.0.113.7".into()]))),
        public_ip: Some(Box::new(|_| "203.0.113.7".into())),
        dial: Box::new(move |ctx, _| dial(ctx, &format!("127.0.0.1:{port}"))),
        local_url: format!("http://127.0.0.1:{port}"),
        http: Box::new(move |ctx, url| {
            let rest = url.split_once("://").map_or(url, |(_, r)| r);
            let path = rest.find('/').map_or("/", |i| &rest[i..]);
            http_get(ctx, &format!("http://127.0.0.1:{port}{path}"))
        }),
        root_certs: None,
        screenshot: None,
        screenshot_name: String::new(),
        now: Box::new(jiff::Timestamp::now),
    }
}

fn port_of(url: &str) -> u16 {
    url.rsplit_once(':').unwrap().1.trim_end_matches('/').parse().unwrap()
}

fn step<'r>(r: &'r Report, id: &str) -> &'r Step {
    r.steps.iter().find(|s| s.id == id).unwrap_or_else(|| panic!("no step {id} in {:?}", r.steps))
}

#[test]
fn all_good() {
    let srv = status_server();
    let mut e = env(port_of(&srv.url));
    let shot = Arc::new(Mutex::new(String::new()));
    let s2 = Arc::clone(&shot);
    e.screenshot = Some(Box::new(move |_, url, _| {
        *s2.lock().unwrap() = url.to_string();
        Ok(())
    }));
    e.screenshot_name = "s.png".into();
    let r = run(&Ctx::background(), &e);
    assert!(r.ok, "{r:?}");
    assert_eq!(r.screenshot, "s.png");
    assert_eq!(*shot.lock().unwrap(), "http://vtt.example.com:30000");
    for s in &r.steps {
        assert_eq!(s.status, OK, "{}: {}", s.id, s.detail);
    }
    let json = serde_json::to_string(&r).unwrap();
    assert!(json.contains(r#""durationMs":"#) && !json.contains(r#""hint""#), "{json}");
}

#[test]
fn finds_the_broken_layer() {
    let srv = status_server();
    let port = port_of(&srv.url);
    let ctx = Ctx::background();

    let mut e = env(port);
    e.containers = Box::new(|_| {
        Ok(vec![
            Container {
                service: "app".into(),
                id: "a1".into(),
                state: "exited".into(),
                status: "Exited (1)".into(),
                restarts: 0,
            },
            Container { service: "web".into(), state: "running".into(), ..Default::default() },
            Container { service: "auth".into(), state: "running".into(), ..Default::default() },
        ])
    });
    e.app_status = Box::new(|_| Err(anyhow!("connection refused")));
    let r = run(&ctx, &e);
    let s = step(&r, "containers");
    assert!(s.status == FAIL && s.log.contains("boom") && s.detail.contains("app: exited"), "{s:?}");
    assert_eq!(step(&r, "foundry").status, FAIL);

    let mut e = env(port);
    e.lookup_host = Box::new(|_, _| Err(anyhow!("no such host")));
    e.public_lookup = Some(Box::new(|_, _| Err(anyhow!("no such host"))));
    let r = run(&ctx, &e);
    let s = step(&r, "dns");
    assert!(s.status == FAIL && s.hint.contains("203.0.113.7"), "{s:?}");
    assert!(!r.ok && r.summary.starts_with("DNS for vtt.example.com"), "{}", r.summary);

    let mut e = env(port);
    e.dial = Box::new(|_, _| Err(io::ErrorKind::ConnectionRefused.into()));
    let r = run(&ctx, &e);
    let s = step(&r, "tcp");
    assert!(s.status == FAIL && s.hint.contains("refused"), "{s:?}");
    assert_eq!(step(&r, "http").status, SKIP);

    let mut e = env(port);
    e.public_lookup = Some(Box::new(|_, _| Ok(vec!["198.51.100.1".into()])));
    let r = run(&ctx, &e);
    let s = step(&r, "dns");
    assert!(s.status == WARN && s.hint.contains("does not point to this server"), "{s:?}");
}

#[test]
fn cloudflare() {
    let bad = httpd::testing::start(Arc::new(|_req| Response::status(522).header("Cf-Ray", "abc-MAD")));
    let mut e = env(port_of(&bad.url));
    e.cfg.cloudflare_only = true;
    e.cloudflare = vec![Prefix::parse("104.16.0.0/13").unwrap()];
    let r = run(&Ctx::background(), &e);
    let s = step(&r, "dns");
    assert!(s.status == FAIL && s.hint.contains("orange cloud"), "{s:?}");

    e.lookup_host = Box::new(|_, _| Ok(vec!["104.16.1.1".into()]));
    e.public_lookup = Some(Box::new(|_, _| Ok(vec!["104.16.1.1".into()])));
    let r = run(&Ctx::background(), &e);
    assert_eq!(step(&r, "dns").status, OK, "{:?}", step(&r, "dns"));
    let s = step(&r, "http");
    assert!(s.status == FAIL && s.detail.contains("522 via Cloudflare") && s.hint.contains("timed out"), "{s:?}");
}

/// A TLS server with the test leaf certificate (example.com and
/// www.example.com, issued by "vttctl test CA"); returns its port.
fn tls_server() -> u16 {
    let cert = rustls::pki_types::CertificateDer::from(include_bytes!("../../testdata/troubleshoot/leaf.der").to_vec());
    let key =
        rustls::pki_types::PrivateKeyDer::try_from(include_bytes!("../../testdata/troubleshoot/leaf.key.der").to_vec())
            .unwrap();
    let cfg = Arc::new(
        rustls::ServerConfig::builder_with_provider(crate::http::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap(),
    );
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut sock) = c else { continue };
            let cfg = Arc::clone(&cfg);
            std::thread::spawn(move || {
                let mut conn = rustls::ServerConnection::new(cfg).unwrap();
                while conn.is_handshaking() {
                    if conn.complete_io(&mut sock).is_err() {
                        return;
                    }
                }
                let _ = conn.complete_io(&mut sock);
            });
        }
    });
    port
}

fn test_ca() -> Arc<rustls::RootCertStore> {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(include_bytes!("../../testdata/troubleshoot/ca.der").to_vec()))
        .unwrap();
    Arc::new(roots)
}

#[test]
fn tls() {
    let port = tls_server();
    let mut e = env(port);
    e.cfg.ssl_enabled = true;
    e.cfg.public_prod_port = 443;
    // Unknown authority (Mozilla's roots) and another name.
    let r = run(&Ctx::background(), &e);
    let s = step(&r, "tls");
    assert!(s.status == FAIL && s.detail.contains("certificate"), "{s:?}");
    assert!(
        s.detail.contains(
            "the server sent a certificate for example.com, example.com, www.example.com, issued by vttctl test CA"
        ),
        "{s:?}"
    );
    assert!(s.hint.contains("not from a trusted authority"), "{s:?}");

    // Trusted, but for another name.
    e.root_certs = Some(test_ca());
    let r = run(&Ctx::background(), &e);
    let s = step(&r, "tls");
    assert!(s.status == FAIL && s.hint.contains("for another name"), "{s:?}");

    // Trusted and for this name.
    e.cfg.hostname = "www".into();
    let r = run(&Ctx::background(), &e);
    let s = step(&r, "tls");
    assert_eq!(s.status, OK, "{s:?}");
    assert!(
        s.detail.starts_with("valid for example.com, www.example.com, issued by vttctl test CA, expires 2126-"),
        "{s:?}"
    );
}

#[test]
fn doh() {
    let srv = httpd::testing::start(Arc::new(|req| {
        if req.query_param("type").as_deref() == Some("A") {
            Response::json(200, r#"{"Status":0,"Answer":[{"type":5,"data":"x.cdn."},{"type":1,"data":"203.0.113.7"}]}"#)
        } else {
            Response::json(200, r#"{"Status":0}"#)
        }
    }));
    let got = doh_lookup(srv.url.clone())(&Ctx::background(), "vtt.example.com").unwrap();
    assert_eq!(got, ["203.0.113.7"]);
    let nx = httpd::testing::start(Arc::new(|_| Response::json(200, r#"{"Status":3}"#)));
    let err = doh_lookup(nx.url.clone())(&Ctx::background(), "x.example.com").unwrap_err();
    assert!(err.to_string().contains("NXDOMAIN"));
}

#[test]
fn containers_from_docker() {
    let f = Fake::new();
    f.on("docker ps -a", FakeResponse::out("a1|app|running|Up 3 seconds\nb2|web|exited|Exited (1)\nbad line\n"));
    f.on("docker inspect --format {{.RestartCount}} a1", FakeResponse::out("4\n"));
    let list = prod_containers(&Ctx::background(), &f).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(
        list[0],
        Container {
            id: "a1".into(),
            service: "app".into(),
            state: "running".into(),
            status: "Up 3 seconds".into(),
            restarts: 4
        }
    );
    assert_eq!(list[1].restarts, 0);
    assert_eq!(
        f.commands()[0],
        "docker ps -a --filter label=com.docker.compose.project=foundryvtt_prod --format {{.ID}}|{{.Label \"com.docker.compose.service\"}}|{{.State}}|{{.Status}}"
    );
}

#[test]
fn certificate_states() {
    let dir = crate::testutil::tempdir("acme");
    let p = dir.join("acme.json");
    let now = jiff::Timestamp::now();
    assert!(certificate_state(&p, "vtt.example.com", now).starts_with("not requested yet"));
    let pem = format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        crate::encoding::base64_encode(include_bytes!("../../testdata/troubleshoot/leaf.der"))
    );
    let store = serde_json::json!({"le": {"Certificates": [
        {"domain": {"main": "other.example.com"}, "certificate": ""},
        {"domain": {"main": "example.com"}, "certificate": crate::encoding::base64_encode(pem.as_bytes())},
    ]}});
    std::fs::write(&p, store.to_string()).unwrap();
    assert!(certificate_state(&p, "example.com", now).starts_with("valid until 2126-"));
    let missing = certificate_state(&p, "vtt.example.com", now);
    assert!(missing.contains("(has: example.com, other.example.com)"), "{missing}");
}

#[test]
fn report_text() {
    let rep = Report {
        url: "http://vtt.example.com".into(),
        fqdn: "vtt.example.com".into(),
        mode: "off".into(),
        started: jiff::Timestamp::UNIX_EPOCH,
        steps: vec![Step {
            id: "x".into(),
            title: "X".into(),
            status: FAIL.into(),
            detail: "d".into(),
            hint: "h".into(),
            log: "a\nb\n".into(),
            duration_ms: 1,
        }],
        screenshot: "s.png".into(),
        ok: false,
        summary: "X: d".into(),
    };
    assert_eq!(
        format_report(&rep, Path::new("/h/troubleshoot")),
        "Checking http://vtt.example.com (mode off)\n\n[FAIL] X: d\n       -> h\n       | a\n       | b\n\nX: d\nScreenshot: /h/troubleshoot/s.png\n"
    );
}

#[test]
fn clips_on_char_boundaries() {
    assert_eq!(clip("a  b\n c", 80), "a b c");
    assert_eq!(clip("ééé", 3), "é...");
}
