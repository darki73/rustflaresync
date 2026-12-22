//! The use case: one synchronisation cycle.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

use crate::domain::address::{Consensus, consensus};
use crate::domain::plan::{Change, Observed, Plan, plan};
use crate::domain::record::ManagedRecord;
use crate::ports::{AddressSource, DnsProvider};

#[derive(Debug, Clone)]
pub struct Settings {
    pub records: Vec<ManagedRecord>,
    pub min_agree: usize,
    pub create_missing: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone)]
pub struct CycleReport {
    pub v4: Consensus,
    pub v6: Consensus,
    pub plan: Plan,
    pub applied: usize,
    pub failures: Vec<String>,
    pub dry_run: bool,
}

impl CycleReport {
    pub fn ok(&self) -> bool {
        self.failures.is_empty()
    }
}

pub struct Syncer<S, P> {
    settings: Settings,
    ipv4: Vec<S>,
    ipv6: Vec<S>,
    provider: P,
}

impl<S: AddressSource, P: DnsProvider> Syncer<S, P> {
    pub fn new(settings: Settings, ipv4: Vec<S>, ipv6: Vec<S>, provider: P) -> Self {
        Self {
            settings,
            ipv4,
            ipv6,
            provider,
        }
    }

    async fn observe(sources: &[S], failures: &mut Vec<String>) -> Vec<Option<IpAddr>> {
        let mut out = Vec::with_capacity(sources.len());
        for s in sources {
            match s.fetch().await {
                Ok(ip) => out.push(Some(ip)),
                Err(e) => {
                    tracing::debug!(source = s.name(), error = %e, "address source failed");
                    failures.push(format!("source {}: {e}", s.name()));
                    out.push(None);
                }
            }
        }
        out
    }

    fn agreed(c: &Consensus) -> Option<IpAddr> {
        match c {
            Consensus::Agreed(ip) => Some(*ip),
            _ => None,
        }
    }

    pub async fn cycle(&self) -> CycleReport {
        let mut source_failures = Vec::new();
        let v4 = consensus(
            &Self::observe(&self.ipv4, &mut source_failures).await,
            self.settings.min_agree,
        );
        let v6 = if self.ipv6.is_empty() {
            Consensus::Unknown {
                answered: 0,
                required: self.settings.min_agree,
            }
        } else {
            consensus(
                &Self::observe(&self.ipv6, &mut source_failures).await,
                self.settings.min_agree,
            )
        };
        let mut failures = Vec::new();
        let mut zone_ids: HashMap<String, String> = HashMap::new();
        let mut failed_zones: HashSet<String> = HashSet::new();
        let mut observed = Vec::new();
        for m in &self.settings.records {
            if failed_zones.contains(&m.zone) {
                continue;
            }
            let zid = match zone_ids.get(&m.zone) {
                Some(z) => z.clone(),
                None => match self.provider.zone_id(&m.zone).await {
                    Ok(z) => {
                        zone_ids.insert(m.zone.clone(), z.clone());
                        z
                    }
                    Err(e) => {
                        failures.push(format!("zone {}: {e}", m.zone));
                        failed_zones.insert(m.zone.clone());
                        continue;
                    }
                },
            };
            match self.provider.records(&zid, &m.name).await {
                Ok(remote) => observed.push(Observed {
                    managed: m.clone(),
                    remote,
                }),
                Err(e) => failures.push(format!("records {} {}: {e}", m.name, m.kind)),
            }
        }
        let planned = plan(
            &observed,
            Self::agreed(&v4),
            Self::agreed(&v6),
            self.settings.create_missing,
        );
        let mut applied = 0;
        if !self.settings.dry_run {
            for change in &planned.changes {
                let result = match change {
                    Change::Update { zone, id, to, .. } => {
                        self.provider.update(&zone_ids[zone], id, to).await
                    }
                    Change::Create {
                        zone,
                        name,
                        kind,
                        content,
                        proxied,
                        ttl,
                    } => {
                        self.provider
                            .create(&zone_ids[zone], name, *kind, content, *proxied, *ttl)
                            .await
                    }
                };
                match result {
                    Ok(()) => applied += 1,
                    Err(e) => failures.push(format!("{change:?}: {e}")),
                }
            }
        }
        // A single failing address source is expected noise; it only counts when no address could be agreed on.
        if Self::agreed(&v4).is_none() {
            failures.extend(source_failures.into_iter().filter(|f| !f.is_empty()));
        }
        CycleReport {
            v4,
            v6,
            plan: planned,
            applied,
            failures,
            dry_run: self.settings.dry_run,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::domain::record::{RecordKind, RemoteRecord};
    use crate::ports::PortError;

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
        ) -> Result<(), PortError> {
            self.writes
                .lock()
                .unwrap()
                .push(format!("update {zone_id} {record_id} {content}"));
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
        ) -> Result<(), PortError> {
            self.writes.lock().unwrap().push(format!(
                "create {zone_id} {name} {kind} {content} {proxied} {ttl}"
            ));
            Ok(())
        }
    }

    fn settings(dry_run: bool) -> Settings {
        Settings {
            records: vec![ManagedRecord {
                zone: "example.com".into(),
                name: "example.com".into(),
                kind: RecordKind::A,
            }],
            min_agree: 2,
            create_missing: false,
            dry_run,
        }
    }

    fn provider_with(content: &str) -> FakeProvider {
        let p = FakeProvider::default();
        p.records.lock().unwrap().push(RemoteRecord {
            id: "r1".into(),
            name: "example.com".into(),
            kind: RecordKind::A,
            content: content.into(),
            proxied: true,
            ttl: 1,
        });
        p
    }

    #[tokio::test]
    async fn agreed_change_is_written() {
        let s = Syncer::new(
            settings(false),
            vec![
                FixedSource("a", Some("2.2.2.2")),
                FixedSource("b", Some("2.2.2.2")),
                FixedSource("c", None),
            ],
            vec![],
            provider_with("1.1.1.1"),
        );
        let r = s.cycle().await;
        assert_eq!(r.applied, 1);
        assert!(r.ok(), "{:?}", r.failures);
        assert_eq!(
            *s.provider.writes.lock().unwrap(),
            vec!["update id-example.com r1 2.2.2.2".to_string()]
        );
    }

    #[tokio::test]
    async fn disputed_address_writes_nothing() {
        let s = Syncer::new(
            settings(false),
            vec![
                FixedSource("a", Some("2.2.2.2")),
                FixedSource("b", Some("3.3.3.3")),
            ],
            vec![],
            provider_with("1.1.1.1"),
        );
        let r = s.cycle().await;
        assert_eq!(r.applied, 0);
        assert!(s.provider.writes.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn dry_run_plans_but_does_not_write() {
        let s = Syncer::new(
            settings(true),
            vec![
                FixedSource("a", Some("2.2.2.2")),
                FixedSource("b", Some("2.2.2.2")),
            ],
            vec![],
            provider_with("1.1.1.1"),
        );
        let r = s.cycle().await;
        assert_eq!(r.plan.changes.len(), 1);
        assert_eq!(r.applied, 0);
        assert!(s.provider.writes.lock().unwrap().is_empty());
    }
}
