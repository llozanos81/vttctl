//! IP addresses and CIDR prefixes (the subset of Go's `net/netip` vttctl
//! uses), on top of `std::net`.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

/// `a` with an IPv4-mapped IPv6 address (`::ffff:1.2.3.4`) turned into
/// IPv4.
pub fn unmap(a: IpAddr) -> IpAddr {
    match a {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(a, IpAddr::V4),
        v4 => v4,
    }
}

/// Parse an address; an IPv6 zone (`fe80::1%eth0`) is dropped.
pub fn parse_addr(s: &str) -> Option<IpAddr> {
    let s = s.split_once('%').map_or(s, |(a, _)| a);
    IpAddr::from_str(s).ok()
}

fn bits_of(a: &IpAddr) -> u8 {
    if a.is_ipv4() { 32 } else { 128 }
}

fn to_u128(a: &IpAddr) -> u128 {
    match a {
        IpAddr::V4(v4) => u32::from(*v4) as u128,
        IpAddr::V6(v6) => u128::from(*v6),
    }
}

fn mask(a: IpAddr, bits: u8) -> IpAddr {
    let width = bits_of(&a);
    let keep = |n: u128| {
        if bits == 0 { 0 } else { n & (!0u128 << (width - bits)) }
    };
    match a {
        IpAddr::V4(v4) => IpAddr::V4(Ipv4Addr::from(keep(u32::from(v4) as u128) as u32)),
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(keep(u128::from(v6)))),
    }
}

/// An address and a prefix length, e.g. `10.0.0.0/8`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Prefix {
    addr: IpAddr,
    bits: u8,
}

impl Prefix {
    /// The prefix of `addr` with `bits` bits (`None` if too long).
    pub fn new(addr: IpAddr, bits: u8) -> Option<Self> {
        (bits <= bits_of(&addr)).then_some(Prefix { addr, bits })
    }

    /// The single-address prefix of `a` (/32 or /128), after [`unmap`].
    pub fn host(a: IpAddr) -> Self {
        let a = unmap(a);
        Prefix { addr: a, bits: bits_of(&a) }
    }

    /// Parse `a.b.c.d/n` or `x::/n`.
    pub fn parse(s: &str) -> Option<Self> {
        let (a, n) = s.split_once('/')?;
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) || (n.len() > 1 && n.starts_with('0')) {
            return None;
        }
        Prefix::new(IpAddr::from_str(a).ok()?, n.parse().ok()?)
    }

    /// The prefix with the host bits cleared.
    pub fn masked(self) -> Self {
        Prefix { addr: mask(self.addr, self.bits), bits: self.bits }
    }

    /// The address part.
    pub fn addr(&self) -> IpAddr {
        self.addr
    }

    /// The prefix length.
    pub fn bits(&self) -> u8 {
        self.bits
    }

    /// Whether `a` is inside the prefix. IPv4 never matches IPv6 (unmap
    /// first).
    pub fn contains(&self, a: IpAddr) -> bool {
        a.is_ipv4() == self.addr.is_ipv4() && to_u128(&mask(a, self.bits)) == to_u128(&mask(self.addr, self.bits))
    }
}

impl fmt::Display for Prefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.bits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        let p = Prefix::parse("172.16.5.4/12").unwrap().masked();
        assert_eq!(p.to_string(), "172.16.0.0/12");
        assert!(p.contains("172.31.255.1".parse().unwrap()));
        assert!(!p.contains("172.32.0.1".parse().unwrap()));
        assert!(!p.contains("::1".parse().unwrap()));
        let v6 = Prefix::parse("2001:db8:1:2::5/64").unwrap().masked();
        assert_eq!(v6.to_string(), "2001:db8:1:2::/64");
        assert!(v6.contains("2001:db8:1:2:ffff::1".parse().unwrap()));
        assert_eq!(Prefix::host("::ffff:10.0.0.7".parse().unwrap()).to_string(), "10.0.0.7/32");
        assert_eq!(Prefix::parse("0.0.0.0/0").unwrap().masked().to_string(), "0.0.0.0/0");
        for bad in ["10.0.0.0", "10.0.0.0/33", "10.0.0.0/x", "x/8", "10.0.0.0/08", "::/129"] {
            assert!(Prefix::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(parse_addr("fe80::1%eth0"), Some("fe80::1".parse().unwrap()));
    }
}
