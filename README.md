# rustflaresync

Keeps Cloudflare DNS records pointed at your current public IP address - as a Kubernetes operator (one
`DynamicRecord` object per name) or as a standalone service with records in a file.

- **Never writes a guess.** The public address is asked from several independent sources; a record is changed only
  when enough of them agree (`min_agree`, default 2). One broken or lying source cannot repoint your domains.
- **Changes only what is different.** Records are read first and updated only when their content differs. Every other
  attribute (proxied, TTL, comments) is left as it is.
- **A and AAAA.** Each family is decided on its own. A family without an agreed address is skipped, never deleted.
- **One object per name.** In Kubernetes every name is a `DynamicRecord` with its own status, conditions and events
  (`kubectl get dynamicrecords`), so a record's state is visible where it is declared.
- **Owns only what it should.** Records it manages carry an ownership marker in their Cloudflare comment. Existing
  records without the marker are taken over only with `adopt: true`; records of another owner are never touched; two
  objects claiming the same name are reported as a conflict.
- **Corrects drift.** Every record is reconciled periodically, so changes made in the dashboard are reverted.
- **Detects carrier-grade NAT.** If the agreed address is not publicly reachable (CGNAT, private), nothing is written
  and the records say why.
- **High availability without double writes.** Run several replicas in Kubernetes; a `coordination.k8s.io` Lease
  decides which one writes. A stopping leader releases the Lease so another replica takes over at once.
- **Observable.** Prometheus metrics and a health endpoint; structured JSON logs.
- **Small and static.** One binary, rustls with aws-lc-rs (post-quantum key exchange), a distroless image of ~20 MB.

## How it works

- Every `address_interval` (1 min) all sources are asked; per family an address wins with at least `min_agree` votes
  and more votes than any other address. Otherwise the family is *unknown*, *disputed* or *not public* and nothing is
  written for it. When an agreed address changes, every record is reconciled at once.
- Each record is reconciled on its own: on change of its object, on an address change, and at least every `interval`
  (10 min). Failures retry with exponential backoff (10 s to 10 min, with jitter) without holding up other records.
- A reconcile reads the record from Cloudflare and decides per type: in sync, update, create (`createIfMissing`),
  adopt (`adopt`), or leave alone (missing, several records of one type, owned by someone else).
- Only the Lease holder writes - to Cloudflare and to the objects' status.

## Kubernetes

Each release is a kustomize base (`deploy/`): the CRD, the operator (2 replicas, leader election), its RBAC, and the
ClusterRole `rustflaresync-records` that a namespace binds to let the operator manage its records. The operator and
the records live in separate namespaces ([`examples/kubernetes`](examples/kubernetes)):

```yaml
# operator/kustomization.yaml - the operator in `rustflaresync`, watching `dns-records`
namespace: rustflaresync
resources:
  - namespace.yaml
  - github.com/darki73/rustflaresync//deploy?ref=v0.1.3
configMapGenerator:   # config.toml with [kubernetes] namespace = "dns-records"
secretGenerator:      # the Cloudflare token (use a secret manager in production)

# records/kustomization.yaml - the records and the grant
namespace: dns-records
resources: [namespace.yaml, grant.yaml, dynamicrecord.yaml]
```

```sh
kubectl apply -k examples/kubernetes/operator
kubectl apply -k examples/kubernetes/records
```

```yaml
apiVersion: rustflaresync.darki73.github.io/v1alpha1
kind: DynamicRecord
metadata: {name: example-com, namespace: rustflaresync}
spec:
  zone: example.com
  name: example.com            # the zone itself or a name inside it (checked by the API server)
  types: [A, AAAA]
  adopt: true                  # take over existing records without an ownership marker
  createIfMissing: false
  deletionPolicy: Retain       # Retain (default) | Delete: delete the owned records with the object
```

```
$ kubectl get dynrec
NAME          RECORD        TYPES        ADDRESS          READY   REASON   SYNCED   CHANGED
example-com   example.com   ["A","AAAA"]  A=203.0.113.7    True    InSync   20s      3d
```

`Ready` reasons: `InSync`, `Updated`, `Created`, `Adopted`, `DryRun` (ready); `NotOwned`, `Missing`, `Ambiguous`,
`AddressUnknown`, `AddressNotPublic`, `SourcesDisagree`, `Conflict`, `CredentialsInvalid`, `ProviderError` (not
ready). `kubectl describe dynrec <name>` shows the events (changes, adoption, reason changes). By default the
controller watches only its own namespace (`[kubernetes] namespace`, or `all_namespaces = true` with cluster-wide
permissions). Before watching, it checks its permissions there; if the grant is missing it logs one error naming the
missing permissions and the fix, stays not ready, and starts by itself once the grant exists.

## Configuration

Kubernetes: [`examples/config.toml`](examples/config.toml). Standalone (records in the file):
[`examples/standalone.toml`](examples/standalone.toml).

| Key | Default | Meaning |
|---|---|---|
| `interval` | `10m` | Reconcile every record at least this often |
| `address_interval` | `1m` | How often the address sources are asked |
| `min_agree` | `2` | Sources that must report the same address |
| `dry_run` | `false` | Plan and log, write nothing |
| `create_missing` | `false` | Standalone: create records that do not exist (new AAAA records copy `proxied` and `ttl` from the A record) |
| `cloudflare.token_file` / `cloudflare.token_env` | - / `CLOUDFLARE_API_TOKEN` | Where the API token comes from |
| `kubernetes.namespace`, `.all_namespaces` | own namespace, `false` | Operator mode: where `DynamicRecord` objects are watched |
| `records[].zone`, `.name`, `.types`, `.adopt` | types `["A"]`, `false` | Standalone mode: records to manage |
| `sources.ipv4`, `.ipv6`, `.timeout` | ipify, icanhazip, Cloudflare trace; `10s` | Address sources (plain text or `ip=` trace format) |
| `leader_election.*` | off | `namespace` (own), `lease_name`, `identity_env` (`POD_NAME`), `lease_duration` (`15s`), `renew_interval` (`5s`) |
| `metrics.listen` | `0.0.0.0:9090` | Metrics and health endpoint |

### Cloudflare API token

Create an API token (not the Global API Key) with **Zone - DNS - Edit** and **Zone - Zone - Read**, limited to the
zones you manage. The token is verified at start and every 6 hours; its expiry is exported as a metric.

## Running

```sh
rustflaresync --config config.toml --check       # validate the configuration
rustflaresync --config standalone.toml --once    # reconcile the file's records once (exit 1 if any is not ready)
rustflaresync --config config.toml               # keep running
rustflaresync --print-crd                        # the DynamicRecord CRD
```

Container: `ghcr.io/darki73/rustflaresync:<version>`.

Log level via `RUST_LOG` (default `info`).

## Metrics

| Metric | Meaning |
|---|---|
| `rustflaresync_leader` | 1 while this instance holds the Lease |
| `rustflaresync_permissions_ok` | 1 when the operator may manage DynamicRecords in the watched namespace |
| `rustflaresync_address{family,state,address}` | 1 = agreed public address; `state`: agreed, not_public, unknown, disputed |
| `rustflaresync_source_answers_total{source,family}`, `_source_failures_total`, `_source_duration_seconds` | Per address source |
| `rustflaresync_record_ready{record}` | 1 when the record is in sync and owned |
| `rustflaresync_record_changes_total{record}` | Changes written per record |
| `rustflaresync_record_last_sync_timestamp_seconds{record}` | Last reconcile without failures |
| `rustflaresync_token_valid`, `rustflaresync_token_expiry_timestamp_seconds` | Cloudflare token health |
| `rustflaresync_build_info{version}` | Build version |

Health: `GET /healthz`; ready (permissions present and watch cache synced): `GET /readyz` - when not ready, the body says why.

## Exit codes

`0` success · `1` a record is not ready (`--once`) · `64` bad arguments · `70` startup failure · `71` cannot listen ·
`78` configuration error.

## Development

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

`src/domain` holds the decisions (address consensus and classes, per-record decision, conflicts, backoff, lease) and
stays free of I/O (enforced by `tests/architecture.rs`); `src/ports.rs` defines what the use cases (`src/app.rs`) need;
`src/adapters` implements it (Cloudflare, address sources, Kubernetes controller and CRD, Lease, metrics, config);
`src/runtime.rs` holds the long-running loops. `tests/e2e/mock_cloudflare.py` is a stand-in API for end-to-end tests
(`cloudflare.api_base`). `deploy/crd.json` must equal `rustflaresync --print-crd` (checked in CI).

## License

MIT
