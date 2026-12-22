//! Agreeing on the public address from several independent observations.

use std::collections::BTreeMap;
use std::net::IpAddr;

/// What kind of address an observation is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressClass {
    Public,
    /// Carrier-grade NAT (100.64.0.0/10): shared by the provider, not reachable from the internet.
    Cgnat,
    /// Private, link-local, unique-local or documentation ranges.
    Private,
    Loopback,
    /// Unspecified, multicast, broadcast and similar: never a host address.
    Unusable,
}

pub fn classify(ip: IpAddr) -> AddressClass {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if v4.is_loopback() {
                AddressClass::Loopback
            } else if v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || o[0] == 0
                || o[0] >= 240
            {
                AddressClass::Unusable
            } else if o[0] == 100 && (64..=127).contains(&o[1]) {
                AddressClass::Cgnat
            } else if v4.is_private()
                || v4.is_link_local()
                || v4.is_documentation()
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
            {
                AddressClass::Private
            } else {
                AddressClass::Public
            }
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            if v6.is_loopback() {
                AddressClass::Loopback
            } else if v6.is_unspecified() || v6.is_multicast() {
                AddressClass::Unusable
            } else if (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || s[0] == 0x2001 && s[1] == 0x0db8
            {
                AddressClass::Private
            } else {
                AddressClass::Public
            }
        }
    }
}

/// Outcome of comparing what the address sources reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Consensus {
    /// At least `min_agree` sources reported this public address and no other address got as many votes.
    Agreed(IpAddr),
    /// The sources agree, but on an address that is not publicly reachable (e.g. CGNAT). Nothing is written.
    NotPublic(IpAddr, AddressClass),
    /// Too few sources answered to decide; nothing should be written.
    Unknown { answered: usize, required: usize },
    /// Sources answered with different addresses and none reached the quorum; nothing should be written.
    Disputed(Vec<(IpAddr, usize)>),
}

impl Consensus {
    pub fn agreed(&self) -> Option<IpAddr> {
        match self {
            Consensus::Agreed(ip) => Some(*ip),
            _ => None,
        }
    }
}

/// Decides the public address from source observations (`None` = the source failed).
///
/// An address is accepted only when it has at least `min_agree` votes and strictly more votes than any other
/// address, so a single wrong source can never cause a write. An agreed address that is not public is reported as
/// such instead of being accepted.
pub fn consensus(observations: &[Option<IpAddr>], min_agree: usize) -> Consensus {
    let required = min_agree.max(1);
    let mut votes: BTreeMap<IpAddr, usize> = BTreeMap::new();
    for ip in observations.iter().flatten() {
        *votes.entry(*ip).or_default() += 1;
    }
    let answered: usize = votes.values().sum();
    if answered < required {
        return Consensus::Unknown { answered, required };
    }
    let mut ranked: Vec<(IpAddr, usize)> = votes.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let (best, count) = ranked[0];
    let runner_up = ranked.get(1).map_or(0, |r| r.1);
    if count < required || count <= runner_up {
        return Consensus::Disputed(ranked);
    }
    match classify(best) {
        AddressClass::Public => Consensus::Agreed(best),
        class => Consensus::NotPublic(best, class),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> Option<IpAddr> {
        Some(s.parse().unwrap())
    }

    #[test]
    fn agreeing_sources_win() {
        let c = consensus(&[ip("1.2.3.4"), ip("1.2.3.4"), None], 2);
        assert_eq!(c, Consensus::Agreed("1.2.3.4".parse().unwrap()));
    }

    #[test]
    fn one_wrong_source_is_outvoted() {
        let c = consensus(&[ip("1.2.3.4"), ip("9.9.9.9"), ip("1.2.3.4")], 2);
        assert_eq!(c, Consensus::Agreed("1.2.3.4".parse().unwrap()));
    }

    #[test]
    fn too_few_answers_is_unknown() {
        assert_eq!(
            consensus(&[ip("1.2.3.4"), None, None], 2),
            Consensus::Unknown {
                answered: 1,
                required: 2
            }
        );
        assert_eq!(
            consensus(&[], 2),
            Consensus::Unknown {
                answered: 0,
                required: 2
            }
        );
    }

    #[test]
    fn a_tie_is_disputed() {
        assert!(matches!(
            consensus(&[ip("1.2.3.4"), ip("9.9.9.9")], 1),
            Consensus::Disputed(_)
        ));
    }

    #[test]
    fn quorum_not_reached_is_disputed() {
        assert!(matches!(
            consensus(&[ip("1.2.3.4"), ip("9.9.9.9"), ip("5.5.5.5")], 2),
            Consensus::Disputed(_)
        ));
    }

    #[test]
    fn carrier_grade_nat_is_detected() {
        let c = consensus(&[ip("100.72.1.9"), ip("100.72.1.9")], 2);
        assert_eq!(
            c,
            Consensus::NotPublic("100.72.1.9".parse().unwrap(), AddressClass::Cgnat)
        );
    }

    #[test]
    fn address_classes() {
        let c = |s: &str| classify(s.parse().unwrap());
        assert_eq!(c("8.8.8.8"), AddressClass::Public);
        assert_eq!(c("10.1.2.3"), AddressClass::Private);
        assert_eq!(c("192.168.1.1"), AddressClass::Private);
        assert_eq!(c("100.64.0.1"), AddressClass::Cgnat);
        assert_eq!(c("100.128.0.1"), AddressClass::Public);
        assert_eq!(c("127.0.0.1"), AddressClass::Loopback);
        assert_eq!(c("0.0.0.0"), AddressClass::Unusable);
        assert_eq!(c("2606:4700::1111"), AddressClass::Public);
        assert_eq!(c("fd00::1"), AddressClass::Private);
        assert_eq!(c("fe80::1"), AddressClass::Private);
        assert_eq!(c("2001:db8::1"), AddressClass::Private);
        assert_eq!(c("::1"), AddressClass::Loopback);
    }
}
