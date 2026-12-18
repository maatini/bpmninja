# persistence — Gotchas

### ⚠️ Definitions and tokens round-trip mapping state

`ProcessDefinition.data_variables`, `variable_defaults` and `data_mappings`, and `Token.data_scope`, are part of the JSON documents in the definition and instance buckets. Missing fields on older documents deserialize as empty (`#[serde(default)]`). A mapped external task therefore keeps its activation across a new `NatsPersistence::connect` to the same stream.

### ⚠️ NATS requires JetStream enabled

The NATS server must be started with `--js` flag: `nats-server --js` (docker-compose uses `nats:alpine` with `--js --sd /data` plus user/pass). Without JetStream, KV stores and Object Stores are unavailable.

### ⚠️ docker-compose: NATS auth + loopback host ports

`docker-compose.yaml` does **not** publish NATS or cobra-nats on all interfaces:

| Service | Host bind | Purpose |
|---------|-----------|---------|
| `nats` 4222 | `127.0.0.1:4222` | Client protocol (loopback only) |
| `nats` 8222 | `127.0.0.1:8222` | HTTP monitoring (loopback only) |
| `cobra-nats` 3000 | `127.0.0.1:3000` | Dashboard (loopback only) |
| `engine-server` 8081 | `8081:8081` | LAN API (all interfaces) |

NATS requires username/password (local default, **changeable** in compose): user `bpmninja`, pass `bpmninja` via `--user` / `--pass`.

Connection URLs:

- Inside Compose: `nats://bpmninja:bpmninja@nats:4222` (`engine-server` `NATS_URL`; `NatsPersistence` übergibt die Zugangsdaten explizit an den Client)
- From the host (tests, CLI, desktop on the same machine): `nats://bpmninja:bpmninja@localhost:4222`

Unauthenticated `nats://localhost:4222` will fail against this stack. cobra-nats may still need the same user/pass in its UI if it ignores `NATS_URL`.

### ⚠️ In-memory fallback is opt-in (dev only)

If NATS is unreachable, `engine-server` behavior depends on **`REQUIRE_NATS`**:
- `true` (default, docker-compose / production): **refuse to start**
- `false` (explicit local opt-in): start with no persistence + error log (data lost on restart)

`/api/ready` returns **503** when `require_nats` is set but no persistence is attached, when the JetStream bootstrap failed, or when the backend storage check fails.

`NatsPersistence::connect` is fail-closed for the whole JetStream bootstrap: errors from
`create_stream` / `create_key_value` / `create_object_store` propagate as
`EngineError::PersistenceError` with the affected resource and the server-side cause. Only the
"already exists" conflict (`STREAM_NAME_EXIST`, surface code 10058) is accepted; the existing
KV/object-store bucket is then re-validated via `get_key_value` / `get_object_store`. With
`REQUIRE_NATS=true` a permissions problem in the NATS account therefore aborts the server start;
with `REQUIRE_NATS=false` the in-memory server starts but `/api/ready` stays 503 and
`/api/info` + `/api/monitoring` expose `storage_status: { state: "failed", detail: "<cause>" }`.

### ⚠️ JetStream streams have explicit retention and replication (R7)

`WORKFLOW_EVENTS` and `WORKFLOW_HISTORY` are created **and reconciled** with bounded limits
(`max_age`, `max_bytes`, `num_replicas`). Defaults:

| Stream | `max_age` | `max_bytes` | `num_replicas` |
|--------|-----------|-------------|----------------|
| `WORKFLOW_EVENTS` | 7 days | 1 GiB | 1 |
| `WORKFLOW_HISTORY` | 30 days | 1 GiB | 1 |

Overrides (read by `persistence-nats` at every `connect`):

| Env var | Meaning | Default | `0` means |
|---------|---------|---------|-----------|
| `BPMNINJA_EVENT_RETENTION_DAYS` | `WORKFLOW_EVENTS` `max_age` | `7` | unlimited |
| `BPMNINJA_HISTORY_RETENTION_DAYS` | `WORKFLOW_HISTORY` `max_age` | `30` | unlimited |
| `BPMNINJA_STREAM_MAX_BYTES` | `max_bytes` per workflow stream | `1073741824` (1 GiB) | unlimited |
| `BPMNINJA_STREAM_REPLICAS` | `num_replicas` per workflow stream | `1` | invalid (clamped to 1); values >5 are clamped to 5 |

Invalid values fall back to the default with a `tracing::warn!`.

**Migration of existing streams:** on startup `connect` reads the current stream config and
merges only `max_age`, `max_bytes`, `num_replicas` via `update_stream`; subjects, storage type,
discard policy and other fields are preserved. The first start with lower limits **applies them
immediately**, so NATS discards messages older/larger than the new bounds. To keep existing
history, set the retention variables to `0` (or a sufficiently large value) before the first
upgraded start, or raise the limits after inspecting the stream. If the account forbids
`STREAM.UPDATE`, startup fails with the server-side cause instead of silently keeping the old
limits.

### ⚠️ KV and object-store handles are cached after bootstrap

`NatsPersistence::kv` / `object_store` cache the JetStream handle for every
bucket created in `connect` (`OnceCell` per name, shared across clones). A
failed lookup is not cached, so the next call tries again. Names outside that
list are fetched on every call. Bootstrap itself still calls `get_key_value` /
`get_object_store` on the raw context to validate buckets before the cache
exists.

### ⚠️ KV bucket names cannot change after creation

NATS KV bucket names are hardcoded in `client.rs`/`trait_impl.rs`. Changing a bucket name requires deleting the old bucket and its data. The current buckets: `definition_collections`, `definitions`, `instances`, `tokens`, `user_tasks`, `service_tasks`, `timers`, `messages`, `pending_signal_catches`, `pending_conditional_catches`, `history_instances`. `definition_collections` is the atomic commit of a multi-pool deploy: one JSON record holds definitions, original XML and collaboration metadata. A corrupt record aborts startup. Deleting a member tombstones it inside the record.

### ⚠️ Token keys include instance ID for scoping

Token KV keys use `token-{instance_id}-{token_id}` format. The `load_tokens` method uses key prefix scanning (`store.keys()` with prefix filter) to load only tokens for a specific instance.

### ⚠️ In-memory persistence loses data on restart

`persistence-memory` stores everything in `HashMap` and `Vec`. Server restart = blank slate. The engine logs a warning when starting in this mode.

### ⚠️ Completed instances are archived, not deleted

When an instance reaches `Completed` state, it's saved to the `history_completed_instances` bucket via `save_completed_instance`, then deleted from the active `instances` bucket. The archived copy has a different storage location.

### ⚠️ Object Store file naming convention

File object keys follow: `file:{instance_id}-{var_name}-{filename}`. The separator is `-`, not `/`. Filename can contain special characters but is URL-encoded when exposed via REST.

### ⚠️ History entries are append-only

History is stored as a KV bucket (not a stream, despite the `WORKFLOW_EVENTS` stream name). Each entry is a separate KV key. Querying history scans all entries for the instance.

### ⚠️ Transient NATS failures use a bounded retry queue

The engine's `retry_queue` (not the adapter) handles transient write failures:
1. Inline: 2 attempts with ~50ms backoff
2. Background: bounded channel (default 10 000 jobs); exponential backoff up to 60s, max 50 retries
3. If the queue is **full**, new jobs are **dropped** and counted (`bpmn_persistence_retry_dropped_total`) — prevents OOM under prolonged outage

Integration tests in `persistence-nats/src/tests.rs` cover token, history, definition/instance restore, and user-task roundtrips. Locally they skip if NATS is unreachable; in CI (`CI=true`) they fail instead. GitHub Actions starts NATS with JetStream before `cargo test --workspace`.

### ⚠️ KV `keys()` errors must propagate

`store.keys().await` returning `Err` is a persistence failure, not an empty bucket. `list_kv_entries` (and `load_tokens`) must use `?` after mapping the error. Swallowing it as `Ok(vec![])` makes restore look like “no data” and silently skips recovery.

### ⚠️ BPMN XML is stored separately from definitions

`ProcessDefinition` (JSON) and the original BPMN XML (string) are stored in separate KV buckets (`definitions` vs `bpmn_xml`). The XML is needed for the desktop UI's bpmn-js modeler and for redeployment. They share the same UUID key.

Startup restore is **JSON-first**: `list_definitions()` deploys stored `ProcessDefinition` objects without re-parsing XML. XML is loaded into `deployed_xml` for the modeler (match by definition UUID). Missing XML is a warning; the definition is still restored. XML-parse fallback runs only when the definitions KV is empty or `list_definitions` returns a persistence error. RestoreStats count actually deployed definitions, never a silent zero that hides a KV failure.

### ⚠️ Adding a new entity type

To add a new persistent entity:
1. Add the trait method to `WorkflowPersistence` in `engine-core/src/port/persistence.rs`
2. Implement in `persistence-nats/src/trait_impl.rs` (new KV bucket + CRUD)
3. Implement in `engine-core/src/adapter/in_memory.rs` (new HashMap + CRUD); `persistence-memory` re-exports that type
4. Add a `PersistJob` variant in `engine-core/src/engine/retry_queue.rs`
5. Add restoration in `engine-server/src/startup.rs`
6. Update the `RestoreStats` struct
