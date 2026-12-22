//! Deciding what to do for one desired record, given what the provider holds for its name.

use std::net::IpAddr;

use super::record::{DesiredRecord, RecordKind, RemoteRecord, owner_of};

/// TTL value Cloudflare treats as "automatic".
pub const TTL_AUTO: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Set the content; `set_marker` also writes the ownership marker (adoption).
    Update {
        id: String,
        kind: RecordKind,
        from: String,
        to: String,
        set_marker: bool,
    },
    Create {
        kind: RecordKind,
        content: String,
        proxied: bool,
        ttl: u32,
    },
    Delete {
        id: String,
        kind: RecordKind,
        content: String,
    },
}

/// The state of one record type of a desired record after the decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KindState {
    InSync {
        content: String,
    },
    Changed {
        from: String,
        to: String,
    },
    Created {
        content: String,
    },
    Adopted {
        from: String,
        to: String,
    },
    /// No agreed public address for this family.
    AddressUnknown,
    /// The record does not exist and creating it is not allowed.
    Missing,
    /// Several records of this name and type exist.
    Ambiguous {
        count: usize,
    },
    /// The record exists but belongs to someone else (`owner`), or to nobody and adoption is off (`None`).
    NotOwned {
        owner: Option<String>,
    },
}

impl KindState {
    /// Whether this state needs attention (counts against readiness).
    pub fn is_problem(&self) -> bool {
        matches!(
            self,
            KindState::Missing
                | KindState::Ambiguous { .. }
                | KindState::NotOwned { .. }
                | KindState::AddressUnknown
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decision {
    pub actions: Vec<Action>,
    pub states: Vec<(RecordKind, KindState)>,
}

fn address_for(kind: RecordKind, v4: Option<IpAddr>, v6: Option<IpAddr>) -> Option<IpAddr> {
    match kind {
        RecordKind::A => v4.filter(IpAddr::is_ipv4),
        RecordKind::AAAA => v6.filter(IpAddr::is_ipv6),
    }
}

pub fn decide(
    d: &DesiredRecord,
    remote: &[RemoteRecord],
    v4: Option<IpAddr>,
    v6: Option<IpAddr>,
) -> Decision {
    let mut out = Decision::default();
    for &kind in &d.kinds {
        let Some(addr) = address_for(kind, v4, v6) else {
            out.states.push((kind, KindState::AddressUnknown));
            continue;
        };
        let content = addr.to_string();
        let same: Vec<&RemoteRecord> = remote
            .iter()
            .filter(|r| r.kind == kind && r.name == d.name)
            .collect();
        let state = match same.as_slice() {
            [] if d.create_if_missing => {
                let sibling = remote.iter().find(|r| r.name == d.name && r.kind != kind);
                out.actions.push(Action::Create {
                    kind,
                    content: content.clone(),
                    proxied: sibling.is_some_and(|s| s.proxied),
                    ttl: sibling.map_or(TTL_AUTO, |s| s.ttl),
                });
                KindState::Created { content }
            }
            [] => KindState::Missing,
            [r] => match owner_of(r.comment.as_deref()) {
                Some(o) if o == d.owner => {
                    if r.content == content {
                        KindState::InSync { content }
                    } else {
                        out.actions.push(Action::Update {
                            id: r.id.clone(),
                            kind,
                            from: r.content.clone(),
                            to: content.clone(),
                            set_marker: false,
                        });
                        KindState::Changed {
                            from: r.content.clone(),
                            to: content,
                        }
                    }
                }
                Some(other) => KindState::NotOwned {
                    owner: Some(other.to_string()),
                },
                None if d.adopt => {
                    out.actions.push(Action::Update {
                        id: r.id.clone(),
                        kind,
                        from: r.content.clone(),
                        to: content.clone(),
                        set_marker: true,
                    });
                    KindState::Adopted {
                        from: r.content.clone(),
                        to: content,
                    }
                }
                None => KindState::NotOwned { owner: None },
            },
            many => KindState::Ambiguous { count: many.len() },
        };
        out.states.push((kind, state));
    }
    out
}

/// Records to delete when a desired record goes away with the Delete policy: only the ones carrying its marker.
pub fn deletions(d: &DesiredRecord, remote: &[RemoteRecord]) -> Vec<Action> {
    remote
        .iter()
        .filter(|r| {
            r.name == d.name
                && d.kinds.contains(&r.kind)
                && owner_of(r.comment.as_deref()) == Some(d.owner.as_str())
        })
        .map(|r| Action::Delete {
            id: r.id.clone(),
            kind: r.kind,
            content: r.content.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::record::ownership_marker;

    const OWNER: &str = "ns/rec";

    fn desired(kinds: &[RecordKind], create: bool, adopt: bool) -> DesiredRecord {
        DesiredRecord {
            owner: OWNER.into(),
            zone: "example.com".into(),
            name: "example.com".into(),
            kinds: kinds.to_vec(),
            create_if_missing: create,
            adopt,
        }
    }

    fn rec(id: &str, kind: RecordKind, content: &str, owner: Option<&str>) -> RemoteRecord {
        RemoteRecord {
            id: id.into(),
            name: "example.com".into(),
            kind,
            content: content.into(),
            proxied: true,
            ttl: 300,
            comment: owner.map(ownership_marker),
        }
    }

    fn v4(s: &str) -> Option<IpAddr> {
        Some(s.parse().unwrap())
    }

    #[test]
    fn owned_record_is_updated() {
        let d = decide(
            &desired(&[RecordKind::A], false, false),
            &[rec("r1", RecordKind::A, "1.1.1.1", Some(OWNER))],
            v4("2.2.2.2"),
            None,
        );
        assert_eq!(
            d.actions,
            vec![Action::Update {
                id: "r1".into(),
                kind: RecordKind::A,
                from: "1.1.1.1".into(),
                to: "2.2.2.2".into(),
                set_marker: false
            }]
        );
        assert_eq!(
            d.states,
            vec![(
                RecordKind::A,
                KindState::Changed {
                    from: "1.1.1.1".into(),
                    to: "2.2.2.2".into()
                }
            )]
        );
    }

    #[test]
    fn owned_record_in_sync_needs_nothing() {
        let d = decide(
            &desired(&[RecordKind::A], false, false),
            &[rec("r1", RecordKind::A, "2.2.2.2", Some(OWNER))],
            v4("2.2.2.2"),
            None,
        );
        assert!(d.actions.is_empty());
        assert_eq!(
            d.states,
            vec![(
                RecordKind::A,
                KindState::InSync {
                    content: "2.2.2.2".into()
                }
            )]
        );
    }

    #[test]
    fn unmarked_record_is_only_adopted_when_asked() {
        let r = [rec("r1", RecordKind::A, "2.2.2.2", None)];
        let no = decide(
            &desired(&[RecordKind::A], false, false),
            &r,
            v4("2.2.2.2"),
            None,
        );
        assert!(no.actions.is_empty());
        assert_eq!(
            no.states,
            vec![(RecordKind::A, KindState::NotOwned { owner: None })]
        );
        let yes = decide(
            &desired(&[RecordKind::A], false, true),
            &r,
            v4("2.2.2.2"),
            None,
        );
        assert_eq!(
            yes.actions,
            vec![Action::Update {
                id: "r1".into(),
                kind: RecordKind::A,
                from: "2.2.2.2".into(),
                to: "2.2.2.2".into(),
                set_marker: true
            }]
        );
    }

    #[test]
    fn foreign_owner_is_never_touched() {
        let d = decide(
            &desired(&[RecordKind::A], true, true),
            &[rec("r1", RecordKind::A, "1.1.1.1", Some("other/owner"))],
            v4("2.2.2.2"),
            None,
        );
        assert!(d.actions.is_empty());
        assert_eq!(
            d.states,
            vec![(
                RecordKind::A,
                KindState::NotOwned {
                    owner: Some("other/owner".into())
                }
            )]
        );
    }

    #[test]
    fn missing_record_is_created_like_its_sibling() {
        let d = decide(
            &desired(&[RecordKind::AAAA], true, false),
            &[rec("r1", RecordKind::A, "2.2.2.2", Some(OWNER))],
            v4("2.2.2.2"),
            Some("2001:4860::5".parse().unwrap()),
        );
        assert_eq!(
            d.actions,
            vec![Action::Create {
                kind: RecordKind::AAAA,
                content: "2001:4860::5".into(),
                proxied: true,
                ttl: 300
            }]
        );
    }

    #[test]
    fn unknown_family_is_reported_and_left_alone() {
        let d = decide(
            &desired(&[RecordKind::A, RecordKind::AAAA], true, true),
            &[rec("r1", RecordKind::A, "2.2.2.2", Some(OWNER))],
            v4("2.2.2.2"),
            None,
        );
        assert!(d.actions.is_empty());
        assert_eq!(d.states[1], (RecordKind::AAAA, KindState::AddressUnknown));
    }

    #[test]
    fn duplicates_are_not_touched() {
        let r = [
            rec("r1", RecordKind::A, "1.1.1.1", Some(OWNER)),
            rec("r2", RecordKind::A, "3.3.3.3", Some(OWNER)),
        ];
        let d = decide(
            &desired(&[RecordKind::A], true, true),
            &r,
            v4("2.2.2.2"),
            None,
        );
        assert!(d.actions.is_empty());
        assert_eq!(
            d.states,
            vec![(RecordKind::A, KindState::Ambiguous { count: 2 })]
        );
    }

    #[test]
    fn deletion_takes_only_owned_records() {
        let r = [
            rec("r1", RecordKind::A, "2.2.2.2", Some(OWNER)),
            rec("r2", RecordKind::AAAA, "2001:4860::5", None),
        ];
        let a = deletions(
            &desired(&[RecordKind::A, RecordKind::AAAA], false, false),
            &r,
        );
        assert_eq!(
            a,
            vec![Action::Delete {
                id: "r1".into(),
                kind: RecordKind::A,
                content: "2.2.2.2".into()
            }]
        );
    }
}
