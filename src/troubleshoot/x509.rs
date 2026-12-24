//! Just enough DER to describe a certificate in a troubleshooting report:
//! the subject's and issuer's common names, the DNS names and the expiry.
//! Verification is rustls' job; this only reads.

/// What the report says about a certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertInfo {
    /// The subject's common name ("" if none).
    pub subject_cn: String,
    /// The issuer's common name ("" if none).
    pub issuer_cn: String,
    /// The subject alternative names of type DNS.
    pub dns_names: Vec<String>,
    /// The end of the validity period.
    pub not_after: jiff::Timestamp,
}

const OID_CN: &[u8] = &[0x55, 0x04, 0x03];
const OID_SAN: &[u8] = &[0x55, 0x1d, 0x11];

/// One TLV: the tag, its content and what follows it.
fn tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = b.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n].iter().fold(0usize, |acc, &x| (acc << 8) | usize::from(x));
        (len, &rest[n..])
    };
    if rest.len() < len {
        return None;
    }
    Some((tag, &rest[..len], &rest[len..]))
}

/// The content of the next TLV if it has `tag`.
fn expect(b: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (t, content, rest) = tlv(b)?;
    (t == tag).then_some((content, rest))
}

fn common_name(name: &[u8]) -> String {
    let mut sets = name;
    while let Some((0x31, set, rest)) = tlv(sets) {
        sets = rest;
        let mut atvs = set;
        while let Some((0x30, atv, more)) = tlv(atvs) {
            atvs = more;
            if let Some((oid, value)) = expect(atv, 0x06)
                && oid == OID_CN
                && let Some((_, v, _)) = tlv(value)
            {
                return String::from_utf8_lossy(v).into_owned();
            }
        }
    }
    String::new()
}

fn digits(s: &[u8]) -> Option<i64> {
    if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(s).ok()?.parse().ok()
}

fn time(tag: u8, v: &[u8]) -> Option<jiff::Timestamp> {
    let (year, rest) = match tag {
        0x17 if v.len() >= 12 => {
            let yy = digits(&v[..2])?;
            (if yy < 50 { 2000 + yy } else { 1900 + yy }, &v[2..])
        }
        0x18 if v.len() >= 14 => (digits(&v[..4])?, &v[4..]),
        _ => return None,
    };
    let f = |i: usize| digits(&rest[i..i + 2]);
    let date = jiff::civil::date(i16::try_from(year).ok()?, i8::try_from(f(0)?).ok()?, i8::try_from(f(2)?).ok()?);
    let dt = date.at(i8::try_from(f(4)?).ok()?, i8::try_from(f(6)?).ok()?, i8::try_from(f(8)?).ok()?, 0);
    dt.to_zoned(jiff::tz::TimeZone::UTC).ok().map(|z| z.timestamp())
}

fn dns_names(ext_value: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let Some((mut names, _)) = expect(ext_value, 0x30) else {
        return out;
    };
    while let Some((tag, v, rest)) = tlv(names) {
        names = rest;
        if tag == 0x82 {
            out.push(String::from_utf8_lossy(v).into_owned());
        }
    }
    out
}

/// Parse a DER certificate; `None` if it is not one.
pub fn parse(der: &[u8]) -> Option<CertInfo> {
    let (cert, _) = expect(der, 0x30)?;
    let (tbs, _) = expect(cert, 0x30)?;
    let mut r = tbs;
    if let Some((0xa0, _, rest)) = tlv(r) {
        r = rest;
    }
    let (_, r) = expect(r, 0x02)?; // serial
    let (_, r) = expect(r, 0x30)?; // signature algorithm
    let (issuer, r) = expect(r, 0x30)?;
    let (validity, r) = expect(r, 0x30)?;
    let (subject, r) = expect(r, 0x30)?;
    let (_, mut r) = expect(r, 0x30)?; // public key
    let (_, _, after_before) = tlv(validity)?;
    let (tag, not_after, _) = tlv(after_before)?;
    let not_after = time(tag, not_after)?;
    let mut dns = Vec::new();
    while let Some((tag, v, rest)) = tlv(r) {
        r = rest;
        if tag != 0xa3 {
            continue;
        }
        let Some((mut exts, _)) = expect(v, 0x30) else { break };
        while let Some((0x30, ext, more)) = tlv(exts) {
            exts = more;
            let Some((oid, mut e)) = expect(ext, 0x06) else { continue };
            if let Some((0x01, _, rest)) = tlv(e) {
                e = rest; // critical
            }
            if oid == OID_SAN
                && let Some((value, _)) = expect(e, 0x04)
            {
                dns = dns_names(value);
            }
        }
    }
    Some(CertInfo { subject_cn: common_name(subject), issuer_cn: common_name(issuer), dns_names: dns, not_after })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_test_certificates() {
        let leaf = parse(include_bytes!("../../testdata/troubleshoot/leaf.der")).unwrap();
        assert_eq!(leaf.subject_cn, "example.com");
        assert_eq!(leaf.issuer_cn, "vttctl test CA");
        assert_eq!(leaf.dns_names, ["example.com", "www.example.com"]);
        assert_eq!(leaf.not_after.strftime("%Y").to_string(), "2126"); // GeneralizedTime
        let ca = parse(include_bytes!("../../testdata/troubleshoot/ca.der")).unwrap();
        assert_eq!(ca.subject_cn, "vttctl test CA");
        assert!(ca.dns_names.is_empty());
        assert!(parse(b"\x30\x03\x02\x01\x00").is_none());
        assert!(parse(b"").is_none());
    }

    #[test]
    fn utc_time() {
        assert_eq!(time(0x17, b"491231235959Z").unwrap().to_string(), "2049-12-31T23:59:59Z");
        assert_eq!(time(0x17, b"500101000000Z").unwrap().to_string(), "1950-01-01T00:00:00Z");
        assert!(time(0x17, b"5001").is_none());
    }
}
