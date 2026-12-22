use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustflaresync::adapters::address::{Family, HttpAddressSource};
use rustflaresync::adapters::cloudflare::Cloudflare;
use rustflaresync::adapters::config::Config;
use rustflaresync::adapters::lease::{LeaderFlag, LeaseElector};
use rustflaresync::adapters::metrics::{Metrics, router};
use rustflaresync::app::{CycleReport, Settings, Syncer};
use rustflaresync::ports::{Leadership, Telemetry};
use tokio::sync::watch;

const USAGE: &str = "usage: rustflaresync [--config PATH] [--once] [--check]

  --config PATH  configuration file (default /etc/rustflaresync/config.toml)
  --once         run one cycle and exit (no leader election, no metrics server)
  --check        validate the configuration and exit";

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

fn log_report(r: &CycleReport) {
    tracing::info!(
        ipv4 = ?r.v4,
        ipv6 = ?r.v6,
        changes = r.plan.changes.len(),
        applied = r.applied,
        unchanged = r.plan.unchanged.len(),
        skipped = r.plan.skipped.len(),
        dry_run = r.dry_run,
        "cycle finished"
    );
    for c in &r.plan.changes {
        tracing::info!(change = ?c, dry_run = r.dry_run, "change");
    }
    for s in &r.plan.skipped {
        tracing::info!(skip = ?s, "skipped");
    }
    for f in &r.failures {
        tracing::warn!(failure = %f, "failure");
    }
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
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(64);
        }
    };
    let config = match Config::load(&args.config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(78);
        }
    };
    let records = config.managed_records();
    if args.check {
        println!(
            "configuration OK: {} records, interval {}",
            records.len(),
            humantime::format_duration(config.interval)
        );
        return ExitCode::SUCCESS;
    }
    let token = match config.api_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(78);
        }
    };

    let build = || -> Result<_, rustflaresync::ports::PortError> {
        let provider = Cloudflare::new(&config.cloudflare.api_base, token.clone())?;
        let mk = |urls: &[String], fam| {
            urls.iter()
                .map(|u| HttpAddressSource::new(u, fam, config.sources.timeout))
                .collect::<Result<Vec<_>, _>>()
        };
        let v4 = mk(&config.sources.ipv4, Family::V4)?;
        let wants_v6 = records
            .iter()
            .any(|r| r.kind == rustflaresync::domain::record::RecordKind::AAAA);
        let v6 = if wants_v6 {
            mk(&config.sources.ipv6, Family::V6)?
        } else {
            Vec::new()
        };
        let settings = Settings {
            records: records.clone(),
            min_agree: config.min_agree,
            create_missing: config.create_missing,
            dry_run: config.dry_run,
        };
        Ok(Syncer::new(settings, v4, v6, provider))
    };
    let syncer = match build() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(70);
        }
    };
    let metrics = Arc::new(Metrics::new());

    if args.once {
        let r = syncer.cycle().await;
        log_report(&r);
        return if r.ok() {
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
            eprintln!("cannot listen on {}: {e}", config.metrics.listen);
            return ExitCode::from(71);
        }
    };
    let mut server_rx = shutdown_rx.clone();
    let server_metrics = metrics.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router(server_metrics))
            .with_graceful_shutdown(async move {
                let _ = server_rx.changed().await;
            })
            .await;
    });
    let (flag, elector) = match &config.leader_election {
        Some(le) => {
            let identity = std::env::var(&le.identity_env).unwrap_or_default();
            if identity.is_empty() {
                eprintln!(
                    "leader election needs this instance's identity in ${}",
                    le.identity_env
                );
                return ExitCode::from(78);
            }
            let client = match kube::Client::try_default().await {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("kubernetes client: {e}");
                    return ExitCode::from(70);
                }
            };
            let elector = LeaseElector::new(
                client,
                &le.namespace,
                &le.lease_name,
                identity,
                le.lease_duration,
                le.renew_interval,
            );
            let flag = elector.flag();
            (flag, Some(tokio::spawn(elector.run(shutdown_rx.clone()))))
        }
        None => (LeaderFlag::new(true), None),
    };

    tracing::info!(records = records.len(), interval = %humantime::format_duration(config.interval), dry_run = config.dry_run, "started");
    let poll = Duration::from_secs(1);
    let mut last_cycle: Option<Instant> = None;
    let mut was_leader = false;
    let mut rx = shutdown_rx.clone();
    loop {
        let leader = flag.is_leader();
        metrics.leadership(leader);
        let due = last_cycle.is_none_or(|t| t.elapsed() >= config.interval);
        if leader && (due || !was_leader) {
            let r = syncer.cycle().await;
            log_report(&r);
            metrics.observe(&r);
            last_cycle = Some(Instant::now());
        }
        was_leader = leader;
        tokio::select! {
            _ = tokio::time::sleep(poll) => {}
            _ = rx.changed() => break,
        }
    }
    if let Some(e) = elector {
        let _ = e.await;
    }
    let _ = server.await;
    ExitCode::SUCCESS
}
