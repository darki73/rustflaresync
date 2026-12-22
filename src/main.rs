use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use kube::CustomResourceExt;
use rustflaresync::adapters::address::{Family, HttpAddressSource};
use rustflaresync::adapters::cloudflare::Cloudflare;
use rustflaresync::adapters::config::Config;
use rustflaresync::adapters::kubernetes::access;
use rustflaresync::adapters::kubernetes::controller::{self, Context};
use rustflaresync::adapters::kubernetes::crd::DynamicRecord;
use rustflaresync::adapters::lease::{LeaderFlag, LeaseElector};
use rustflaresync::adapters::metrics::{Metrics, router};
use rustflaresync::app::{Addresses, Reconciler, observe};
use rustflaresync::runtime;
use tokio::sync::watch;

const USAGE: &str = "usage: rustflaresync [--config PATH] [--once] [--check] [--print-crd]

  --config PATH  configuration file (default /etc/rustflaresync/config.toml)
  --once         reconcile the configured records once and exit (standalone mode)
  --check        validate the configuration and exit
  --print-crd    print the DynamicRecord CustomResourceDefinition (JSON) and exit";

const TOKEN_CHECK: Duration = Duration::from_secs(6 * 3600);

struct Args {
    config: PathBuf,
    once: bool,
    check: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        config: PathBuf::from("/etc/rustflaresync/config.toml"),
        once: false,
        check: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--config" => args.config = it.next().ok_or("--config needs a path")?.into(),
            "--once" => args.once = true,
            "--check" => args.check = true,
            "--print-crd" => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&DynamicRecord::crd()).expect("CRD serializes")
                );
                std::process::exit(0);
            }
            "--version" => {
                println!("rustflaresync {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}\n\n{USAGE}")),
        }
    }
    Ok(args)
}

fn fail(code: u8, msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("{msg}");
    ExitCode::from(code)
}

async fn shutdown_signal(tx: watch::Sender<bool>) {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("shutting down");
    let _ = tx.send(true);
}

fn sources(config: &Config) -> Result<(Vec<HttpAddressSource>, Vec<HttpAddressSource>), String> {
    let mk = |urls: &[String], fam| {
        urls.iter()
            .map(|u| HttpAddressSource::new(u, fam, config.sources.timeout))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.0)
    };
    let v4 = mk(&config.sources.ipv4, Family::V4)?;
    let v6 = if config.wants_ipv6() {
        mk(&config.sources.ipv6, Family::V6)?
    } else {
        Vec::new()
    };
    Ok((v4, v6))
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => return fail(64, e),
    };
    let config = match Config::load(&args.config) {
        Ok(c) => c,
        Err(e) => return fail(78, e),
    };
    if args.check {
        let mode = if config.kubernetes.is_some() {
            "kubernetes".to_string()
        } else {
            format!("{} file records", config.records.len())
        };
        println!(
            "configuration OK: {mode}, interval {}",
            humantime::format_duration(config.interval)
        );
        return ExitCode::SUCCESS;
    }
    let token = match config.api_token() {
        Ok(t) => t,
        Err(e) => return fail(78, e),
    };
    let provider = match Cloudflare::new(&config.cloudflare.api_base, token) {
        Ok(p) => p,
        Err(e) => return fail(70, e),
    };
    let (v4, v6) = match sources(&config) {
        Ok(s) => s,
        Err(e) => return fail(70, e),
    };
    let reconciler = Arc::new(Reconciler::new(provider, config.dry_run));
    let metrics = Arc::new(Metrics::new());

    if args.once {
        if config.kubernetes.is_some() {
            return fail(
                64,
                "--once works with [[records]] from the file, not in kubernetes mode",
            );
        }
        let (a, _) = observe(&v4, &v6, config.min_agree).await;
        tracing::info!(ipv4 = ?a.v4, ipv6 = ?a.v6, "public address");
        let mut ok = true;
        for d in config.desired_records() {
            let o = reconciler.reconcile(&d, &a).await;
            tracing::info!(record = %d.owner, states = ?o.decision.states, planned = ?o.decision.actions, applied = o.applied.len(), failures = ?o.failures, dry_run = o.dry_run, "reconciled");
            ok &= o.ready();
        }
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(shutdown_signal(shutdown_tx));

    let listener = match tokio::net::TcpListener::bind(&config.metrics.listen).await {
        Ok(l) => l,
        Err(e) => {
            return fail(
                71,
                format!("cannot listen on {}: {e}", config.metrics.listen),
            );
        }
    };
    let mut server_rx = shutdown_rx.clone();
    let server = tokio::spawn(
        axum::serve(listener, router(metrics.clone()))
            .with_graceful_shutdown(async move {
                let _ = server_rx.changed().await;
            })
            .into_future(),
    );

    let client = if config.kubernetes.is_some() || config.leader_election.is_some() {
        match kube::Client::try_default().await {
            Ok(c) => Some(c),
            Err(e) => return fail(70, format!("kubernetes client: {e}")),
        }
    } else {
        None
    };

    let (flag, elector) = match (&config.leader_election, &client) {
        (Some(le), Some(client)) => {
            let identity = std::env::var(&le.identity_env).unwrap_or_default();
            if identity.is_empty() {
                return fail(
                    78,
                    format!(
                        "leader election needs this instance's identity in ${}",
                        le.identity_env
                    ),
                );
            }
            let ns = le
                .namespace
                .clone()
                .unwrap_or_else(|| client.default_namespace().to_string());
            let e = LeaseElector::new(
                client.clone(),
                &ns,
                &le.lease_name,
                identity,
                le.lease_duration,
                le.renew_interval,
            );
            let flag = e.flag();
            (flag, Some(tokio::spawn(e.run(shutdown_rx.clone()))))
        }
        _ => (LeaderFlag::new(true), None),
    };

    let (addr_tx, addr_rx) = watch::channel(Addresses::unknown());
    let (trigger_tx, trigger_rx) = watch::channel(0u64);
    let token_state = Arc::new(RwLock::new(None));
    tokio::spawn(runtime::watch_addresses(
        v4,
        v6,
        config.min_agree,
        config.address_interval,
        addr_tx,
        trigger_tx.clone(),
        metrics.clone(),
        shutdown_rx.clone(),
    ));
    tokio::spawn(runtime::watch_token(
        reconciler.clone(),
        TOKEN_CHECK,
        token_state.clone(),
        metrics.clone(),
        shutdown_rx.clone(),
    ));
    tokio::spawn(runtime::watch_leadership(
        flag.clone(),
        metrics.clone(),
        trigger_tx,
        shutdown_rx.clone(),
    ));

    tracing::info!(interval = %humantime::format_duration(config.interval), dry_run = config.dry_run, "started");

    // Reconcile only once the address sources have answered: before that every record would read "address
    // unknown" and flap to not ready on each restart.
    {
        let mut first = addr_rx.clone();
        let mut stop = shutdown_rx.clone();
        tokio::select! {
            _ = first.changed() => {}
            _ = stop.changed() => return ExitCode::SUCCESS,
        }
    }
    match (&config.kubernetes, client) {
        (Some(k), Some(client)) => {
            let api_namespace = k
                .namespace
                .clone()
                .unwrap_or_else(|| client.default_namespace().to_string());
            let api: kube::Api<DynamicRecord> = if k.all_namespaces {
                kube::Api::all(client.clone())
            } else {
                tracing::info!(namespace = %api_namespace, "watching DynamicRecords");
                kube::Api::namespaced(client.clone(), &api_namespace)
            };
            // Start watching only once the operator may: a missing grant gives one clear message instead of a stream
            // of 403s from the watcher; the check repeats until the grant appears.
            let scope = if k.all_namespaces {
                None
            } else {
                Some(api_namespace.clone())
            };
            let mut wait_rx = shutdown_rx.clone();
            let mut last: Option<String> = None;
            loop {
                match access::missing(&client, scope.as_deref()).await {
                    Ok(m) if m.is_empty() => {
                        metrics.set_blocked(None);
                        if last.is_some() {
                            tracing::info!("permissions granted, starting the controller");
                        }
                        break;
                    }
                    Ok(m) => {
                        let msg = access::explain(scope.as_deref(), &m);
                        if last.as_deref() != Some(msg.as_str()) {
                            tracing::error!("{msg}");
                        }
                        metrics.set_blocked(Some(msg.clone()));
                        last = Some(msg);
                    }
                    Err(e) => tracing::warn!(error = %e, "permission check failed; retrying"),
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                    _ = wait_rx.changed() => return ExitCode::SUCCESS,
                }
            }
            let (c, store) = controller::controller(api);
            let ready_store = store.clone();
            let ready_metrics = metrics.clone();
            tokio::spawn(async move {
                if ready_store.wait_until_ready().await.is_ok() {
                    ready_metrics.set_ready(true);
                }
            });
            let ctx = Arc::new(Context::new(
                client,
                reconciler,
                addr_rx,
                flag,
                metrics.clone(),
                token_state,
                store,
                config.interval,
            ));
            let mut stop = shutdown_rx.clone();
            controller::run(c, ctx, runtime::changes(trigger_rx), async move {
                let _ = stop.changed().await;
            })
            .await;
        }
        _ => {
            metrics.set_ready(true);
            runtime::standalone(
                reconciler,
                config.desired_records(),
                addr_rx,
                trigger_rx,
                config.interval,
                flag,
                metrics.clone(),
                shutdown_rx.clone(),
            )
            .await;
        }
    }
    if let Some(e) = elector {
        let _ = e.await;
    }
    let _ = server.await;
    ExitCode::SUCCESS
}
