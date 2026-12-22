//! Use cases: observing the public address and reconciling one desired record.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Instant;

use crate::domain::address::{Consensus, consensus};
use crate::domain::reconcile::{Action, Decision, decide, deletions};
use crate::domain::record::{DesiredRecord, ownership_marker};
use crate::ports::{AddressSource, DnsProvider, PortError};

/// The agreed public addresses per family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addresses {
    pub v4: Consensus,
    pub v6: Consensus,
}

impl Addresses {
    pub fn unknown() -> Self {
        let u = Consensus::Unknown {
            answered: 0,
            required: 1,
        };
        Self {
            v4: u.clone(),
            v6: u,
        }
    }
}

/// What one address source said in one observation.
#[derive(Debug, Clone)]
pub struct SourceResult {
    pub name: String,
    pub family: &'static str,
    pub result: Result<IpAddr, String>,
    pub seconds: f64,
}

/// Asks every source and decides per family. IPv6 is only asked when `ipv6` sources are given.
pub async fn observe<S: AddressSource>(
    ipv4: &[S],
    ipv6: &[S],
    min_agree: usize,
) -> (Addresses, Vec<SourceResult>) {
    let mut results = Vec::new();
    let mut ask = async |sources: &[S], family: &'static str| -> Vec<Option<IpAddr>> {
        let mut seen = Vec::with_capacity(sources.len());
        for s in sources {
            let started = Instant::now();
            let r = s.fetch().await;
            seen.push(r.as_ref().ok().copied());
            results.push(SourceResult {
                name: s.name().to_string(),
                family,
                result: r.map_err(|e| e.0),
                seconds: started.elapsed().as_secs_f64(),
            });
        }
        seen
    };
    let v4 = consensus(&ask(ipv4, "ipv4").await, min_agree);
    let v6 = if ipv6.is_empty() {
        Consensus::Unknown {
            answered: 0,
            required: min_agree,
        }
    } else {
        consensus(&ask(ipv6, "ipv6").await, min_agree)
    };
    (Addresses { v4, v6 }, results)
}

/// The result of reconciling one desired record.
#[derive(Debug, Clone, Default)]
pub struct RecordOutcome {
    pub decision: Decision,
    /// Actions written to the provider (empty in dry-run).
    pub applied: Vec<Action>,
    pub failures: Vec<String>,
    pub dry_run: bool,
}

impl RecordOutcome {
    pub fn ready(&self) -> bool {
        self.failures.is_empty() && !self.decision.states.iter().any(|(_, s)| s.is_problem())
    }
}

/// Reconciles desired records against the provider; caches zone ids.
pub struct Reconciler<P> {
    provider: P,
    dry_run: bool,
    zones: Mutex<HashMap<String, String>>,
}

impl<P: DnsProvider> Reconciler<P> {
    pub fn new(provider: P, dry_run: bool) -> Self {
        Self {
            provider,
            dry_run,
            zones: Mutex::new(HashMap::new()),
        }
    }

    pub fn provider(&self) -> &P {
        &self.provider
    }

    async fn zone_id(&self, zone: &str) -> Result<String, PortError> {
        if let Some(z) = self
            .zones
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(zone)
        {
            return Ok(z.clone());
        }
        let id = self.provider.zone_id(zone).await?;
        self.zones
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(zone.to_string(), id.clone());
        Ok(id)
    }

    pub async fn reconcile(&self, d: &DesiredRecord, addresses: &Addresses) -> RecordOutcome {
        let mut out = RecordOutcome {
            dry_run: self.dry_run,
            ..Default::default()
        };
        let zone_id = match self.zone_id(&d.zone).await {
            Ok(z) => z,
            Err(e) => {
                out.failures.push(format!("zone {}: {e}", d.zone));
                return out;
            }
        };
        let remote = match self.provider.records(&zone_id, &d.name).await {
            Ok(r) => r,
            Err(e) => {
                out.failures.push(format!("reading {}: {e}", d.name));
                return out;
            }
        };
        out.decision = decide(d, &remote, addresses.v4.agreed(), addresses.v6.agreed());
        if self.dry_run {
            return out;
        }
        let marker = ownership_marker(&d.owner);
        for action in &out.decision.actions {
            let r = match action {
                Action::Update {
                    id, to, set_marker, ..
                } => {
                    self.provider
                        .update(&zone_id, id, to, set_marker.then_some(marker.as_str()))
                        .await
                }
                Action::Create {
                    kind,
                    content,
                    proxied,
                    ttl,
                } => {
                    self.provider
                        .create(&zone_id, &d.name, *kind, content, *proxied, *ttl, &marker)
                        .await
                }
                Action::Delete { id, .. } => self.provider.delete(&zone_id, id).await,
            };
            match r {
                Ok(()) => out.applied.push(action.clone()),
                Err(e) => out.failures.push(format!("{action:?}: {e}")),
            }
        }
        out
    }

    /// Deletes the records this desired record owns (deletion policy Delete). Returns the deleted actions.
    pub async fn delete(&self, d: &DesiredRecord) -> Result<Vec<Action>, PortError> {
        let zone_id = self.zone_id(&d.zone).await?;
        let remote = self.provider.records(&zone_id, &d.name).await?;
        let actions = deletions(d, &remote);
        if !self.dry_run {
            for a in &actions {
                if let Action::Delete { id, .. } = a {
                    self.provider.delete(&zone_id, id).await?;
                }
            }
        }
        Ok(actions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::reconcile::KindState;
    use crate::domain::record::{RecordKind, RemoteRecord};
    use crate::ports::TokenStatus;

    struct FixedSource(&'static str, Option<&'static str>);

    impl AddressSource for FixedSource {
        fn name(&self) -> &str {
            self.0
        }
        async fn fetch(&self) -> Result<IpAddr, PortError> {
            self.1
                .map(|s| s.parse().unwrap())
                .ok_or_else(|| PortError::new("down"))
        }
    }

    #[derive(Default)]
    struct FakeProvider {
        records: Mutex<Vec<RemoteRecord>>,
        writes: Mutex<Vec<String>>,
    }

    impl DnsProvider for FakeProvider {
        async fn zone_id(&self, zone: &str) -> Result<String, PortError> {
            Ok(format!("id-{zone}"))
        }
        async fn records(
            &self,
            _zone_id: &str,
            name: &str,
        ) -> Result<Vec<RemoteRecord>, PortError> {
            Ok(self
                .records
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.name == name)
                .cloned()
                .collect())
        }
        async fn update(
            &self,
            zone_id: &str,
            record_id: &str,
            content: &str,
            comment: Option<&str>,
        ) -> Result<(), PortError> {
            self.writes.lock().unwrap().push(format!(
                "update {zone_id} {record_id} {content} {comment:?}"
            ));
            Ok(())
        }
        async fn create(
            &self,
            zone_id: &str,
            name: &str,
            kind: RecordKind,
            content: &str,
            proxied: bool,
            ttl: u32,
            comment: &str,
        ) -> Result<(), PortError> {
            self.writes.lock().unwrap().push(format!(
                "create {zone_id} {name} {kind} {content} {proxied} {ttl} {comment}"
            ));
            Ok(())
        }
        async fn delete(&self, zone_id: &str, record_id: &str) -> Result<(), PortError> {
            self.writes
                .lock()
                .unwrap()
                .push(format!("delete {zone_id} {record_id}"));
            Ok(())
        }
        async fn verify_token(&self) -> Result<TokenStatus, PortError> {
            Ok(TokenStatus {
                active: true,
                expires_on: None,
            })
        }
    }

    fn desired(adopt: bool) -> DesiredRecord {
        DesiredRecord {
            owner: "ns/rec".into(),
            zone: "example.com".into(),
            name: "example.com".into(),
            kinds: vec![RecordKind::A],
            create_if_missing: false,
            adopt,
        }
    }

    fn provider_with(content: &str, owner: Option<&str>) -> FakeProvider {
        let p = FakeProvider::default();
        p.records.lock().unwrap().push(RemoteRecord {
            id: "r1".into(),
            name: "example.com".into(),
            kind: RecordKind::A,
            content: content.into(),
            proxied: true,
            ttl: 1,
            comment: owner.map(ownership_marker),
        });
        p
    }

    fn agreed(ip: &str) -> Addresses {
        Addresses {
            v4: Consensus::Agreed(ip.parse().unwrap()),
            v6: Consensus::Unknown {
                answered: 0,
                required: 2,
            },
        }
    }

    #[tokio::test]
    async fn sources_are_observed_per_family() {
        let (a, results) = observe(
            &[
                FixedSource("a", Some("2.2.2.2")),
                FixedSource("b", Some("2.2.2.2")),
                FixedSource("c", None),
            ],
            &[],
            2,
        )
        .await;
        assert_eq!(a.v4, Consensus::Agreed("2.2.2.2".parse().unwrap()));
        assert_eq!(results.len(), 3);
        assert!(results[2].result.is_err());
    }

    #[tokio::test]
    async fn owned_record_is_written() {
        let r = Reconciler::new(provider_with("1.1.1.1", Some("ns/rec")), false);
        let o = r.reconcile(&desired(false), &agreed("2.2.2.2")).await;
        assert!(o.ready(), "{o:?}");
        assert_eq!(
            *r.provider.writes.lock().unwrap(),
            vec!["update id-example.com r1 2.2.2.2 None".to_string()]
        );
    }

    #[tokio::test]
    async fn adoption_writes_the_marker() {
        let r = Reconciler::new(provider_with("2.2.2.2", None), false);
        let o = r.reconcile(&desired(true), &agreed("2.2.2.2")).await;
        assert!(matches!(o.decision.states[0].1, KindState::Adopted { .. }));
        assert_eq!(
            *r.provider.writes.lock().unwrap(),
            vec![
                r#"update id-example.com r1 2.2.2.2 Some("managed-by: rustflaresync ns/rec")"#
                    .to_string()
            ]
        );
    }

    #[tokio::test]
    async fn not_owned_is_not_ready_and_not_written() {
        let r = Reconciler::new(provider_with("1.1.1.1", None), false);
        let o = r.reconcile(&desired(false), &agreed("2.2.2.2")).await;
        assert!(!o.ready());
        assert!(r.provider.writes.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn dry_run_decides_but_does_not_write() {
        let r = Reconciler::new(provider_with("1.1.1.1", Some("ns/rec")), true);
        let o = r.reconcile(&desired(false), &agreed("2.2.2.2")).await;
        assert_eq!(o.decision.actions.len(), 1);
        assert!(o.applied.is_empty());
        assert!(r.provider.writes.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn delete_takes_only_owned_records() {
        let r = Reconciler::new(provider_with("2.2.2.2", Some("ns/rec")), false);
        let a = r.delete(&desired(false)).await.unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(
            *r.provider.writes.lock().unwrap(),
            vec!["delete id-example.com r1".to_string()]
        );
    }
}
