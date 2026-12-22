//! Deciding which record changes bring the provider in line with the agreed public addresses.

use std::net::IpAddr;

use super::record::{ManagedRecord, RecordKind, RemoteRecord};

/// TTL value Cloudflare treats as "automatic".
pub const TTL_AUTO: u32 = 1;

/// A managed record together with every record of the same name found at the provider.
#[derive(Debug, Clone)]
pub struct Observed {
    pub managed: ManagedRecord,
    pub remote: Vec<RemoteRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Update {
        zone: String,
        id: String,
        name: String,
        kind: RecordKind,
        from: String,
        to: String,
    },
    Create {
        zone: String,
        name: String,
        kind: RecordKind,
        content: String,
        proxied: bool,
        ttl: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    /// No agreed address for this record's family.
    AddressUnknown { name: String, kind: RecordKind },
    /// The record does not exist and creating records is disabled.
    Missing { name: String, kind: RecordKind },
    /// More than one record of this name and type exists; changing one of them would be a guess.
    Ambiguous {
        name: String,
        kind: RecordKind,
        count: usize,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub changes: Vec<Change>,
    pub unchanged: Vec<(String, RecordKind)>,
    pub skipped: Vec<Skip>,
}

fn address_for(kind: RecordKind, v4: Option<IpAddr>, v6: Option<IpAddr>) -> Option<IpAddr> {
    match kind {
        RecordKind::A => v4.filter(IpAddr::is_ipv4),
        RecordKind::AAAA => v6.filter(IpAddr::is_ipv6),
    }
}

/// Plans the changes for every observed record. New records copy `proxied` and `ttl` from a record of the same
/// name and another type when one exists (an AAAA next to an existing A behaves like the A).
pub fn plan(
    observed: &[Observed],
    v4: Option<IpAddr>,
    v6: Option<IpAddr>,
    create_missing: bool,
) -> Plan {
    let mut out = Plan::default();
    for o in observed {
        let m = &o.managed;
        let Some(addr) = address_for(m.kind, v4, v6) else {
            out.skipped.push(Skip::AddressUnknown {
                name: m.name.clone(),
                kind: m.kind,
            });
            continue;
        };
        let content = addr.to_string();
        let same: Vec<&RemoteRecord> = o
            .remote
            .iter()
            .filter(|r| r.kind == m.kind && r.name == m.name)
            .collect();
        match same.as_slice() {
            [] if create_missing => {
                let sibling = o
                    .remote
                    .iter()
                    .find(|r| r.name == m.name && r.kind != m.kind);
                out.changes.push(Change::Create {
                    zone: m.zone.clone(),
                    name: m.name.clone(),
                    kind: m.kind,
                    content,
                    proxied: sibling.is_some_and(|s| s.proxied),
                    ttl: sibling.map_or(TTL_AUTO, |s| s.ttl),
                });
            }
            [] => out.skipped.push(Skip::Missing {
                name: m.name.clone(),
                kind: m.kind,
            }),
            [r] if r.content == content => out.unchanged.push((m.name.clone(), m.kind)),
            [r] => out.changes.push(Change::Update {
                zone: m.zone.clone(),
                id: r.id.clone(),
                name: m.name.clone(),
                kind: m.kind,
                from: r.content.clone(),
                to: content,
            }),
            many => out.skipped.push(Skip::Ambiguous {
                name: m.name.clone(),
                kind: m.kind,
                count: many.len(),
            }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn managed(name: &str, kind: RecordKind) -> ManagedRecord {
        ManagedRecord {
            zone: "example.com".into(),
            name: name.into(),
            kind,
        }
    }

    fn remote(
        id: &str,
        name: &str,
        kind: RecordKind,
        content: &str,
        proxied: bool,
    ) -> RemoteRecord {
        RemoteRecord {
            id: id.into(),
            name: name.into(),
            kind,
            content: content.into(),
            proxied,
            ttl: 300,
        }
    }

    fn v4(s: &str) -> Option<IpAddr> {
        Some(s.parse().unwrap())
    }

    #[test]
    fn changed_address_is_updated() {
        let o = [Observed {
            managed: managed("example.com", RecordKind::A),
            remote: vec![remote("r1", "example.com", RecordKind::A, "1.1.1.1", true)],
        }];
        let p = plan(&o, v4("2.2.2.2"), None, false);
        assert_eq!(
            p.changes,
            vec![Change::Update {
                zone: "example.com".into(),
                id: "r1".into(),
                name: "example.com".into(),
                kind: RecordKind::A,
                from: "1.1.1.1".into(),
                to: "2.2.2.2".into()
            }]
        );
    }

    #[test]
    fn same_address_is_left_alone() {
        let o = [Observed {
            managed: managed("example.com", RecordKind::A),
            remote: vec![remote("r1", "example.com", RecordKind::A, "2.2.2.2", true)],
        }];
        let p = plan(&o, v4("2.2.2.2"), None, false);
        assert!(p.changes.is_empty());
        assert_eq!(
            p.unchanged,
            vec![("example.com".to_string(), RecordKind::A)]
        );
    }

    #[test]
    fn unknown_family_is_skipped_never_deleted() {
        let o = [Observed {
            managed: managed("example.com", RecordKind::AAAA),
            remote: vec![remote(
                "r1",
                "example.com",
                RecordKind::AAAA,
                "2001:db8::1",
                false,
            )],
        }];
        let p = plan(&o, v4("2.2.2.2"), None, true);
        assert!(p.changes.is_empty());
        assert_eq!(
            p.skipped,
            vec![Skip::AddressUnknown {
                name: "example.com".into(),
                kind: RecordKind::AAAA
            }]
        );
    }

    #[test]
    fn missing_record_is_created_like_its_sibling() {
        let o = [Observed {
            managed: managed("example.com", RecordKind::AAAA),
            remote: vec![remote("r1", "example.com", RecordKind::A, "2.2.2.2", true)],
        }];
        let p = plan(
            &o,
            v4("2.2.2.2"),
            Some("2001:db8::5".parse().unwrap()),
            true,
        );
        assert_eq!(
            p.changes,
            vec![Change::Create {
                zone: "example.com".into(),
                name: "example.com".into(),
                kind: RecordKind::AAAA,
                content: "2001:db8::5".into(),
                proxied: true,
                ttl: 300
            }]
        );
    }

    #[test]
    fn missing_record_without_create_is_skipped() {
        let o = [Observed {
            managed: managed("example.com", RecordKind::A),
            remote: vec![],
        }];
        let p = plan(&o, v4("2.2.2.2"), None, false);
        assert_eq!(
            p.skipped,
            vec![Skip::Missing {
                name: "example.com".into(),
                kind: RecordKind::A
            }]
        );
    }

    #[test]
    fn several_records_of_one_name_are_not_touched() {
        let o = [Observed {
            managed: managed("example.com", RecordKind::A),
            remote: vec![
                remote("r1", "example.com", RecordKind::A, "1.1.1.1", false),
                remote("r2", "example.com", RecordKind::A, "3.3.3.3", false),
            ],
        }];
        let p = plan(&o, v4("2.2.2.2"), None, true);
        assert!(p.changes.is_empty());
        assert_eq!(
            p.skipped,
            vec![Skip::Ambiguous {
                name: "example.com".into(),
                kind: RecordKind::A,
                count: 2
            }]
        );
    }
}
