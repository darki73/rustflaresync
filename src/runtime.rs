//! Long-running loops around the use cases: address watching, token checks, leadership, and the standalone loop.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use futures::Stream;
use tokio::sync::watch;

use crate::app::{Addresses, Reconciler, observe};
use crate::domain::record::DesiredRecord;
use crate::ports::{AddressSource, DnsProvider, Leadership, Telemetry, TokenStatus};

/// A stream that yields once per change of `rx` (used to reconcile everything after an address change).
pub fn changes<T: Clone + Send + Sync + 'static>(
    rx: watch::Receiver<T>,
) -> impl Stream<Item = ()> + Send + 'static {
    futures::stream::unfold(rx, |mut rx| async move {
        rx.changed().await.ok()?;
        Some(((), rx))
    })
}

async fn sleep_or_shutdown(d: Duration, shutdown: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(d) => false,
        _ = shutdown.changed() => true,
    }
}

/// Asks the address sources every `every` and publishes the result. `trigger` is bumped when an agreed address
/// changes, so every record is reconciled at once.
#[allow(clippy::too_many_arguments)]
pub async fn watch_addresses<S: AddressSource, T: Telemetry>(
    ipv4: Vec<S>,
    ipv6: Vec<S>,
    min_agree: usize,
    every: Duration,
    tx: watch::Sender<Addresses>,
    trigger: watch::Sender<u64>,
    telemetry: Arc<T>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut first = true;
    loop {
        let (a, results) = observe(&ipv4, &ipv6, min_agree).await;
        telemetry.addresses(&a, &results);
        let changed = {
            let prev = tx.borrow();
            prev.v4.agreed() != a.v4.agreed() || prev.v6.agreed() != a.v6.agreed()
        };
        if changed || first {
            tracing::info!(ipv4 = ?a.v4, ipv6 = ?a.v6, "public address");
        }
        for r in results.iter().filter(|r| r.result.is_err()) {
            tracing::debug!(source = %r.name, error = ?r.result, "address source failed");
        }
        tx.send_replace(a);
        if changed || first {
            trigger.send_modify(|n| *n += 1);
        }
        first = false;
        if sleep_or_shutdown(every, &mut shutdown).await {
            return;
        }
    }
}

/// Verifies the provider token now and every `every`; the last result stays when a check cannot be made.
pub async fn watch_token<P: DnsProvider, T: Telemetry>(
    reconciler: Arc<Reconciler<P>>,
    every: Duration,
    state: Arc<RwLock<Option<TokenStatus>>>,
    telemetry: Arc<T>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        let verified = match reconciler.provider().verify_token().await {
            Ok(s) => {
                if !s.active {
                    tracing::warn!("the Cloudflare API token is not active");
                }
                tracing::info!(active = s.active, expires_on = ?s.expires_on, "token verified");
                telemetry.token(Some(&s));
                *state.write().unwrap_or_else(|e| e.into_inner()) = Some(s);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "token could not be verified; retrying in a minute");
                false
            }
        };
        // A failed check (provider unreachable) is retried soon instead of after the full interval.
        let wait = if verified {
            every
        } else {
            Duration::from_secs(60).min(every)
        };
        if sleep_or_shutdown(wait, &mut shutdown).await {
            return;
        }
    }
}

/// Reports leadership and bumps `trigger` when this instance becomes the leader.
pub async fn watch_leadership<L: Leadership, T: Telemetry>(
    leader: L,
    telemetry: Arc<T>,
    trigger: watch::Sender<u64>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut was = false;
    loop {
        let now = leader.is_leader();
        telemetry.leadership(now);
        if now && !was {
            trigger.send_modify(|n| *n += 1);
        }
        was = now;
        if sleep_or_shutdown(Duration::from_secs(1), &mut shutdown).await {
            return;
        }
    }
}

/// Standalone mode: reconcile the configured records on every trigger and every `interval` while leading.
#[allow(clippy::too_many_arguments)]
pub async fn standalone<P: DnsProvider, L: Leadership, T: Telemetry>(
    reconciler: Arc<Reconciler<P>>,
    records: Vec<DesiredRecord>,
    addresses: watch::Receiver<Addresses>,
    mut trigger: watch::Receiver<u64>,
    interval: Duration,
    leader: L,
    telemetry: Arc<T>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        if leader.is_leader() {
            let a = addresses.borrow().clone();
            for d in &records {
                let o = reconciler.reconcile(d, &a).await;
                for c in &o.applied {
                    tracing::info!(record = %d.owner, change = ?c, "record changed");
                }
                if !o.ready() {
                    tracing::warn!(record = %d.owner, states = ?o.decision.states, failures = ?o.failures, "record not ready");
                }
                if o.dry_run && !o.decision.actions.is_empty() {
                    tracing::info!(record = %d.owner, planned = ?o.decision.actions, "dry run");
                }
                telemetry.record(&d.owner, &o);
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = trigger.changed() => {}
            _ = shutdown.changed() => return,
        }
    }
}
