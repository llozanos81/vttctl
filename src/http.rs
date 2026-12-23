//! The HTTP client vttctl uses for FoundryVTT, GitHub, Cloudflare and
//! address checks: `ureq` with `rustls` and the `ring` provider (see ADR
//! 0002), Mozilla's root certificates built in (job containers have no CA
//! store), and the [`Ctx`] deadline applied to every request.

use std::io::Read;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use anyhow::Context;

use crate::ctx::Ctx;

/// How long a server may take to start answering (the Go client's
/// ResponseHeaderTimeout); the body may take longer (large downloads).
pub const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);

/// A response: status, headers and a streaming body.
pub type Response = ureq::http::Response<ureq::Body>;

/// The rustls crypto provider (ring) used for every TLS connection.
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    // rustls 0.23.48 deprecated the ring provider because ring has no
    // post-quantum key exchange; the only provider with one is aws-lc-rs, a
    // large C library (ADR 0002). vttctl's traffic is public downloads and
    // short-lived URLs, so classic X25519/P-256 is acceptable.
    #[allow(deprecated)]
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Accepts any certificate.
#[derive(Debug)]
struct AcceptAny(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Finishes a TLS client configuration that accepts any certificate: only
/// to describe a broken certificate (troubleshoot) or to reach a test
/// server with a self-signed one, never to transfer data that matters.
pub fn accept_any_certificate(
    builder: rustls::ConfigBuilder<rustls::ClientConfig, rustls::WantsVerifier>,
    provider: Arc<rustls::crypto::CryptoProvider>,
) -> rustls::ClientConfig {
    builder.dangerous().with_custom_certificate_verifier(Arc::new(AcceptAny(provider))).with_no_client_auth()
}

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    let provider = provider();
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .unversioned_rustls_crypto_provider(provider)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .timeout_recv_response(Some(RESPONSE_TIMEOUT))
        .user_agent(concat!("vttctl/", env!("CARGO_PKG_VERSION")))
        .build()
        .new_agent()
});

fn deadline(ctx: &Ctx) -> anyhow::Result<Option<Duration>> {
    ctx.check()?;
    Ok(ctx.remaining())
}

/// GET `url`. Any status is returned; transport errors and the deadline
/// are errors.
pub fn get(ctx: &Ctx, url: &str) -> anyhow::Result<Response> {
    get_with(ctx, url, &[])
}

/// GET `url` with extra request headers.
pub fn get_with(ctx: &Ctx, url: &str, headers: &[(&str, &str)]) -> anyhow::Result<Response> {
    let mut req = AGENT.get(url).config().timeout_global(deadline(ctx)?).build();
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    req.call().with_context(|| format!("GET {}", redact(url)))
}

/// GET `url` without following redirects: a 3xx answer is returned as is.
pub fn get_once(ctx: &Ctx, url: &str, headers: &[(&str, &str)]) -> anyhow::Result<Response> {
    let mut req =
        AGENT.get(url).config().timeout_global(deadline(ctx)?).max_redirects(0).max_redirects_will_error(false).build();
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    req.call().with_context(|| format!("GET {}", redact(url)))
}

/// PUT an empty body to `url`.
pub fn put_empty(ctx: &Ctx, url: &str) -> anyhow::Result<Response> {
    AGENT
        .put(url)
        .config()
        .timeout_global(deadline(ctx)?)
        .build()
        .send_empty()
        .with_context(|| format!("PUT {}", redact(url)))
}

/// The body of `resp`, at most `limit` bytes (the rest is ignored).
pub fn read_limited(resp: Response, limit: u64) -> anyhow::Result<Vec<u8>> {
    let mut buf = Vec::new();
    resp.into_body().into_reader().take(limit).read_to_end(&mut buf).context("read the response")?;
    Ok(buf)
}

/// `url` without its query string and credentials: FoundryVTT download
/// URLs are timed and personal and must never reach a log or an error.
pub fn redact(url: &str) -> String {
    let no_query = url.split(['?', '#']).next().unwrap_or(url);
    match no_query.split_once("://") {
        Some((scheme, rest)) => {
            let rest = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
            format!("{scheme}://{rest}")
        }
        None => no_query.to_string(),
    }
}

#[cfg(test)]
pub(crate) mod testserver {
    //! A one-request-at-a-time HTTP server for tests.

    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    /// Serve `respond(path)` = (status, body) on 127.0.0.1 in a thread;
    /// returns the base URL.
    pub fn serve(respond: impl Fn(&str) -> (u16, Vec<u8>) + Send + 'static) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for conn in l.incoming() {
                let Ok(mut c) = conn else { continue };
                let mut r = BufReader::new(c.try_clone().unwrap());
                let mut first = String::new();
                if r.read_line(&mut first).is_err() {
                    continue;
                }
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                }
                let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (status, body) = respond(&path);
                let _ = write!(c, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = c.write_all(&body);
            }
        });
        format!("http://{addr}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_and_deadline() {
        let base = testserver::serve(|p| if p == "/ok" { (200, b"hello".to_vec()) } else { (404, Vec::new()) });
        let ctx = Ctx::background();
        let r = get(&ctx, &format!("{base}/ok")).unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(read_limited(r, 3).unwrap(), b"hel");
        assert_eq!(get(&ctx, &format!("{base}/missing")).unwrap().status(), 404);
        let done = Ctx::background();
        done.cancel();
        assert!(get(&done, &format!("{base}/ok")).is_err());
    }

    #[test]
    fn redacts_timed_urls() {
        assert_eq!(
            redact("https://r2.foundryvtt.com/releases/13.346/FoundryVTT-13.346.zip?verify=abc&expires=1"),
            "https://r2.foundryvtt.com/releases/13.346/FoundryVTT-13.346.zip"
        );
        assert_eq!(redact("https://user:pw@host/p#x"), "https://host/p");
    }

    #[test]
    fn tls_client_is_configured() {
        // Building the agent installs the ring provider and the roots; a
        // bad TLS endpoint fails with a TLS error rather than panicking.
        let ctx = Ctx::background().with_timeout(Duration::from_secs(5));
        let base = testserver::serve(|_| (200, Vec::new())).replace("http://", "https://");
        assert!(get(&ctx, &base).is_err());
    }
}
