# OpenCode API Rotation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add native cc-switch API Rotation for model-wise OpenCode Go + Command Code GOAT routing behind one OpenCode provider, with a UI, local CLI, protected key storage, quota polling, and automatic OpenCode config sync.

**Architecture:** A dedicated `services/opencode_api_rotation` module owns local config/secrets, a built-in editable model catalog, pure routing policy, quota adapters, background polling, and OpenCode sync. New `/rolling/v1` proxy routes use that policy to rewrite model IDs and credentials while streaming upstream responses. A dedicated sidebar page and `cc-switch api-rotation ...` CLI group mutate the same backend state; Codex rotation and `/v1/responses` stay untouched.

**Tech Stack:** Rust/Tauri 2, Axum 0.7, reqwest 0.12, serde/JSONC, React/TypeScript/Vite/Vitest, existing cc-switch Unix-socket local CLI.

**Spec:** `docs/superpowers/specs/2026-12-17-opencode-api-rotation-design.md`

## Global Constraints

- Never run `cargo build`, `cargo test`, `cargo check`, `tauri build`, or any `rustc` invocation on the VPS. Rust checks/builds run through GitHub `linux-vps-build.yml` / CI; use `opencode-build` for heavy frontend builds.
- Never put API keys in Discord, logs, CLI arguments, status/UI responses, `opencode.json`, or committed files. CLI key input is stdin-only; secrets file is local-only `0600`.
- Local proxy stays loopback-only. Provider endpoints are constants: OpenCode Go `https://opencode.ai/inference/go/openai/v1/chat/completions` and `https://opencode.ai/inference/go/v1/usage` (legacy `/zen/go/v1/usage` fallback); Command Code `https://api.commandcode.ai/provider/v1/chat/completions` and control plane `/alpha/...`.
- Existing Codex rotation, `/v1/responses`, `cc-switch-chatgpt`, and `codex-cli` commands remain unchanged.
- v1 protocol scope is OpenAI Chat Completions only (`/rolling/v1/chat/completions`, `/rolling/v1/models`).
- Default floors are 5% remaining per provider/window, configurable 0–99; squeeze mode applies to a model's allowed providers; equal-volume tie-break uses headroom, exact tie uses provider order (Go first default).
- Single-provider model aliases use suffix `-cmd` / `-go`; display names include the full provider tag. Only published GOAT-eligible Command Code models supporting `/chat/completions` and paid Go text models are seeded; free-tier Go, Pro/Max-only, and `/messages`-only Claude rows are excluded.
- Automatic OpenCode sync writes only `cc-switch-rolling`, preserves comments/other providers/top-level default model, and respects persisted `syncToOpenCode` on startup. Explicit remove removes only that provider.
- Keys are validated on save/test/startup; invalid/unentitled keys disable only that provider. No direct Infisical dependency.

## Review Focus

- Secret leakage through settings/status serialization, CLI parsing/errors, logs, or OpenCode config; tests assert configured test keys never appear.
- Concurrent/dirty OpenCode config edits or JSONC comments lost during provider sync; tests cover V1/V2 sections, comments, other providers, remove-only-ours, and unchanged-config rejection.
- Duplicate output or buffering during proxy failover; tests cover pre-stream retry only, SSE passthrough, non-retryable 4xx, mid-stream errors, and Go session header stability/no leak to Command Code.
- Policy edge cases: below-floor vs truly exhausted, squeeze provider choice, equal-volume/high-headroom tie stickiness, unknown/stale windows, single-provider/only rows, 429/reset cooldowns, and malformed quota responses.
- Invalid inputs on CLI/UI/API: empty/oversized key, key passed as argv, bad provider/window/mode/percent/volume/alias, clearing the only provider model ID, and hiding all models.

---

### Task 1: Core types, files, built-in catalog, and pure routing policy

**Files:**
- Create: `src-tauri/src/services/opencode_api_rotation/types.rs`
- Create: `src-tauri/src/services/opencode_api_rotation/store.rs`
- Create: `src-tauri/src/services/opencode_api_rotation/policy.rs`
- Create: `src-tauri/src/services/opencode_api_rotation/mod.rs`
- Create: `src-tauri/src/resources/opencode_rotation_catalog.json`
- Modify: `src-tauri/src/services/mod.rs` (add `pub mod opencode_api_rotation;`)

**Interfaces:**
- `types.rs`: `ProviderId { OpencodeGo, CommandCode }` (serde `opencode-go`/`command-code`, `as_str`, `label`, `parse`); `RouteMode { Auto, GoFirst, CmdFirst, GoOnly, CmdOnly }` (serde kebab-case); `QuotaWindow { FiveHour, Weekly, Monthly }`; `WindowFloors { five_hour, weekly, monthly }` default 5 + validation 0..=99; `ProviderSettings`, `ProviderSettingsMap`; `ModelRouteConfig { alias, display_name, go_model_id, cmd_model_id, go_monthly_usd, cmd_monthly_usd, mode, visible, builtin }`; `RotationConfig { version, enabled, paused, sync_to_opencode, poll_seconds, provider_order, providers, models }` with validation; `RotationSecrets { opencode_go_key, command_code_key }`; `QuotaWindowSnapshot`, `ProviderQuotaSnapshot`, `StickyExhaustion`, `KeyState`, `ProviderState`, `SelectionReason`, `ModelLastRoute`, `OpenCodeSyncInfo`, `ProviderStatus`, `ModelStatus`, `RotationSummaryState`, `RotationStatus`.
- `store.rs`: `RotationStore { config_path, secrets_path }` with `default()` (`~/.cc-switch/opencode-rotation.json` and `opencode-rotation-secrets.json`), `new_in(dir)`, `load_config() -> Result<RotationConfig, String>`, `save_config(&RotationConfig)`, `load_secrets()`, `save_secrets(&RotationSecrets)` using `crate::config::atomic_write_private`; `builtin_models() -> Vec<ModelRouteConfig>` from embedded JSON; reconcile missing built-in aliases on load.
- `policy.rs`: `EffectiveProvider`, `evaluate_provider(id, key_usable, floors, quota, sticky, cooldown_until, now) -> EffectiveProvider`, `auto_preferred_provider(&ModelRouteConfig) -> Option<ProviderId>`, `PolicyContext { config, providers, sticky_selection, now }`, `select_route(&PolicyContext, alias, excluded) -> Result<SelectionResult, SelectionError>`, `SelectionResult { provider, upstream_model_id, reason, is_squeeze, preferred_provider }`, `SelectionError { Disabled, Paused, UnknownModel(String), NoUsableProvider(String), AllExhausted(String), MissingUpstreamModel(String), InvalidConfig(String) }`.
- Embedded catalog: 24 confirmed shared rows from the spec table, 3 paid Go-only paid rows (`claude-haiku-5-5-go`, `longcat-2.5-go`, `gemini-4-argon-go`), and GOAT-listed `/chat/completions` Command Code-only rows generated from the documented GOAT model list forced to `-cmd`, locked `cmd-only`, with `(Command Code only)` suffix; all unique aliases, nonempty IDs, and `builtin: true`.

- [ ] **Step 1: Create the catalog seed and core types**

Generate `opencode_rotation_catalog.json` from the published model data (shared table in spec; GOAT plan table rows matched by display name to `/provider/v1/models` entries with `/chat/completions`, excluding shared IDs/messages-only/decision models; Go `/models` paid chat entries not shared). Include `mode: "auto"` for shared rows, `"go-only"`/`"cmd-only"` for single-provider rows, values for `goMonthlyUsd`/`cmdMonthlyUsd` where published, and display names with provider tags. Implement the serde types/defaults/validation above.

- [ ] **Step 2: Implement store and inventory tests**

Write tests in `store.rs`:
- `default_config_has_shared_and_single_provider_models` (assert GLM-5.3 shared Auto, `glm-5.2-cmd` cmd-only, `longcat-2.5-go` go-only, no duplicate aliases, `-cmd` rows have no Go ID, `-go` rows have no Command Code ID).
- `config_round_trip_and_catalog_reconciliation_adds_new_builtins` (tempdir; save/load preserves edits; missing builtin alias appended without overwriting existing).
- `secrets_save_uses_private_permissions` (Unix `mode & 0o777 == 0o600`, key round trips, config file never contains secret key).
- `invalid_configs_are_rejected` (bad floors, duplicate aliases, missing IDs, wrong locked mode, bad volume/order/poll).
Run via GitHub workflow after Task 2 fixtures compile; locally review test names/logic.

- [ ] **Step 3: Implement pure policy and tests**

Write `policy.rs` with the spec selection algorithm:
- `evaluate_provider`: known windows only; floor block is soft; `exhausted`/sticky/remaining<=0/active cooldown blocks normal and squeeze; unknown windows don't block; normal headroom = min `(remaining - floor)`, squeeze headroom = min `remaining`; sticky exhaustion respects `now < until`; `exhausted_until` from blocking windows.
- `select_route`: disabled/paused errors; allowed providers from model IDs + mode; excluded providers removed; normal selection for Auto (higher published volume, equal = sticky current if eligible else higher headroom then provider order), GoFirst/CmdFirst, GoOnly/CmdOnly; if no normal candidates, squeeze over squeeze-eligible allowed providers by highest squeeze headroom with mode/provider-order tie; missing upstream ID error; unknown alias error.
- Tests: `auto_prefers_higher_published_volume`, `equal_volume_uses_sticky_current_then_headroom_then_provider_order`, `go_first_and_cmd_first_fallback_when_preferred_not_normal`, `go_only_and_cmd_only_never_fallback`, `below_floor_provider_is_skipped_when_other_is_normal`, `both_below_floor_enters_squeeze_and_picks_most_headroom`, `single_provider_row_uses_squeeze_when_below_floor`, `truly_exhausted_or_cooldown_provider_is_not_squeezed`, `unknown_windows_do_not_block_and_missing_volume_falls_back`, `disabled_paused_unknown_alias_and_missing_upstream_model_errors`.

- [ ] **Step 4: Commit**

```bash
git add src-tauri/src/services/opencode_api_rotation src-tauri/src/resources/opencode_rotation_catalog.json src-tauri/src/services/mod.rs
git commit -m "feat: add OpenCode rotation types, catalog, and routing policy"
```

---

### Task 2: Quota adapters and current OpenCode Go usage endpoint

**Files:**
- Create: `src-tauri/src/services/opencode_api_rotation/quota.rs`
- Modify: `src-tauri/src/services/coding_plan.rs` (use documented Go usage URL with legacy fallback; preserve existing tests)

**Interfaces:**
- `quota.rs`: `QuotaFetchOutcome { Success(ProviderQuotaSnapshot), AuthError { state: KeyState, message: String }, Error(String) }`; `fetch_provider_quota(ProviderId, &str) -> QuotaFetchOutcome`; `parse_opencode_go_usage(&Value, now: i64) -> Result<ProviderQuotaSnapshot, String>`; `parse_command_code_quota(&Value, Option<&Value>, &Value, now: i64) -> Result<ProviderQuotaSnapshot, String>`.
- Quota HTTP uses `crate::proxy::http_client::get()` with 15s request timeout, Bearer auth, `Accept: application/json`; no key logging; errors truncated/bounded.
- Go: GET current `/inference/go/v1/usage`; only on 404 try legacy `/zen/go/v1/usage`; 401→`AuthError InvalidAuth`; 403→`AuthError NoEntitlement`; parse rolling/weekly/monthly percent/status/resetsAt (ISO/epoch ms), exhausted when rate-limited or remaining<=0, percent 0 drops placeholder reset.
- Command Code: root `https://api.commandcode.ai` control plane: `/alpha/whoami?limits=1`, `/alpha/billing/credits`, `/alpha/billing/subscriptions`, `/alpha/usage/summary` (orgId/since params); 401→InvalidAuth; 403→NoEntitlement; parse `windowLimits.fiveHour/weekly` used/cap/resetAt (only when `limited=true`), monthly from plan `monthlyCredits` vs `summary.totalCost` (exclude purchased/free extras from plan allowance; period end from subscription), block known non-API plans (`go`, `individual-go`, `provider`, `free`, suffix `-go`) as NoEntitlement.

- [ ] **Step 1: Write parser outcome tests**

Tests in `quota.rs`:
- `parses_opencode_go_three_windows_and_placeholder_reset` (ok percent/reset ISO, rate-limited exhausted, percent 0 keeps resets_at None).
- `opencode_malformed_becomes_error_not_empty_snapshot`.
- `parses_command_code_goat_limited_windows_and_monthly_without_extra_credits` (used 4/14, 12/35 reset times; monthly spent vs monthlyCredits; purchased/free excluded).
- `command_code_unlimited_omits_rolling_windows_and_exposes_monthly`.
- `command_code_missing_credits_or_total_cost_is_error`.
- `command_code_go_provider_plan_is_no_entitlement` (known blocked plan IDs; `individual-goat` passes).
- `invalid_or_missing_percent_is_skipped_defensively`.

- [ ] **Step 2: Implement adapters and parser logic**

Implement HTTP helpers and parsers with exact status mapping and no secret leakage in error strings. Use `url::Url` query pairs for Command Code params. Update `coding_plan::query_opencode_go` to call current URL then fallback on 404, keeping existing tier tests passing.

- [ ] **Step 3: Commit**

```bash
git add src-tauri/src/services/opencode_api_rotation/quota.rs src-tauri/src/services/coding_plan.rs
git commit -m "feat: add OpenCode Go and Command Code quota adapters"
```

---

### Task 3: OpenCode provider sync and JSONC-preserving writer

**Files:**
- Create: `src-tauri/src/services/opencode_api_rotation/sync.rs`
- Modify: `src-tauri/src/opencode_config.rs`

**Interfaces:**
- `opencode_config.rs`: `pub fn sync_provider_entry(id: &str, config: &Value) -> Result<(), AppError>` choosing `OpenCodeConfigFormat::V2` when `providers` section holds `id`/`cc-switch-chatgpt` or is the only section, else V1; call `set_provider_with_format`; preserve comments/other entries. Existing `remove_provider(id)` removes only that provider ID; add pure `choose_provider_format(&Value, id)` helper tested.
- `sync.rs`: `ROLLING_PROVIDER_ID = "cc-switch-rolling"`; `proxy_base_url(port: u16) -> String`; `build_provider_config(&RotationConfig, port) -> Result<Value, String>` (`npm: @ai-sdk/openai-compatible`, `name: CC Switch Rolling`, `options { baseURL: http://127.0.0.1:<port>/rolling/v1, apiKey: cc-switch-local, setCacheKey: true }`, `models` map for visible rows with valid IDs using display names and `reasoning: true`; error if no visible models); `sync_provider_to_opencode(&RotationConfig) -> Result<(), String>` using `crate::proxy::http_client::get_proxy_port()`; `remove_provider_from_opencode() -> Result<(), String>`; `opencode_config_path_display() -> String`.

- [ ] **Step 1: Write sync tests**

Tests in `sync.rs` + `opencode_config.rs`:
- `build_provider_config_lists_visible_models_and_placeholder_key` (key placeholder only, display names/tags, hidden rows absent).
- `build_provider_config_rejects_empty_visible_catalog`.
- `choose_provider_format_matches_existing_section` (V2 `providers` with cc-switch-chatgpt → V2; legacy `provider` → V1; both → section containing cc-switch-chatgpt/existing id; empty → V1).
- `remove_provider_entry_only_removes_rolling_id` if helper can operate on temp path; otherwise rely on existing opencode_config JSONC tests and test pure selection.

- [ ] **Step 2: Implement sync and writer helper**

Add format detection + `sync_provider_entry` to `opencode_config.rs`; implement `sync.rs`. Do not write real keys; no sync/export changes needed to DB.

- [ ] **Step 3: Commit**

```bash
git add src-tauri/src/services/opencode_api_rotation/sync.rs src-tauri/src/opencode_config.rs
git commit -m "feat: sync rolling provider into OpenCode config"
```

---

### Task 4: Rotation manager, polling, persistence, status, and public service API

**Files:**
- Create: `src-tauri/src/services/opencode_api_rotation/manager.rs`
- Modify: `src-tauri/src/services/opencode_api_rotation/mod.rs`

**Interfaces:**
- `manager.rs`: `RotationManager` owned state (store, config, secrets, quota snapshots, key states/errors, sticky exhaustion, cooldowns, sticky selections, last routes, timestamps, sync record, previous normal eligibility). Methods: `load_default()`, `new_with_store(store)`, `status(now)`, `config()`, config mutation methods, `secret_key`, `set_secret_key` / `clear_secret_key` (write secrets file), `apply_quota_success`, `apply_quota_auth_error`, `apply_quota_error`, `resolve_route(alias, excluded, now)`, `apply_failure(provider, kind, retry_after, now)`, `sync_opencode`, `remove_opencode`, `persist_and_sync`.
- `mod.rs` public service functions (sync except noted): `spawn()`, `status()`, `set_enabled(bool) -> Result<RotationStatus,String>` (async: enabling refreshes providers), `set_paused`, `set_floor(provider, window, percent)`, `set_provider_order`, `set_model_mode`, `set_model_visible`, `set_model_volume(provider, alias, Option<f64>)`, `reset_model_volume`, `update_model(alias, display_name, go_model_id, cmd_model_id)`, `set_key(provider, key)` (async, saves then validates), `clear_key`, `test_key(provider)` (async), `check_now()` (async), `sync_opencode`, `remove_opencode`, `resolve_route(alias, excluded)`, `mark_upstream_failure(provider, kind, retry_after)`, `models_for_listing()`, plus `RouteError`, `SelectedRoute`, `UpstreamFailureKind`.
- Manager holds mutex inside `OnceLock<Result<Mutex<RotationManager>, String>>`; never hold lock across quota network awaits; global wrappers read/save cleanly. Background loop polls when enabled every `poll_seconds` (fast 15s near floor/reset window), immediate startup reconcile sync when enabled&&syncToOpenCode, and immediate 429 refresh via `tokio::spawn`.
- Mutations save config then auto-sync when `sync_to_opencode` true (sync errors recorded in status, not losing save); explicit `sync_opencode`/`remove_opencode` surface errors and update record; `remove_opencode` clears flag and removes only rolling provider. Validation errors return Err and change nothing. Status never includes secrets.

- [ ] **Step 1: Write manager/status tests**

Using `tempfile` dirs and `RotationManager::new_with_store` (avoid global home):
- `status_serialization_never_contains_configured_keys` (save keys in temp secrets; status JSON lacks key values and shows configured/Untested).
- `apply_quota_success_sets_sticky_exhaustion_and_clears_after_reset` (exhausted window with reset, sticky until reset; fresh poll above floor after reset clears; before reset stays exhausted).
- `resolve_route_marks_sticky_selection_and_fallback_uses_excluded_provider` (GLM-5.3 Auto Go, GOAT-only Cmd; excluded Go returns no fallback for go-only vs fallback for shared; missing/unknown errors).
- `auth_failure_disables_only_provider_and_updates_error_without_secret`.
- `config_mutations_validate_and_persist_without_changing_on_error` (floor/mode/volume/update model constraints; locked only row mode rejected; clearing both IDs rejected).
- `remove_opencode_clears_sync_flag_and_records_removal_result` (store temp config; stub sync behavior via temp OpenCode config or assert flag/path/status; avoid touching real home if possible by injecting config? otherwise test flag/persistence).
- `rate_limit_failure_sets_bounded_cooldown_and_key_state_remains_valid`.

- [ ] **Step 2: Implement manager and public API**

Implement async refresh flow:
- `refresh_provider_quota(provider)`: lock→clone key/config; empty key sets Missing/no fetch; unlock; `quota::fetch_provider_quota`; lock→apply outcome; return.
- `check_now`/`set_enabled(true)` refresh providers with nonempty keys; background `spawn` loop polls when enabled; fast poll selection based on near-floor/reset; startup reconcile sync; status builder computes provider effective states, model statuses, auto preference, summary state, next reset, sync info/proxy base, timestamps; `proxy_running` false default filled by commands/CLI.
- `mark_upstream_failure`: auth/entitlement update key state/error; 429 sets bounded cooldown, spawns immediate refresh; server/transport records last error; all messages sanitized.
- Public wrappers parse ProviderId/QuotaWindow/RouteMode and validate inputs; `sync_opencode`/`remove_opencode` implement flag/persist/write/remove and record status; `set_secret_key` writes private secrets and sets key state Untested/clears errors; `clear_secret_key` clears runtime provider quota/cooldowns/sticky and selections.

- [ ] **Step 3: Commit**

```bash
git add src-tauri/src/services/opencode_api_rotation/manager.rs src-tauri/src/services/opencode_api_rotation/mod.rs
git commit -m "feat: add OpenCode API rotation manager and service API"
```

---

### Task 5: Local proxy `/rolling/v1` handlers, streaming, and pre-stream failover

**Files:**
- Create: `src-tauri/src/proxy/opencode_rotation.rs`
- Modify: `src-tauri/src/proxy/mod.rs` (add `pub(crate) mod opencode_rotation;`)
- Modify: `src-tauri/src/proxy/server.rs` (register GET `/rolling/v1/models` and POST `/rolling/v1/chat/completions`)

**Interfaces:**
- Handlers: `handle_rolling_models(request)` returning OpenAI-style list for visible models (`id`, `object`, `created`, `owned_by`, `name`, display/provider metadata); `handle_rolling_chat_completions(State/Request)` reads JSON body, resolves alias through service, attempts upstream with `resolve_route(alias, excluded)`, streams raw upstream 2xx responses, returns consistent OpenAI error envelopes mapped from `RouteError` (400 unknown model, 503 disabled/paused, 429/503 exhausted, 502 upstream/no usable key).
- Internal testable helpers: `build_upstream_request_body(&Value, alias, upstream_id)`; `go_session_id(headers, body) -> String` (client `x-opencode-session` first, stable SHA-256 conversation fingerprint from system/first user message stripping cache_control, else generated id); `classify_upstream_error(ProviderId, status, headers, body) -> UpstreamFailureClass` with `RetryableAuth`, `RetryableRateLimit`, `RetryableServerOrTransport`, `NonRetryable`; `send_upstream_attempt(client, url, provider, key, body, session) -> Result<Response, reqwest::Error>`; `streaming_response(Response) -> Response`; `error_response(status, code, message, retry_after)`.
- Upstream headers: Bearer key, Content-Type JSON, preserved safe Accept or default, User-Agent `cc-switch-opencode-rotation/1.0`, Go `x-opencode-session`; never forward incoming client auth/Go session to Command Code; strip hop-by-hop/content-length from response headers; SSE streamed with `Body::from_stream(bytes_stream)` unbuffered.
- Retry policy: on transport error or retryable status before 2xx commit, mark failure via service, rerun `resolve_route(alias, &[failed])`; at most two attempts; do not retry 400/413/422/content-policy/region/ZDR; non-retryable upstream error returns upstream-style error; first 2xx commits stream/non-stream and never retries mid-stream. 429 parses Retry-After seconds; zero/invalid capped.

- [ ] **Step 1: Write handler/helper tests**

Tests in `proxy/opencode_rotation.rs`:
- `rewrites_only_model_alias_and_preserves_request_fields` (stream/tools/messages unchanged).
- `go_session_is_stable_across_turns_and_prefers_client_header` (system + first user stable when later messages added; explicit header wins; no cache_control sensitivity; no session sent to Command Code).
- `classifies_retryable_and_non_retryable_errors` (Go 401/403 EntitlementError/429/5xx vs 400; Command Code 401/429/5xx/upgrade_required vs content_policy_refused/model_region_unavailable/400/413).
- `mock_upstream_streams_sse_and_non_stream_passthrough` (local mock TCP server returns SSE chunks; `send_upstream_attempt` + `streaming_response` body matches, no buffering helper; non-stream JSON matches).
- `pre_stream_failover_retries_backup_once_and_mid_stream_does_not` (test helper simulating attempt loop with two mock URLs/providers; primary 429/secondary success; primary 400 no retry; 200 streaming body error yields single attempt).
- `error_envelope_has_openai_shape_without_secrets`.
- `rolling_routes_are_registered` if ProxyServer test-accessible without hitting global home state? Keep handler logic tests sufficient; routes added to server listing checked by code review/CI compile.

- [ ] **Step 2: Implement handlers and routes**

Implement helper functions and main handlers using `crate::services::opencode_api_rotation`; use `crate::proxy::http_client::get()` for production and allow helper injection of client/URLs for mock tests; strip headers with existing `response_processor::strip_hop_by_hop_response_headers` plus content-length; read error bodies bounded/truncated; update `server.rs` routes near existing OpenAI routes.

- [ ] **Step 3: Commit**

```bash
git add src-tauri/src/proxy/opencode_rotation.rs src-tauri/src/proxy/mod.rs src-tauri/src/proxy/server.rs
git commit -m "feat: add rolling v1 proxy routes with streaming failover"
```

---

### Task 6: Tauri commands, app startup, and local CLI group

**Files:**
- Create: `src-tauri/src/commands/opencode_rotation.rs`
- Modify: `src-tauri/src/commands/mod.rs` (`mod opencode_rotation; pub use opencode_rotation::*;`)
- Modify: `src-tauri/src/lib.rs` (spawn rotation background task in setup; register all invoke commands)
- Modify: `src-tauri/src/main.rs` (Unix `api-rotation` CLI intercept)
- Modify: `src-tauri/src/local_cli.rs` (request parsing, socket handler action mapping, stdin-only key path, tests)

**Interfaces:**
- Tauri commands (all return `Result<RotationStatus, String>` unless noted; fill `proxy_running` using `AppState.proxy_service.is_running().await`):
  `get_opencode_rotation_status`, `opencode_rotation_set_enabled(enabled)`, `opencode_rotation_set_paused(paused)`, `opencode_rotation_check_now`, `opencode_rotation_set_key(provider, api_key)`, `opencode_rotation_clear_key(provider)`, `opencode_rotation_test_key(provider)`, `opencode_rotation_set_floor(provider, window, percent)`, `opencode_rotation_set_provider_order(order)`, `opencode_rotation_set_model_mode(alias, mode)`, `opencode_rotation_set_model_visible(alias, visible)`, `opencode_rotation_set_model_volume(provider, alias, monthly_usd: Option<f64>)`, `opencode_rotation_reset_model_volume(provider, alias)`, `opencode_rotation_update_model(alias, display_name, go_model_id: Option<String>, cmd_model_id: Option<String>)`, `opencode_rotation_sync_opencode`, `opencode_rotation_remove_opencode`.
- `local_cli.rs`: `parse_api_rotation_args(&[String]) -> Result<ApiRotationCliRequest, String>` requiring `--stdin` and no positional key for `key set`; `run_api_rotation(args) -> i32` reads stdin only for key-set, trims/rejects empty/oversize, sends `{"op":"api-rotation", ...}` line to socket; server handles actions: `status`, `check [provider]`, `enable`, `disable`, `pause`, `resume`, `key set ... --stdin`, `key clear`, `key test`, `floor set <provider> <five-hour|weekly|monthly> <percent>`, `priority set <p1> <p2>`, `volume list|set|reset`, `model list [--all|--shared|--cmd-only|--go-only]`, `model show <alias>`, `model mode set <alias> <mode>`, `model visible set <alias> <bool>`, `sync`, `remove-opencode`. Status responses fill `proxy_running` via app state; errors never include key; unknown/invalid args exit non-zero.
- `main.rs`: intercept first arg `api-rotation` alongside existing `codex-cli` under `#[cfg(unix)]`.

- [ ] **Step 1: Write CLI/command tests**

In `local_cli.rs` tests:
- `api_rotation_args_map_to_socket_requests` (status/enable/floor/volume/model/mode/priority/sync/remove).
- `key_set_requires_stdin_and_never_embeds_key_in_args` (reject `key set opencode-go value`, accept `--stdin` marker; parser result contains no key value; invalid provider/empty/oversize errors).
- `invalid_api_rotation_cli_commands_are_rejected` (bad provider/window/mode/percent/non-bool/missing args/extra args).
- existing `rotation_probe_arguments_map_to_socket_requests` still passes; ensure `codex-cli` request parsing unchanged.
Service/manager tests cover command validation; frontend tests cover UI invocation.

- [ ] **Step 2: Implement Tauri commands, startup spawn, and CLI handler**

Commands call service functions and patch `proxy_running`; for async service functions await; for sync ones wrap. Register all invoke names in `lib.rs`; call `crate::services::opencode_api_rotation::spawn();` near codex rotation spawn (after AppState manage; no AppHandle needed unless used). Implement CLI parser/runner and `response` `"api-rotation"` dispatch with `tauri::async_runtime::block_on` for async service functions; ensure existing `codex-cli` usage/error unchanged. For key set, read stdin only in CLI process before building JSON; server never logs request/key; omit key from error/status.

- [ ] **Step 3: Commit**

```bash
git add src-tauri/src/commands/opencode_rotation.rs src-tauri/src/commands/mod.rs src-tauri/src/lib.rs src-tauri/src/main.rs src-tauri/src/local_cli.rs
git commit -m "feat: expose OpenCode rotation via Tauri commands and CLI"
```

---

### Task 7: Frontend API Rotation page, navigation, types, and tests

**Files:**
- Create: `src/lib/api/opencodeRotation.ts`
- Create: `src/components/opencode-rotation/OpenCodeRotationPage.tsx`
- Create: `src/components/opencode-rotation/ModelRoutingTable.tsx`
- Modify: `src/types.ts` (add rotation types)
- Modify: `src/lib/api/index.ts` (export `opencodeRotationApi`)
- Modify: `src/lib/navigation.ts` (add `"apiRotation"` to `GlobalPage` and `GLOBAL_PAGES`)
- Modify: `src/components/shell/Sidebar.tsx` (add API Rotation global item with lucide icon, label `t("nav.apiRotation")`)
- Modify: `src/App.tsx` (lazy import + global page switch case `apiRotation`)
- Modify: `src/i18n/locales/en.json`, `ja.json`, `tr.json`, `zh.json`, `zh-TW.json` (add `nav.apiRotation`)
- Create: `tests/components/OpenCodeRotationPage.test.tsx`

**Interfaces:**
- Types in `src/types.ts`: `OpenCodeProviderId = "opencode-go" | "command-code"`, `OpenCodeRouteMode = "auto" | "go-first" | "cmd-first" | "go-only" | "cmd-only"`, `OpenCodeQuotaWindow`, `OpenCodeProviderSettings`, `OpenCodeModelConfig`, `OpenCodeProviderQuota`, `OpenCodeProviderStatus`, `OpenCodeModelStatus`, `OpenCodeRotationConfig`/`OpenCodeSyncInfo`, `OpenCodeRotationStatus` mirroring backend camelCase fields (`keyConfigured`, `keyState`, `keyError`, `floors`, `quota`, `normalEligible`, `squeezeEligible`, `normalHeadroom`, `squeezeHeadroom`, `state`, `exhaustedUntil`, `cooldownUntil`, `priority`, `autoPreferredProvider`, `routeOnly`, `lastRoute`, `opencodeSync`, `summaryState`, `proxyRunning`, etc.).
- `opencodeRotationApi` methods from Task 6 command wrappers (`status`, `setEnabled`, `setPaused`, `checkNow`, `setKey`, `clearKey`, `testKey`, `setFloor`, `setProviderOrder`, `setModelMode`, `setModelVisible`, `setModelVolume`, `resetModelVolume`, `updateModel`, `syncOpenCode`, `removeOpenCode`).
- Page: `OpenCodeRotationPage` renders `AppPageHeader` with title from `nav.apiRotation`; status polling every ~3s; header controls (enabled Switch, Pause/Resume, Check now); provider cards (masked password key input + Save & test/Clear/Test actions, floors inputs per window, quota meters 5h/weekly/monthly with remaining %, reset countdown/state, key/proxy/sync errors); model table (search, filter all/shared/cmd-only/go-only, columns alias/display/IDs/volumes/auto preference badge/mode select/visible Switch/last route; inline blur save volume, reset volume, advanced display-name/ID edit row); OpenCode sync card (path/base URL/synced status, Sync now, Remove from OpenCode, error). Use existing `Button`, `Input`, `Switch`, `Badge`, layout classes; no keys echoed after save; proxy stopped warning visible.
- `ModelRoutingTable` receives `models`, `busy`, callbacks (`onModeChange`, `onVisibleChange`, `onVolumeChange`, `onVolumeReset`, `onUpdateModel`); pure helper `formatAutoPreference` exported/tested.

- [ ] **Step 1: Write frontend tests**

`tests/components/OpenCodeRotationPage.test.tsx` (mock `react-i18next` like SidebarToday, mock `@/lib/api`, mock AppPageHeader if needed? Render page with mocked status promise):
- `renders_provider_meters_and_model_catalog` (GLM-5.3 $200/$60 shows Go preference; GLM-5.3 Flash $60/$100 shows Command Code; `-cmd`/`-go` rows show route-only labels and disabled/locked mode).
- `key_input_is_write_only_and_calls_set_key_without_rendering_secret` (input type=password; type key; click Save & test; API called with provider/key; after rerender status still only `configured`; key not in document; input cleared).
- `enable_pause_check_and_sync_controls_call_api` (mocks invoked).
- `model_filter_search_and_mode_visibility_actions_call_api` (filter `-cmd`, search `glm`, change mode, toggle visibility; assert calls/payloads).
- `shows_proxy_warning_and_sync_error` (status proxyRunning false / sync error text visible).
- `formatAutoPreference` cases (Go ratio, Command Code ratio, tie headroom, route-only).

- [ ] **Step 2: Implement types/API/navigation/page/table**

Wire ADD navigation + sidebar + App switch and locale keys; implement components with status polling cleanup, busy state and error display; preserve key field draft only in local state; use `key`-based defaultValue controls so polling doesn't disrupt typing; call API on actions then update status from response. Ensure TypeScript types compile and no unused imports.

- [ ] **Step 3: Run local frontend checks**

Run via `opencode-build` if needed: `opencode-build pnpm typecheck`, `opencode-build pnpm test:unit --run tests/components/OpenCodeRotationPage.test.tsx`, `opencode-build pnpm format:check`, `opencode-build pnpm build:renderer`. Fix all failures. Commit.

```bash
git add src/lib/api/opencodeRotation.ts src/components/opencode-rotation src/types.ts src/lib/api/index.ts src/lib/navigation.ts src/components/shell/Sidebar.tsx src/App.tsx src/i18n/locales tests/components/OpenCodeRotationPage.test.tsx
git commit -m "feat: add API Rotation settings page"
```

---

### Task 8: Runner verification, CI test coverage, and final checks

**Files:**
- Modify: `.github/workflows/linux-vps-build.yml` (add `cargo test --manifest-path src-tauri/Cargo.toml --release --lib services::opencode_api_rotation::` and `cargo test --manifest-path src-tauri/Cargo.toml --release --lib proxy::opencode_rotation::` before build, keeping existing rotation policy test)

- [ ] **Step 1: Update workflow and self-review diff**

Add test steps to the Linux VPS build job; inspect `git diff --stat` and ensure no real keys/secrets in repo, only `cc-switch-local` placeholder, and spec/plan files committed. Verify `local_cli` stdin-only tests and secret-serialization tests exist.

- [ ] **Step 2: Run frontend checks and push branch**

Run `opencode-build pnpm typecheck`, `opencode-build pnpm test:unit`, `opencode-build pnpm format:check`, `opencode-build pnpm build:renderer`; fix failures. Commit workflow/fixes. Push branch `git push -u origin feat/opencode-api-rotation`. Trigger `.github/workflows/linux-vps-build.yml` via `gh workflow run` on branch (or draft PR) and inspect failed logs; iterate until Rust tests/build pass. Remember no local cargo/rustc.

- [ ] **Step 3: Final verification and report**

Confirm branch clean, commits pushed, workflow Linux artifact/tests green and frontend checks green; report commit/workflow run URL, test evidence, and remaining live-key verification items (actual OpenCode Go/Command Code keys, live quota shapes, GOAT eligibility of candidate models, end-to-end smoke once keys exist). Do not deploy binary without required safeguards/owner-approved path.

```bash
git add .github/workflows/linux-vps-build.yml
git commit -m "ci: test OpenCode API rotation on Linux runner"
git push
```
