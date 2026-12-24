//! Queries FoundryVTT's `/api/status` endpoint and normalizes the answer
//! into vttctl's canonical status schema.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ctx::Ctx;

/// The canonical schema printed by `vttctl status --json`. Field order and
/// names are part of the compatibility contract.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Status {
    /// "ok" or "error".
    pub running: String,
    /// HTTP status, 0 when unreachable.
    pub http: u16,
    /// A world is active.
    pub active: bool,
    /// FoundryVTT version.
    pub version: Option<String>,
    /// Active world.
    pub world: Option<String>,
    /// Game system.
    pub system: Option<String>,
    /// Game system version.
    #[serde(rename = "systemVersion")]
    pub system_version: Option<String>,
    /// RFC 3339 UTC.
    pub timestamp: String,
}

impl Status {
    /// Whether FoundryVTT answered.
    pub fn up(&self) -> bool {
        self.running == "ok"
    }
    /// The version or "".
    pub fn version_str(&self) -> &str {
        self.version.as_deref().unwrap_or("")
    }
    /// The active world or "".
    pub fn world_str(&self) -> &str {
        self.world.as_deref().unwrap_or("")
    }
    /// The game system or "".
    pub fn system_str(&self) -> &str {
        self.system.as_deref().unwrap_or("")
    }
}

#[derive(Deserialize)]
struct Foundry {
    #[serde(default)]
    active: bool,
    version: Option<String>,
    world: Option<String>,
    system: Option<String>,
    #[serde(rename = "systemVersion")]
    system_version: Option<String>,
}

/// RFC 3339 in UTC without fractions, like Go's `time.RFC3339`.
pub fn rfc3339(t: jiff::Timestamp) -> String {
    t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Queries `url` (http://localhost:<port>/api/status). It never fails:
/// connection problems produce running "error" with http 0.
pub fn fetch(ctx: &Ctx, url: &str, now: jiff::Timestamp) -> Status {
    let mut s = Status {
        running: "error".into(),
        http: 0,
        active: false,
        version: None,
        world: None,
        system: None,
        system_version: None,
        timestamp: rfc3339(now),
    };
    let ctx = ctx.with_timeout(Duration::from_secs(5));
    let Ok(resp) = crate::http::get_with(&ctx, url, &[("Accept", "application/json")]) else { return s };
    s.http = resp.status().as_u16();
    if s.http != 200 {
        return s;
    }
    let Ok(body) = crate::http::read_limited(resp, 1 << 20) else { return s };
    let Ok(f) = serde_json::from_slice::<Foundry>(&body) else { return s };
    s.running = "ok".into();
    s.active = f.active;
    s.version = f.version;
    s.world = f.world;
    s.system = f.system;
    s.system_version = f.system_version;
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::testserver::serve;

    fn now() -> jiff::Timestamp {
        "2026-01-02T03:04:05Z".parse().unwrap()
    }

    #[test]
    fn active_world() {
        let url = serve(|_| {
            (200, br#"{"active":true,"version":"13.346","world":"lost-mine","system":"dnd5e","systemVersion":"5.0.0","users":2}"#.to_vec())
        });
        let s = fetch(&Ctx::background(), &url, now());
        assert_eq!(
            serde_json::to_string(&s).unwrap(),
            r#"{"running":"ok","http":200,"active":true,"version":"13.346","world":"lost-mine","system":"dnd5e","systemVersion":"5.0.0","timestamp":"2026-01-02T03:04:05Z"}"#
        );
    }

    #[test]
    fn errors() {
        let ctx = Ctx::background();
        let cases = [
            (serve(|_| (502, b"<html>".to_vec())), 502),
            (serve(|_| (200, b"<html>".to_vec())), 200),
            ("http://127.0.0.1:1/api/status".to_string(), 0),
        ];
        for (url, code) in cases {
            let s = fetch(&ctx, &url, now());
            assert!(!s.up() && s.running == "error" && s.http == code && !s.active && s.version.is_none(), "{s:?}");
        }
        let s = fetch(&ctx, "http://127.0.0.1:1/", now());
        assert_eq!(
            serde_json::to_string(&s).unwrap(),
            r#"{"running":"error","http":0,"active":false,"version":null,"world":null,"system":null,"systemVersion":null,"timestamp":"2026-01-02T03:04:05Z"}"#
        );
    }
}
