//! The `DynamicRecord` controller: reconciles each object, writes its status and emits events.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::{Stream, StreamExt};
use kube::api::{Api, Patch, PatchParams};
use kube::runtime::controller::{Action as Requeue, Controller};
use kube::runtime::events::{Event, EventType, Recorder, Reporter};
use kube::runtime::finalizer::{Event as FinalizerEvent, finalizer};
use kube::runtime::reflector::Store;
use kube::runtime::watcher;
use kube::{Client, Resource, ResourceExt};
use serde_json::json;
use tokio::sync::watch;

use super::crd::{Condition, DeletionPolicy, DynamicRecord, DynamicRecordStatus, RecordTypeStatus};
use crate::adapters::lease::LeaderFlag;
use crate::adapters::metrics::Metrics;
use crate::app::{Addresses, Reconciler, RecordOutcome};
use crate::domain::address::Consensus;
use crate::domain::backoff;
use crate::domain::conflicts::{Claim, losers};
use crate::domain::reconcile::{Action, KindState};
use crate::ports::{DnsProvider, Leadership, Telemetry, TokenStatus};

pub const FINALIZER: &str = "rustflaresync.darki73.github.io/records";
const FIELD_MANAGER: &str = "rustflaresync";

fn patch_params() -> PatchParams {
    PatchParams {
        field_manager: Some(FIELD_MANAGER.into()),
        ..Default::default()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("kubernetes: {0}")]
    Kube(#[from] kube::Error),
    #[error("provider: {0}")]
    Provider(String),
    #[error("finalizer: {0}")]
    Finalizer(String),
}

pub struct Context<P> {
    pub client: Client,
    pub reconciler: Arc<Reconciler<P>>,
    pub addresses: watch::Receiver<Addresses>,
    pub leader: LeaderFlag,
    pub telemetry: Arc<Metrics>,
    pub token: Arc<RwLock<Option<TokenStatus>>>,
    pub store: Store<DynamicRecord>,
    pub recorder: Recorder,
    pub resync: Duration,
    pub retry_base: Duration,
    pub retry_max: Duration,
    attempts: Mutex<HashMap<String, u32>>,
}

impl<P> Context<P> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Client,
        reconciler: Arc<Reconciler<P>>,
        addresses: watch::Receiver<Addresses>,
        leader: LeaderFlag,
        telemetry: Arc<Metrics>,
        token: Arc<RwLock<Option<TokenStatus>>>,
        store: Store<DynamicRecord>,
        resync: Duration,
    ) -> Self {
        let reporter = Reporter {
            controller: "rustflaresync".into(),
            instance: std::env::var("POD_NAME").ok(),
        };
        let recorder = Recorder::new(client.clone(), reporter);
        Self {
            client,
            reconciler,
            addresses,
            leader,
            telemetry,
            token,
            store,
            recorder,
            resync,
            retry_base: Duration::from_secs(10),
            retry_max: Duration::from_secs(600),
            attempts: Mutex::new(HashMap::new()),
        }
    }

    fn retry_after(&self, key: &str) -> Duration {
        let mut a = self.attempts.lock().unwrap_or_else(|e| e.into_inner());
        let n = a.entry(key.to_string()).or_insert(0);
        let jitter = (SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
            % 1000) as f64
            / 1000.0;
        let d = backoff::delay(*n, self.retry_base, self.retry_max, jitter);
        *n = n.saturating_add(1);
        d
    }

    fn succeeded(&self, key: &str) {
        self.attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }
}

fn now_rfc3339() -> String {
    humantime::format_rfc3339_seconds(SystemTime::now()).to_string()
}

fn created_secs(obj: &DynamicRecord) -> i64 {
    serde_json::to_value(&obj.metadata.creation_timestamp)
        .ok()
        .and_then(|v| {
            v.as_str()
                .and_then(|s| humantime::parse_rfc3339_weak(s).ok())
        })
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(i64::MAX, |d| d.as_secs() as i64)
}

fn state_name(s: &KindState) -> &'static str {
    match s {
        KindState::InSync { .. } => "InSync",
        KindState::Changed { .. } => "Changed",
        KindState::Created { .. } => "Created",
        KindState::Adopted { .. } => "Adopted",
        KindState::AddressUnknown => "AddressUnknown",
        KindState::Missing => "Missing",
        KindState::Ambiguous { .. } => "Ambiguous",
        KindState::NotOwned { .. } => "NotOwned",
    }
}

fn state_detail(s: &KindState) -> (Option<String>, Option<String>) {
    match s {
        KindState::InSync { content } | KindState::Created { content } => {
            (Some(content.clone()), None)
        }
        KindState::Changed { from, to } | KindState::Adopted { from, to } => {
            (Some(to.clone()), Some(format!("was {from}")))
        }
        KindState::AddressUnknown => (
            None,
            Some("no agreed public address for this family".into()),
        ),
        KindState::Missing => (
            None,
            Some("record does not exist and createIfMissing is false".into()),
        ),
        KindState::Ambiguous { count } => (
            None,
            Some(format!(
                "{count} records of this type exist; none is changed"
            )),
        ),
        KindState::NotOwned { owner: Some(o) } => (None, Some(format!("record is managed by {o}"))),
        KindState::NotOwned { owner: None } => (
            None,
            Some(
                "record exists without an ownership marker; set adopt: true to take it over".into(),
            ),
        ),
    }
}

fn address_problem(a: &Addresses) -> Option<(String, String)> {
    match &a.v4 {
        Consensus::NotPublic(ip, class) => Some((
            "AddressNotPublic".into(),
            format!(
                "the sources agree on {ip} ({class:?}): not reachable from the internet, nothing is written"
            ),
        )),
        Consensus::Disputed(votes) => Some((
            "SourcesDisagree".into(),
            format!("address sources disagree: {votes:?}"),
        )),
        _ => None,
    }
}

/// The Ready condition's (status, reason, message) for an outcome.
pub fn readiness(o: &RecordOutcome, addresses: &Addresses) -> (bool, String, String) {
    if !o.failures.is_empty() {
        return (false, "ProviderError".into(), o.failures.join("; "));
    }
    if let Some((_, s)) = o.decision.states.iter().find(|(_, s)| s.is_problem()) {
        if matches!(s, KindState::AddressUnknown)
            && let Some((reason, msg)) = address_problem(addresses)
        {
            return (false, reason, msg);
        }
        let (_, msg) = state_detail(s);
        return (false, state_name(s).into(), msg.unwrap_or_default());
    }
    if o.dry_run && !o.decision.actions.is_empty() {
        return (
            true,
            "DryRun".into(),
            format!("would apply: {:?}", o.decision.actions),
        );
    }
    let reason = o
        .applied
        .iter()
        .map(|a| match a {
            Action::Update {
                set_marker: true, ..
            } => "Adopted",
            Action::Update { .. } => "Updated",
            Action::Create { .. } => "Created",
            Action::Delete { .. } => "Deleted",
        })
        .next()
        .unwrap_or("InSync");
    (
        true,
        reason.into(),
        "records match the public address".into(),
    )
}

fn build_status(
    obj: &DynamicRecord,
    o: &RecordOutcome,
    addresses: &Addresses,
    ready: (bool, String, String),
) -> DynamicRecordStatus {
    let prev = obj.status.clone().unwrap_or_default();
    let now = now_rfc3339();
    let (ok, reason, message) = ready;
    let status = if ok { "True" } else { "False" }.to_string();
    let prev_ready = prev.conditions.iter().find(|c| c.type_ == "Ready");
    let transition = match prev_ready {
        Some(c) if c.status == status => c.last_transition_time.clone(),
        _ => now.clone(),
    };
    let records: Vec<RecordTypeStatus> = o
        .decision
        .states
        .iter()
        .map(|(k, s)| {
            let (content, message) = state_detail(s);
            RecordTypeStatus {
                kind: *k,
                state: state_name(s).into(),
                content,
                message,
            }
        })
        .collect();
    let address = records
        .iter()
        .filter_map(|r| r.content.as_ref().map(|c| format!("{}={c}", r.kind)))
        .collect::<Vec<_>>()
        .join(" ");
    let _ = addresses;
    DynamicRecordStatus {
        observed_generation: obj.metadata.generation,
        conditions: vec![Condition {
            type_: "Ready".into(),
            status,
            reason,
            message,
            last_transition_time: transition,
            observed_generation: obj.metadata.generation,
        }],
        address: if address.is_empty() {
            prev.address
        } else {
            Some(address)
        },
        records,
        last_sync_time: if o.failures.is_empty() {
            Some(now.clone())
        } else {
            prev.last_sync_time
        },
        last_change_time: if o.applied.is_empty() {
            prev.last_change_time
        } else {
            Some(now)
        },
    }
}

async fn publish(
    ctx_recorder: &Recorder,
    obj: &DynamicRecord,
    type_: EventType,
    reason: &str,
    note: String,
) {
    let ev = Event {
        type_,
        reason: reason.into(),
        note: Some(note),
        action: "Reconcile".into(),
        secondary: None,
    };
    if let Err(e) = ctx_recorder.publish(&ev, &obj.object_ref(&())).await {
        tracing::debug!(error = %e, "event not published");
    }
}

async fn write_status<P>(
    ctx: &Context<P>,
    obj: &DynamicRecord,
    status: &DynamicRecordStatus,
) -> Result<(), Error> {
    let api: Api<DynamicRecord> =
        Api::namespaced(ctx.client.clone(), &obj.namespace().unwrap_or_default());
    api.patch_status(
        &obj.name_any(),
        &patch_params(),
        &Patch::Merge(json!({ "status": status })),
    )
    .await?;
    Ok(())
}

async fn apply<P: DnsProvider>(
    obj: Arc<DynamicRecord>,
    ctx: &Context<P>,
) -> Result<Requeue, Error> {
    let key = obj.key();
    let desired = obj.desired();
    let prev_reason = obj
        .status
        .as_ref()
        .and_then(|s| s.conditions.iter().find(|c| c.type_ == "Ready"))
        .map(|c| c.reason.clone());

    let claims: Vec<Claim> = ctx
        .store
        .state()
        .iter()
        .filter(|o| o.meta().deletion_timestamp.is_none())
        .map(|o| {
            let d = o.desired();
            Claim {
                key: o.key(),
                name: d.name,
                kinds: d.kinds,
                created: created_secs(o),
            }
        })
        .collect();
    if let Some(winner) = losers(&claims).get(&key) {
        let msg = format!(
            "{} is already managed by DynamicRecord {winner}",
            desired.name
        );
        let status = build_status(
            &obj,
            &RecordOutcome::default(),
            &Addresses::unknown(),
            (false, "Conflict".into(), msg.clone()),
        );
        write_status(ctx, &obj, &status).await?;
        if prev_reason.as_deref() != Some("Conflict") {
            publish(&ctx.recorder, &obj, EventType::Warning, "Conflict", msg).await;
        }
        return Ok(Requeue::requeue(ctx.resync));
    }

    let token = ctx.token.read().unwrap_or_else(|e| e.into_inner()).clone();
    if token.as_ref().is_some_and(|t| !t.active) {
        let msg = "the Cloudflare API token is not active".to_string();
        let status = build_status(
            &obj,
            &RecordOutcome::default(),
            &Addresses::unknown(),
            (false, "CredentialsInvalid".into(), msg.clone()),
        );
        write_status(ctx, &obj, &status).await?;
        if prev_reason.as_deref() != Some("CredentialsInvalid") {
            publish(
                &ctx.recorder,
                &obj,
                EventType::Warning,
                "CredentialsInvalid",
                msg,
            )
            .await;
        }
        return Ok(Requeue::requeue(ctx.retry_after(&key)));
    }

    let addresses = ctx.addresses.borrow().clone();
    let outcome = ctx.reconciler.reconcile(&desired, &addresses).await;
    let ready = readiness(&outcome, &addresses);
    let status = build_status(&obj, &outcome, &addresses, ready.clone());
    write_status(ctx, &obj, &status).await?;
    ctx.telemetry.record(&key, &outcome);

    for a in &outcome.applied {
        let (reason, note) = match a {
            Action::Update {
                kind,
                from,
                to,
                set_marker: true,
                ..
            } => (
                "Adopted",
                format!("{kind} {from} -> {to}, ownership marker written"),
            ),
            Action::Update { kind, from, to, .. } => ("Updated", format!("{kind} {from} -> {to}")),
            Action::Create { kind, content, .. } => ("Created", format!("{kind} {content}")),
            Action::Delete { kind, content, .. } => ("Deleted", format!("{kind} {content}")),
        };
        tracing::info!(record = %key, reason, change = %note, "record changed");
        publish(&ctx.recorder, &obj, EventType::Normal, reason, note).await;
    }
    let (ok, reason, message) = ready;
    if prev_reason.as_deref() != Some(reason.as_str()) && outcome.applied.is_empty() {
        let kind = if ok {
            EventType::Normal
        } else {
            EventType::Warning
        };
        publish(&ctx.recorder, &obj, kind, &reason, message.clone()).await;
    }
    if !ok {
        tracing::warn!(record = %key, reason = %reason, message = %message, "record not ready");
    }
    Ok(if ok && outcome.failures.is_empty() {
        ctx.succeeded(&key);
        Requeue::requeue(ctx.resync)
    } else {
        Requeue::requeue(ctx.retry_after(&key))
    })
}

async fn cleanup<P: DnsProvider>(
    obj: Arc<DynamicRecord>,
    ctx: &Context<P>,
) -> Result<Requeue, Error> {
    let key = obj.key();
    if obj.spec.deletion_policy == DeletionPolicy::Delete {
        let deleted = ctx
            .reconciler
            .delete(&obj.desired())
            .await
            .map_err(|e| Error::Provider(e.0))?;
        for a in &deleted {
            if let Action::Delete { kind, content, .. } = a {
                tracing::info!(record = %key, "{kind} {content} deleted");
                publish(
                    &ctx.recorder,
                    &obj,
                    EventType::Normal,
                    "Deleted",
                    format!("{kind} {content}"),
                )
                .await;
            }
        }
    }
    ctx.telemetry.forget_record(&key);
    ctx.succeeded(&key);
    Ok(Requeue::await_change())
}

async fn reconcile<P: DnsProvider + 'static>(
    obj: Arc<DynamicRecord>,
    ctx: Arc<Context<P>>,
) -> Result<Requeue, Error> {
    if !ctx.leader.is_leader() {
        return Ok(Requeue::requeue(Duration::from_secs(10)));
    }
    let api: Api<DynamicRecord> =
        Api::namespaced(ctx.client.clone(), &obj.namespace().unwrap_or_default());
    let has_finalizer = obj.finalizers().iter().any(|f| f == FINALIZER);
    let deleting = obj.meta().deletion_timestamp.is_some();
    if obj.spec.deletion_policy == DeletionPolicy::Delete || (has_finalizer && deleting) {
        let c = ctx.clone();
        return finalizer(&api, FINALIZER, obj, |ev| async move {
            match ev {
                FinalizerEvent::Apply(o) => apply(o, &c).await,
                FinalizerEvent::Cleanup(o) => cleanup(o, &c).await,
            }
        })
        .await
        .map_err(|e| Error::Finalizer(e.to_string()));
    }
    if has_finalizer {
        // The policy went back to Retain: the finalizer is no longer needed.
        let remaining: Vec<String> = obj
            .finalizers()
            .iter()
            .filter(|f| *f != FINALIZER)
            .cloned()
            .collect();
        api.patch(
            &obj.name_any(),
            &patch_params(),
            &Patch::Merge(json!({ "metadata": { "finalizers": remaining } })),
        )
        .await?;
    }
    if deleting {
        ctx.telemetry.forget_record(&obj.key());
        return Ok(Requeue::await_change());
    }
    apply(obj, &ctx).await
}

fn error_policy<P: DnsProvider>(
    obj: Arc<DynamicRecord>,
    err: &Error,
    ctx: Arc<Context<P>>,
) -> Requeue {
    let key = obj.key();
    let delay = ctx.retry_after(&key);
    tracing::warn!(record = %key, error = %err, retry_in = ?delay, "reconcile failed");
    Requeue::requeue(delay)
}

/// Builds the controller for `api` and returns it together with its object cache.
pub fn controller(api: Api<DynamicRecord>) -> (Controller<DynamicRecord>, Store<DynamicRecord>) {
    let c = Controller::new(api, watcher::Config::default());
    let store = c.store();
    (c, store)
}

/// Runs the controller until `shutdown` resolves. Every item of `trigger` reconciles all objects (address change,
/// leadership gained).
pub async fn run<P, T>(
    c: Controller<DynamicRecord>,
    ctx: Arc<Context<P>>,
    trigger: T,
    shutdown: impl std::future::Future<Output = ()> + Send + Sync + 'static,
) where
    P: DnsProvider + 'static,
    T: Stream<Item = ()> + Send + 'static,
{
    c.reconcile_all_on(trigger)
        .graceful_shutdown_on(shutdown)
        .run(reconcile, error_policy, ctx)
        .for_each(|r| async move {
            if let Err(e) = r {
                tracing::debug!(error = %e, "controller event");
            }
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::address::AddressClass;
    use crate::domain::reconcile::Decision;
    use crate::domain::record::RecordKind;

    fn outcome(
        states: Vec<(RecordKind, KindState)>,
        applied: Vec<Action>,
        failures: Vec<String>,
    ) -> RecordOutcome {
        RecordOutcome {
            decision: Decision {
                actions: applied.clone(),
                states,
            },
            applied,
            failures,
            dry_run: false,
        }
    }

    fn agreed() -> Addresses {
        Addresses {
            v4: Consensus::Agreed("203.0.113.7".parse().unwrap()),
            v6: Consensus::Unknown {
                answered: 0,
                required: 2,
            },
        }
    }

    #[test]
    fn in_sync_is_ready() {
        let r = readiness(
            &outcome(
                vec![(
                    RecordKind::A,
                    KindState::InSync {
                        content: "203.0.113.7".into(),
                    },
                )],
                vec![],
                vec![],
            ),
            &agreed(),
        );
        assert_eq!((r.0, r.1.as_str()), (true, "InSync"));
    }

    #[test]
    fn update_reason() {
        let a = Action::Update {
            id: "1".into(),
            kind: RecordKind::A,
            from: "1.1.1.1".into(),
            to: "203.0.113.7".into(),
            set_marker: false,
        };
        let r = readiness(
            &outcome(
                vec![(
                    RecordKind::A,
                    KindState::Changed {
                        from: "1.1.1.1".into(),
                        to: "203.0.113.7".into(),
                    },
                )],
                vec![a],
                vec![],
            ),
            &agreed(),
        );
        assert_eq!((r.0, r.1.as_str()), (true, "Updated"));
    }

    #[test]
    fn not_owned_is_explained() {
        let r = readiness(
            &outcome(
                vec![(RecordKind::A, KindState::NotOwned { owner: None })],
                vec![],
                vec![],
            ),
            &agreed(),
        );
        assert_eq!((r.0, r.1.as_str()), (false, "NotOwned"));
        assert!(r.2.contains("adopt: true"));
    }

    #[test]
    fn cgnat_is_named_as_the_cause() {
        let a = Addresses {
            v4: Consensus::NotPublic("100.72.0.9".parse().unwrap(), AddressClass::Cgnat),
            v6: Consensus::Unknown {
                answered: 0,
                required: 2,
            },
        };
        let r = readiness(
            &outcome(
                vec![(RecordKind::A, KindState::AddressUnknown)],
                vec![],
                vec![],
            ),
            &a,
        );
        assert_eq!((r.0, r.1.as_str()), (false, "AddressNotPublic"));
        assert!(r.2.contains("Cgnat"));
    }

    #[test]
    fn provider_failures_win() {
        let r = readiness(&outcome(vec![], vec![], vec!["HTTP 403".into()]), &agreed());
        assert_eq!((r.0, r.1.as_str()), (false, "ProviderError"));
    }
}
