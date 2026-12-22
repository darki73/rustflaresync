//! Leader election on a Kubernetes `coordination.k8s.io/v1` Lease.
//!
//! Writes use the Lease's `resourceVersion`, so when two candidates race only one write succeeds. On shutdown the
//! holder releases the Lease, letting another candidate take over without waiting for it to expire.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use k8s_openapi::api::coordination::v1::Lease;
use kube::Api;
use kube::api::PostParams;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::domain::leader::{LeaseAction, LeaseView, decide};
use crate::ports::Leadership;

#[derive(Clone)]
pub struct LeaderFlag(Arc<AtomicBool>);

impl LeaderFlag {
    pub fn new(initial: bool) -> Self {
        Self(Arc::new(AtomicBool::new(initial)))
    }
    fn set(&self, v: bool) -> bool {
        self.0.swap(v, Ordering::SeqCst)
    }
}

impl Leadership for LeaderFlag {
    fn is_leader(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

pub struct LeaseElector {
    api: Api<Lease>,
    name: String,
    identity: String,
    duration: Duration,
    renew: Duration,
    flag: LeaderFlag,
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn now_rfc3339() -> String {
    humantime::format_rfc3339_micros(SystemTime::now()).to_string()
}

fn parse_time(v: &Value) -> Option<f64> {
    let t = humantime::parse_rfc3339_weak(v.as_str()?).ok()?;
    Some(t.duration_since(UNIX_EPOCH).ok()?.as_secs_f64())
}

fn view_of(lease: &Value) -> LeaseView {
    let spec = &lease["spec"];
    LeaseView {
        holder: spec["holderIdentity"].as_str().map(str::to_string),
        renewed_at: parse_time(&spec["renewTime"]),
        duration_secs: spec["leaseDurationSeconds"].as_u64().unwrap_or(15),
    }
}

impl LeaseElector {
    pub fn new(
        client: kube::Client,
        namespace: &str,
        name: &str,
        identity: String,
        duration: Duration,
        renew: Duration,
    ) -> Self {
        Self {
            api: Api::namespaced(client, namespace),
            name: name.to_string(),
            identity,
            duration,
            renew,
            flag: LeaderFlag::new(false),
        }
    }

    pub fn flag(&self) -> LeaderFlag {
        self.flag.clone()
    }

    fn spec(&self, transitions: u64, acquired: &str) -> Value {
        json!({
            "holderIdentity": self.identity,
            "leaseDurationSeconds": self.duration.as_secs(),
            "acquireTime": acquired,
            "renewTime": now_rfc3339(),
            "leaseTransitions": transitions,
        })
    }

    async fn step(&self) -> Result<bool, kube::Error> {
        let current = self.api.get_opt(&self.name).await?;
        let current = current.map(|l| serde_json::to_value(l).unwrap_or(Value::Null));
        let action = decide(
            current.as_ref().map(view_of).as_ref(),
            &self.identity,
            now_secs(),
        );
        let lease_from =
            |v: Value| serde_json::from_value::<Lease>(v).map_err(kube::Error::SerdeError);
        match action {
            LeaseAction::Create => {
                let obj = json!({
                    "apiVersion": "coordination.k8s.io/v1", "kind": "Lease",
                    "metadata": {"name": self.name},
                    "spec": self.spec(0, &now_rfc3339()),
                });
                self.api
                    .create(&PostParams::default(), &lease_from(obj)?)
                    .await?;
                Ok(true)
            }
            LeaseAction::Renew | LeaseAction::TakeOver { .. } => {
                let mut obj = current.unwrap_or(Value::Null);
                let spec = &obj["spec"];
                let transitions = spec["leaseTransitions"].as_u64().unwrap_or(0);
                let (transitions, acquired) = if matches!(action, LeaseAction::Renew) {
                    (
                        transitions,
                        spec["acquireTime"]
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(now_rfc3339),
                    )
                } else {
                    (transitions + 1, now_rfc3339())
                };
                obj["spec"] = self.spec(transitions, &acquired);
                self.api
                    .replace(&self.name, &PostParams::default(), &lease_from(obj)?)
                    .await?;
                Ok(true)
            }
            LeaseAction::Follow { .. } => Ok(false),
        }
    }

    /// Clears the holder if this instance still holds the Lease.
    async fn release(&self) {
        let Ok(Some(lease)) = self.api.get_opt(&self.name).await else {
            return;
        };
        let mut obj = serde_json::to_value(lease).unwrap_or(Value::Null);
        if obj["spec"]["holderIdentity"].as_str() != Some(self.identity.as_str()) {
            return;
        }
        obj["spec"]["holderIdentity"] = Value::Null;
        obj["spec"]["renewTime"] = Value::Null;
        if let Ok(l) = serde_json::from_value::<Lease>(obj) {
            match self
                .api
                .replace(&self.name, &PostParams::default(), &l)
                .await
            {
                Ok(_) => tracing::info!(lease = %self.name, "leadership released"),
                Err(e) => {
                    tracing::warn!(lease = %self.name, error = %e, "could not release the lease")
                }
            }
        }
    }

    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        loop {
            let leading = match self.step().await {
                Ok(l) => l,
                Err(e) => {
                    tracing::warn!(lease = %self.name, error = %e, "lease update failed; not leading");
                    false
                }
            };
            if self.flag.set(leading) != leading {
                tracing::info!(identity = %self.identity, leading, "leadership changed");
            }
            tokio::select! {
                _ = tokio::time::sleep(self.renew) => {}
                _ = shutdown.changed() => break,
            }
        }
        self.flag.set(false);
        self.release().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_view_reads_kubernetes_fields() {
        let v = json!({"spec": {"holderIdentity": "pod-a", "renewTime": "2026-12-22T05:36:22.076454Z", "leaseDurationSeconds": 20}});
        let view = view_of(&v);
        assert_eq!(view.holder.as_deref(), Some("pod-a"));
        assert_eq!(view.duration_secs, 20);
        assert!((view.renewed_at.unwrap() - 1_797_917_782.076_454).abs() < 0.001);
    }

    #[test]
    fn empty_lease_view() {
        let view = view_of(&json!({"spec": {}}));
        assert_eq!(view.holder, None);
        assert_eq!(view.renewed_at, None);
    }
}
