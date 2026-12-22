//! Prometheus metrics, health and readiness endpoints.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{StatusCode, header};
use axum::routing::get;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

use crate::app::{Addresses, RecordOutcome, SourceResult};
use crate::domain::address::Consensus;
use crate::ports::{Telemetry, TokenStatus};

type Labels = Vec<(String, String)>;

fn l(pairs: &[(&str, &str)]) -> Labels {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

pub struct Metrics {
    registry: Registry,
    ready: AtomicBool,
    blocked: Mutex<Option<String>>,
    permissions_ok: Gauge,
    leader: Gauge,
    address: Family<Labels, Gauge>,
    address_labels: Mutex<HashMap<String, Labels>>,
    source_ok: Family<Labels, Counter>,
    source_failed: Family<Labels, Counter>,
    source_seconds: Family<Labels, Gauge<f64, AtomicU64>>,
    record_ready: Family<Labels, Gauge>,
    record_changes: Family<Labels, Counter>,
    record_last_sync: Family<Labels, Gauge<f64, AtomicU64>>,
    token_valid: Gauge,
    token_expiry: Gauge<f64, AtomicU64>,
}

impl Metrics {
    pub fn new() -> Self {
        let mut registry = Registry::with_prefix("rustflaresync");
        let m = Self {
            registry: Registry::default(),
            ready: AtomicBool::new(false),
            blocked: Mutex::new(None),
            permissions_ok: Gauge::default(),
            leader: Gauge::default(),
            address: Family::default(),
            address_labels: Mutex::new(HashMap::new()),
            source_ok: Family::default(),
            source_failed: Family::default(),
            source_seconds: Family::default(),
            record_ready: Family::default(),
            record_changes: Family::default(),
            record_last_sync: Family::default(),
            token_valid: Gauge::default(),
            token_expiry: Gauge::default(),
        };
        let info = Family::<Labels, Gauge>::default();
        info.get_or_create(&l(&[("version", env!("CARGO_PKG_VERSION"))]))
            .set(1);
        registry.register("build_info", "Version of this build", info);
        registry.register(
            "leader",
            "1 while this instance holds the lease and may write",
            m.leader.clone(),
        );
        registry.register(
            "permissions_ok",
            "1 when the operator may manage DynamicRecords in the watched namespace (0 = RBAC grant missing)",
            m.permissions_ok.clone(),
        );
        registry.register(
            "address",
            "Agreed public address per family: 1 = agreed and public; state label: agreed, not_public, unknown, disputed",
            m.address.clone(),
        );
        registry.register(
            "source_answers",
            "Successful answers per address source",
            m.source_ok.clone(),
        );
        registry.register(
            "source_failures",
            "Failed requests per address source",
            m.source_failed.clone(),
        );
        registry.register(
            "source_duration_seconds",
            "Duration of the last request per address source",
            m.source_seconds.clone(),
        );
        registry.register(
            "record_ready",
            "1 when the record is in sync and owned",
            m.record_ready.clone(),
        );
        registry.register(
            "record_changes",
            "Changes written per record",
            m.record_changes.clone(),
        );
        registry.register(
            "record_last_sync_timestamp_seconds",
            "Last reconcile without failures per record",
            m.record_last_sync.clone(),
        );
        registry.register(
            "token_valid",
            "1 when the Cloudflare token verified as active",
            m.token_valid.clone(),
        );
        registry.register(
            "token_expiry_timestamp_seconds",
            "Expiry of the Cloudflare token (absent = no expiry)",
            m.token_expiry.clone(),
        );
        Self { registry, ..m }
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        let _ = encode(&mut out, &self.registry);
        out
    }

    pub fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::SeqCst);
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
            && self
                .blocked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
    }

    /// Why the operator cannot work (`None` = nothing blocks it). Shown by /readyz.
    pub fn set_blocked(&self, reason: Option<String>) {
        self.permissions_ok.set(i64::from(reason.is_none()));
        *self.blocked.lock().unwrap_or_else(|e| e.into_inner()) = reason;
    }

    pub fn not_ready_reason(&self) -> String {
        self.blocked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| "starting".into())
    }

    fn set_address(&self, family: &str, c: &Consensus) {
        let (state, addr, value) = match c {
            Consensus::Agreed(ip) => ("agreed", ip.to_string(), 1),
            Consensus::NotPublic(ip, _) => ("not_public", ip.to_string(), 0),
            Consensus::Unknown { .. } => ("unknown", String::new(), 0),
            Consensus::Disputed(_) => ("disputed", String::new(), 0),
        };
        let labels = l(&[("family", family), ("state", state), ("address", &addr)]);
        let mut last = self
            .address_labels
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(previous) = last.insert(family.to_string(), labels.clone())
            && previous != labels
        {
            self.address.remove(&previous);
        }
        self.address.get_or_create(&labels).set(value);
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

impl Telemetry for Metrics {
    fn leadership(&self, leader: bool) {
        self.leader.set(i64::from(leader));
    }

    fn addresses(&self, a: &Addresses, sources: &[SourceResult]) {
        self.set_address("ipv4", &a.v4);
        self.set_address("ipv6", &a.v6);
        for s in sources {
            let labels = l(&[("source", &s.name), ("family", s.family)]);
            match &s.result {
                Ok(_) => self.source_ok.get_or_create(&labels).inc(),
                Err(_) => self.source_failed.get_or_create(&labels).inc(),
            };
            self.source_seconds.get_or_create(&labels).set(s.seconds);
        }
    }

    fn record(&self, key: &str, o: &RecordOutcome) {
        let labels = l(&[("record", key)]);
        self.record_ready
            .get_or_create(&labels)
            .set(i64::from(o.ready()));
        self.record_changes
            .get_or_create(&labels)
            .inc_by(o.applied.len() as u64);
        if o.failures.is_empty() {
            self.record_last_sync.get_or_create(&labels).set(now_secs());
        }
    }

    fn forget_record(&self, key: &str) {
        let labels = l(&[("record", key)]);
        self.record_ready.remove(&labels);
        self.record_changes.remove(&labels);
        self.record_last_sync.remove(&labels);
    }

    fn token(&self, status: Option<&TokenStatus>) {
        self.token_valid
            .set(i64::from(status.is_some_and(|s| s.active)));
        let expiry = status
            .and_then(|s| s.expires_on.as_deref())
            .and_then(|e| humantime::parse_rfc3339_weak(e).ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0.0, |d| d.as_secs_f64());
        self.token_expiry.set(expiry);
    }
}

pub fn router(metrics: Arc<Metrics>) -> Router {
    let m1 = metrics.clone();
    let m2 = metrics;
    Router::new()
        .route(
            "/metrics",
            get(move || {
                let m = m1.clone();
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
        .route("/healthz", get(|| async { (StatusCode::OK, "ok") }))
        .route(
            "/readyz",
            get(move || {
                let m = m2.clone();
                async move {
                    if m.is_ready() {
                        (StatusCode::OK, "ready".to_string())
                    } else {
                        (StatusCode::SERVICE_UNAVAILABLE, m.not_ready_reason())
                    }
                }
            }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::address::AddressClass;
    use crate::domain::reconcile::{Action, Decision};
    use crate::domain::record::RecordKind;

    #[test]
    fn telemetry_is_rendered() {
        let m = Metrics::new();
        m.leadership(true);
        let a = Addresses {
            v4: Consensus::Agreed("203.0.113.7".parse().unwrap()),
            v6: Consensus::NotPublic("fd00::1".parse().unwrap(), AddressClass::Private),
        };
        let src = [SourceResult {
            name: "https://a".into(),
            family: "ipv4",
            result: Ok("203.0.113.7".parse().unwrap()),
            seconds: 0.2,
        }];
        m.addresses(&a, &src);
        let o = RecordOutcome {
            decision: Decision::default(),
            applied: vec![Action::Create {
                kind: RecordKind::A,
                content: "203.0.113.7".into(),
                proxied: false,
                ttl: 1,
            }],
            failures: vec![],
            dry_run: false,
        };
        m.record("ns/rec", &o);
        m.token(Some(&TokenStatus {
            active: true,
            expires_on: Some("2027-06-01T00:00:00Z".into()),
        }));
        let t = m.render();
        for needle in [
            "rustflaresync_leader 1",
            r#"rustflaresync_address{family="ipv4",state="agreed",address="203.0.113.7"} 1"#,
            r#"rustflaresync_address{family="ipv6",state="not_public",address="fd00::1"} 0"#,
            r#"rustflaresync_source_answers_total{source="https://a",family="ipv4"} 1"#,
            r#"rustflaresync_record_ready{record="ns/rec"} 1"#,
            r#"rustflaresync_record_changes_total{record="ns/rec"} 1"#,
            "rustflaresync_token_valid 1",
        ] {
            assert!(t.contains(needle), "missing {needle} in\n{t}");
        }
    }
}
