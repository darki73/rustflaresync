//! Prometheus metrics and health endpoints.

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

use crate::app::CycleReport;
use crate::domain::address::Consensus;
use crate::ports::Telemetry;

type Labels = Vec<(String, String)>;

pub struct Metrics {
    registry: Registry,
    leader: Gauge,
    cycles: Family<Labels, Counter>,
    changes: Counter,
    last_success: Gauge<f64, AtomicU64>,
    address: Family<Labels, Gauge>,
    address_labels: Mutex<HashMap<String, Labels>>,
    skipped: Gauge,
    failures: Gauge,
}

impl Metrics {
    pub fn new() -> Self {
        let mut registry = Registry::with_prefix("rustflaresync");
        let leader = Gauge::default();
        let cycles = Family::<Labels, Counter>::default();
        let changes = Counter::default();
        let last_success = Gauge::<f64, AtomicU64>::default();
        let address = Family::<Labels, Gauge>::default();
        let skipped = Gauge::default();
        let failures = Gauge::default();
        let info = Family::<Labels, Gauge>::default();
        info.get_or_create(&vec![("version".into(), env!("CARGO_PKG_VERSION").into())])
            .set(1);
        registry.register(
            "leader",
            "1 while this instance holds the lease and may write",
            leader.clone(),
        );
        registry.register(
            "cycles",
            "Synchronisation cycles run by the leader, by result",
            cycles.clone(),
        );
        registry.register(
            "changes_applied",
            "Record changes written to the DNS provider",
            changes.clone(),
        );
        registry.register(
            "last_success_timestamp_seconds",
            "When a cycle last finished without failures",
            last_success.clone(),
        );
        registry.register(
            "address_agreed",
            "1 when the sources agree on an address for the family (address label)",
            address.clone(),
        );
        registry.register(
            "records_skipped",
            "Records skipped in the last cycle (address unknown, missing, ambiguous)",
            skipped.clone(),
        );
        registry.register(
            "cycle_failures",
            "Failures in the last cycle",
            failures.clone(),
        );
        registry.register("build_info", "Version of this build", info);
        Self {
            registry,
            leader,
            cycles,
            changes,
            last_success,
            address,
            address_labels: Mutex::new(HashMap::new()),
            skipped,
            failures,
        }
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        let _ = encode(&mut out, &self.registry);
        out
    }

    fn set_address(&self, family: &str, c: &Consensus) {
        let (addr, agreed) = match c {
            Consensus::Agreed(ip) => (ip.to_string(), 1),
            _ => (String::new(), 0),
        };
        let labels: Labels = vec![("family".into(), family.into()), ("address".into(), addr)];
        let mut last = self
            .address_labels
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(previous) = last.insert(family.to_string(), labels.clone()) {
            if previous != labels {
                self.address.remove(&previous);
            }
        }
        self.address.get_or_create(&labels).set(agreed);
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Telemetry for Metrics {
    fn observe(&self, r: &CycleReport) {
        let result = if r.ok() { "ok" } else { "failed" };
        self.cycles
            .get_or_create(&vec![("result".into(), result.into())])
            .inc();
        self.changes.inc_by(r.applied as u64);
        self.skipped.set(r.plan.skipped.len() as i64);
        self.failures.set(r.failures.len() as i64);
        self.set_address("ipv4", &r.v4);
        self.set_address("ipv6", &r.v6);
        if r.ok() {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            self.last_success.set(now);
        }
    }

    fn leadership(&self, leader: bool) {
        self.leader.set(i64::from(leader));
    }
}

pub fn router(metrics: Arc<Metrics>) -> Router {
    Router::new()
        .route(
            "/metrics",
            get(move || {
                let m = metrics.clone();
                async move {
                    (
                        [(
                            header::CONTENT_TYPE,
                            "application/openmetrics-text; version=1.0.0; charset=utf-8",
                        )],
                        m.render(),
                    )
                }
            }),
        )
        .route(
            "/healthz",
            get(|| async { (StatusCode::OK, "ok").into_response() }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::plan::Plan;

    #[test]
    fn report_is_rendered() {
        let m = Metrics::new();
        m.leadership(true);
        m.observe(&CycleReport {
            v4: Consensus::Agreed("203.0.113.7".parse().unwrap()),
            v6: Consensus::Unknown {
                answered: 0,
                required: 2,
            },
            plan: Plan::default(),
            applied: 2,
            failures: vec![],
            dry_run: false,
        });
        let text = m.render();
        assert!(text.contains("rustflaresync_leader 1"), "{text}");
        assert!(
            text.contains("rustflaresync_changes_applied_total 2"),
            "{text}"
        );
        assert!(
            text.contains(r#"rustflaresync_address_agreed{family="ipv4",address="203.0.113.7"} 1"#),
            "{text}"
        );
        assert!(
            text.contains(r#"rustflaresync_cycles_total{result="ok"} 1"#),
            "{text}"
        );
    }
}
