//! Traefik integration test: `docker compose config` accepts the generated
//! override with the shipped Compose file. It only parses files and creates
//! nothing (`make integration`).

use std::process::Command;
use std::sync::Arc;

use vttctl::config::{self, Config, Paths};
use vttctl::docker::Client;
use vttctl::execx::Os;

fn cfg(mode: &str) -> Config {
    let mut c =
        Config { traefik: mode.into(), hostname: "vtt".into(), domain: "example.com".into(), ..Config::default() };
    if mode == config::TRAEFIK_MANAGED {
        c.ssl_enabled = true;
        c.public_prod_port = 443;
    }
    c
}

#[test]
#[ignore = "needs Docker: make integration"]
fn integration_compose_accepts_override() {
    if !Command::new("docker").args(["compose", "version"]).output().is_ok_and(|o| o.status.success()) {
        eprintln!("docker compose unavailable: skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("vttctl-it-traefik-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let base = dir.join("docker-compose.yml");
    std::fs::write(&base, vttctl::assets::home("docker/docker-compose.yml").unwrap()).unwrap();

    let mut external = cfg(config::TRAEFIK_EXTERNAL);
    external.traefik_network = "src_default".into();
    external.traefik_entrypoint = "websecure".into();
    external.traefik_cert_resolver = "le".into();
    external.ssl_enabled = true;
    external.public_prod_port = 443;
    let cases = [
        ("external-default", cfg(config::TRAEFIK_EXTERNAL), vec![], vec![]),
        (
            "external-https",
            external,
            vec!["traefik.http.routers.vttctl.tls.certresolver: le", "name: src_default"],
            vec![],
        ),
        (
            "managed",
            cfg(config::TRAEFIK_MANAGED),
            vec![
                "traefik:",
                "published: \"80\"",
                "published: \"443\"",
                "host_ip: 127.0.0.1",
                "TRUSTED_PROXY_HOSTS: traefik",
            ],
            vec![],
        ),
        ("off", cfg(config::TRAEFIK_OFF), vec![], vec!["traefik.enable"]),
    ];
    let mut failures = Vec::new();
    for (name, c, want, unwanted) in cases {
        let out = vttctl::traefik::override_file(&c, &[]).unwrap();
        let file = dir.join(format!("{name}.yml"));
        std::fs::write(&file, &out).unwrap();
        let client = Client::new(Arc::new(Os), Paths::new(&dir), c);
        let mut cmd = Command::new("docker");
        cmd.args(["compose", "-p", "vttctl-it-config", "-f"]).arg(&base).arg("-f").arg(&file).arg("config");
        for kv in client.compose_env() {
            if let Some((k, v)) = kv.split_once('=') {
                cmd.env(k, v);
            }
        }
        let got = cmd.output().unwrap();
        let s = String::from_utf8_lossy(&got.stdout).into_owned() + &String::from_utf8_lossy(&got.stderr);
        if !got.status.success() {
            failures.push(format!("{name}: compose config failed:\n{s}\n{}", String::from_utf8_lossy(&out)));
            continue;
        }
        for w in want {
            if !s.contains(w) {
                failures.push(format!("{name}: missing {w:?} in\n{s}"));
            }
        }
        for u in unwanted {
            if s.contains(u) {
                failures.push(format!("{name}: unexpected {u:?} in\n{s}"));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
