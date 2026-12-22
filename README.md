# rustflaresync

Keeps Cloudflare DNS records pointed at your current public IP address.

- **Never writes a guess.** The public address is asked from several independent sources; a record is changed only
  when enough of them agree (`min_agree`, default 2). One broken or lying source cannot repoint your domains.
- **Changes only what is different.** Records are read first and updated only when their content differs. Every other
  attribute (proxied, TTL, comments) is left as it is.
- **A and AAAA.** Each family is decided on its own. A family without an agreed address is skipped, never deleted.
- **High availability without double writes.** Run several replicas in Kubernetes; a `coordination.k8s.io` Lease
  decides which one writes. A stopping leader releases the Lease so another replica takes over at once.
- **Observable.** Prometheus metrics and a health endpoint; structured JSON logs.
- **Small and static.** One binary, rustls with aws-lc-rs (post-quantum key exchange), a distroless image of ~20 MB.

## How a cycle works

1. Ask every IPv4 source (and IPv6 sources when AAAA records are managed) for the public address.
2. Decide per family: an address wins with at least `min_agree` votes and more votes than any other address.
   Otherwise the family is *unknown* (too few answers) or *disputed* (sources disagree) and nothing is written for it.
3. Read the managed records from Cloudflare.
4. Plan: update records whose content differs, optionally create missing ones (`create_missing`), skip names that have
   more than one record of the same type.
5. Apply the plan, or only log it with `dry_run = true`.

## Configuration

See [`examples/config.toml`](examples/config.toml). Minimal:

```toml
[cloudflare]
token_file = "/var/run/secrets/rustflaresync/token"

[[records]]
zone = "example.com"
name = "example.com"
types = ["A", "AAAA"]
```

| Key | Default | Meaning |
|---|---|---|
| `interval` | `5m` | How often the leader runs a cycle |
| `min_agree` | `2` | Sources that must report the same address |
| `dry_run` | `false` | Plan and log, write nothing |
| `create_missing` | `false` | Create managed records that do not exist (new AAAA records copy `proxied` and `ttl` from the A record) |
| `cloudflare.token_file` / `cloudflare.token_env` | - / `CLOUDFLARE_API_TOKEN` | Where the API token comes from |
| `records[].zone`, `.name`, `.types` | types `["A"]` | Records to manage |
| `sources.ipv4`, `.ipv6`, `.timeout` | ipify, icanhazip, Cloudflare trace; `10s` | Address sources (plain text or `ip=` trace format) |
| `leader_election.*` | off | `namespace`, `lease_name`, `identity_env` (`POD_NAME`), `lease_duration` (`15s`), `renew_interval` (`5s`) |
| `metrics.listen` | `0.0.0.0:9090` | Metrics and health endpoint |

### Cloudflare API token

Create an API token (not the Global API Key) with **Zone - DNS - Edit** and **Zone - Zone - Read**, limited to the
zones you manage.

## Running

```sh
rustflaresync --config config.toml --check   # validate the configuration
rustflaresync --config config.toml --once    # one cycle, then exit (exit code 1 on failures)
rustflaresync --config config.toml           # keep running
```

Container: `ghcr.io/darki73/rustflaresync:<version>`. Kubernetes with two replicas and leader election:
[`examples/kubernetes/rustflaresync.yaml`](examples/kubernetes/rustflaresync.yaml) (the Role allows only the one
Lease).

Log level via `RUST_LOG` (default `info`).

## Metrics

| Metric | Meaning |
|---|---|
| `rustflaresync_leader` | 1 while this instance holds the Lease |
| `rustflaresync_cycles_total{result}` | Cycles by result (`ok`, `failed`) |
| `rustflaresync_changes_applied_total` | Record changes written |
| `rustflaresync_last_success_timestamp_seconds` | Last cycle without failures |
| `rustflaresync_address_agreed{family,address}` | 1 when the sources agree for the family |
| `rustflaresync_records_skipped` | Records skipped in the last cycle |
| `rustflaresync_cycle_failures` | Failures in the last cycle |
| `rustflaresync_build_info{version}` | Build version |

Health: `GET /healthz`.

## Exit codes

`0` success · `1` the cycle had failures (`--once`) · `64` bad arguments · `70` startup failure · `71` cannot listen ·
`78` configuration error.

## Development

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

`src/domain` holds the decisions and stays free of I/O (enforced by `tests/architecture.rs`); `src/ports.rs` defines
what the synchronisation cycle (`src/app.rs`) needs; `src/adapters` implements it.

## License

MIT
