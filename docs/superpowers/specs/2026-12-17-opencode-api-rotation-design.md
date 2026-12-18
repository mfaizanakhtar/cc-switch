# OpenCode API Rotation Design

Date: 2026-12-17
Status: Proposed — awaiting owner approval
Repository: `mfaizanakhtar/cc-switch`

## Summary

Add a native **API Rotation** feature to cc-switch that combines the owner's
**OpenCode Go** and **Command Code GOAT** API subscriptions behind one local,
OpenAI-compatible OpenCode provider, `cc-switch-rolling`.

Unlike a single provider-wide waterfall, routing is decided **per model**.
Each model alias has its own policy and published monthly allowance for each
provider. The router picks the provider that gives more published volume for
that model, falls back when the provider approaches its shared quota floors,
and switches to a squeeze mode when every allowed provider is at or below its
floor. OpenCode keeps using the same model alias while cc-switch swaps the
provider, credentials, upstream model ID, and request session details.

The feature is completely separate from cc-switch's existing Codex OAuth
account rotation and `/v1/responses` routing.

A persistent global **provider lock** (`auto`, `opencode-go`, or
`command-code`) can override per-model routing when a single provider must be
used; models without a mapping for the locked provider are hidden from routing
and OpenCode sync until the lock is cleared or switched.

## Intent and Why

The owner pays for two API subscriptions and wants to maximize their combined
usage without manually switching providers in OpenCode or maintaining a
standalone router.

The two plans do not give equal volume for every model. For example:

- **GLM-5.3** is listed at **$200/month** on OpenCode Go versus **$60** on
  Command Code GOAT.
- **GLM-5.3 Flash** is listed at **$60/month** on OpenCode Go versus **$100**
  on Command Code GOAT.
- **DeepSeek V4.1 Flash** is **$100/month** on both.

A global priority order would ignore these per-model differences. The feature
therefore combines model-wise preference with live, provider-wide quota gates,
because both subscriptions track their rolling, weekly, and monthly usage
across all models in one shared allowance.

The owner also wants this to live natively in cc-switch with a usable UI and an
agent-friendly command surface, so published model volumes, floors, and model
policies can be inspected and adjusted without editing code or restarting the
app.

## Goals

- Let OpenCode see one provider, `cc-switch-rolling`, whose models transparently
  route to OpenCode Go, Command Code, or either provider per model.
- Expose a combined catalog: shared rolling models plus single-provider models
  marked with `-cmd` or `-go` suffixes.
- Route by published monthly allowance per model, with sticky headroom tie-break
  for equal allowances, configurable 5% floors, manual per-model modes, and
  squeeze mode when all allowed providers are at or below their floor.
- Poll both providers' quota endpoints and reflect live rolling/weekly/monthly
  meters, reset times, exhaustion, stale telemetry, and squeeze state.
- Provide a dedicated global sidebar page, **API Rotation**, with provider cards,
  live meters, model routing table, key entry, controls, and OpenCode sync.
- Automatically synchronize `cc-switch-rolling` into `opencode.json` while
  preserving comments, other providers, and the top-level default model.
- Provide a `cc-switch api-rotation ...` CLI group over the existing local Unix
  socket for agent configuration with JSON output and stdin-only key entry.
- Keep API keys local, write-only, out of logs/CLI output/arguments, out of
  `opencode.json`, and out of cloud sync or export.
- Keep Codex account rotation, `/v1/responses`, `cc-switch-chatgpt`, and all
  existing provider behavior unchanged.

## Non-Goals

- No changes to Codex OAuth account rotation, `/v1/responses`, or existing
  `cc-switch-chatgpt` behavior.
- No `/rolling/v1/responses` or `/rolling/v1/messages` endpoints in v1; this
  feature serves OpenAI Chat Completions only.
- No standalone gateway process; use cc-switch's existing local proxy server.
- No free-tier OpenCode Go models in the rolling catalog. Public docs state
  free-tier chat models are only available from inside OpenCode and other
  clients receive HTTP 403, even with a Console API key.
- No Command Code Pro/Max-only or pay-as-you-go-only models in the rotation
  catalog. Command Code Claude models that are only served on `/messages` are
  omitted from the Chat Completions catalog in v1.
- No automatic purchase, upgrade, subscription management, or paid extra-credit
  consumption on the owner's behalf.
- No direct Infisical integration inside cc-switch. Agents may retrieve a secret
  from Infisical and pipe it to the CLI's stdin command.
- No database schema migration if a dedicated local config file and existing
  provider/config mechanisms suffice.

## Constraints

- cc-switch runs as a native Tauri app on the owner's Linux VPS and other
  platforms; the feature should stay self-contained and portable.
- The local proxy listens only on loopback (`127.0.0.1`, default port `15721`).
  Do not expose the rolling endpoint externally.
- Never run `cargo build`, `cargo test`, `cargo check`, `tauri build`, or any
  `rustc` invocation on the VPS host. Rust checks/builds run through the GitHub
  `linux-vps-build.yml` runner/artifact workflow.
- Never put credentials in Discord, logs, CLI arguments, command output,
  `opencode.json`, or committed files.
- The current Chrome session is signed out of OpenCode Console and Command Code
  Studio. Public docs/catalogs were verified on 2026-12-17, but live key and
  subscription entitlement verification is a post-key implementation task.
- Command Code's quota control-plane endpoints are undocumented `/alpha` routes
  currently used by cc-switch's coding-plan queries; keep their parsing isolated
  and add live-key verification.

## Verified External API Facts

Checked in the browser and via the public model endpoints on 2026-12-17.

### OpenCode Go

- Docs: `https://opencode.ai/docs/console/go`,
  `https://opencode.ai/docs/console/harnesses`,
  `https://opencode.ai/docs/console/api/inference`,
  `https://opencode.ai/docs/console/api/models`.
- API gateway base: `https://opencode.ai/inference/go`.
- OpenAI Chat Completions:
  `POST https://opencode.ai/inference/go/openai/v1/chat/completions`.
- Auth: `Authorization: Bearer <OpenCode Console API key>`.
- Requires a non-generic client user agent and a stable per-conversation
  `x-opencode-session` header. Verified: a request without the session header
  returns `400 MissingSessionID`; with a session header but no key it returns
  `401`.
- Documented usage endpoint:
  `GET https://opencode.ai/inference/go/v1/usage` with Bearer auth.
  Response shape:
  `{ "usage": { "rolling": {...}, "weekly": {...}, "monthly": {...} } }`,
  each with `status` (`ok` or `rate-limited`), `percent` (used, 0–100), and
  `resetsAt` (ISO-8601). The 5-hour window starts on first use; weekly resets
  Monday 00:00 UTC; monthly resets on the billing cycle.
- Public models: `GET https://opencode.ai/inference/go/v1/models` returns 37
  entries, including text models and metadata under `go.monthly_usage.go`
  (monthly allowance in USD when using that model exclusively), capabilities,
  limits, and native API details. Console translates text models across API
  families, so every paid Go text model can be called through OpenCode's OpenAI
  Chat Completions gateway.
- Existing cc-switch code queries legacy `/zen/go/v1/usage`; use the documented
  `/inference/go/v1/usage` endpoint, with a fallback to the legacy path if the
  current route disappears or returns an unexpected 404.
- 401 means invalid key; 403 with `EntitlementError` means valid key without an
  active Go subscription.

### Command Code

- Docs: `https://commandcode.ai/docs/provider`,
  `https://commandcode.ai/docs/plans/goat`,
  `https://commandcode.ai/docs/resources/usage-limits`,
  `https://commandcode.ai/docs/resources/pricing-limits`.
- GOAT plan is $10/month plus processing fee and current docs explicitly include
  Provider API access. Base: `https://api.commandcode.ai/provider/v1`.
- OpenAI Chat Completions:
  `POST https://api.commandcode.ai/provider/v1/chat/completions`.
- Models: `GET https://api.commandcode.ai/provider/v1/models` is public and
  returns 112 entries. Each has prefixed IDs (e.g.
  `deepseek/deepseek-v4.1-flash`), display `name`, context length, and
  `supported_endpoints`; 100 entries support `/chat/completions`. Claude models
  are `/messages` only.
- Auth: `Authorization: Bearer <Command Code API key>`; the same key works for
  CLI and Provider API.
- GOAT usage limits are shared credit windows: 5-hour cap up to $20 / 14
  credits, weekly cap up to $50 / 35 credits, monthly up to $100 depending on
  the model's monthly credits. Windows roll from first request and reset after
  5 hours / 7 days. Per-model monthly credits are published in the GOAT plan
  table (for example GLM-5.3 $60, GLM-5.3 Flash $100, DeepSeek V4.1 Flash
  latest $100, DeepSeek V4.1 Flash Fast $45).
- Quota polling in cc-switch uses undocumented control-plane routes on
  `https://api.commandcode.ai`: `/alpha/whoami?limits=1`,
  `/alpha/billing/credits`, `/alpha/billing/subscriptions`, and
  `/alpha/usage/summary`, parsing `windowLimits.fiveHour` / `weekly` plus
  monthly credits from `/alpha/usage/summary`. This parsing already exists in
  `src-tauri/src/services/coding_plan.rs` and must be verified with a live GOAT
  key.
- Error codes in docs include 401 authentication_error, 403
  upgrade_required, 403 model_region_unavailable / content_policy_refused /
  upstream_refused, 429 rate_limit_error, and 502/503/5xx upstream failures.
- Model ID caveat: OpenCode Go exposes `deepseek-v4.1-flash` as "DeepSeek V4.1
  Flash 1214"; Command Code's public list exposes
  `deepseek/deepseek-v4.1-flash` as "DeepSeek V4.1 Flash (latest)". The catalog
  is editable/mappable, and live verification should check whether GOAT exposes
  a pinned 1214 alias.

## Decisions Confirmed With Owner

1. **Native cc-switch feature, separate from Codex.** Add a dedicated global
   sidebar page named **API Rotation** (not inside Codex settings). Rotation
   state, engine, UI, and commands remain separate from
   `codex_account_rotation.rs` and `/v1/responses`.

2. **Single OpenCode provider and combined catalog.** Add provider ID
   `cc-switch-rolling` with a local placeholder API key. OpenCode sees a combined
   catalog: shared models (no suffix) plus Go-only models suffixed `-go` and
   Command Code-only models suffixed `-cmd`. Display names include
   `(OpenCode Go only)` / `(Command Code only)` so ownership is obvious.
   Single-provider rows are locked to their only provider. Only published
   GOAT-eligible Command Code models supporting `/chat/completions` and paid
   OpenCode Go text models are included. Built-in eligibility comes from the
   published GOAT plan list plus the public model catalogs.

3. **Per-model policy modes.** Every model row supports `auto`, `go-first`,
   `cmd-first`, `go-only`, and `cmd-only`. Single-provider rows are locked to
   their only provider. `go-only` and `cmd-only` rows do not fall back to the
   other provider. `auto`, `go-first`, and `cmd-first` allow fallback when the
   preferred/allowed provider is unavailable.

4. **Published volumes are editable data.** Each model row stores a published
   monthly allowance in USD for OpenCode Go and Command Code. The UI and CLI can
   edit and reset these values; an external agent can update them through the
   CLI command group. Built-in values come from a seeded snapshot; there is no
   brittle automated scraping of Command Code docs.

5. **Auto preference uses published monthly volume.** For a shared model,
   `auto` prefers the provider with the larger published monthly allowance.
   Equal allowances are a tie and use remaining shared headroom. An exact
   headroom tie uses the configured provider order, default OpenCode Go first.

6. **Floors default to 5% remaining and are configurable.** Each provider has a
   floor for 5-hour, weekly, and monthly windows, defaulting to 5% remaining and
   configurable per window. Normal mode uses only providers whose known windows
   are all above their floor.

7. **Tie-break is sticky headroom.** For equal-allowance models, compare
   remaining shared headroom (the weakest window across 5-hour, weekly,
   monthly). Keep the current provider sticky while it remains eligible rather
   than flipping on every poll; re-evaluate on eligibility/reset changes.

8. **Squeeze mode.** Confirmed: when no allowed provider for a model is above
   its floor, but at least one allowed provider still has remaining quota above
   zero, do not fail while quota is left. Route to the provider with the most
   usable remaining headroom (priority order on exact tie) until a provider
   resets above floor, actual exhaustion is confirmed, or all allowed providers
   are truly exhausted. A truly exhausted provider is sticky-exhausted until its
   reset or reports zero remaining/rate-limited. This applies to the set of
   allowed providers for the row, including single-provider rows.

9. **Automatic OpenCode sync.** Enabling rotation or changing the visible model
   catalog/settings automatically creates/updates only the `cc-switch-rolling`
   provider in `opencode.json` (preserving comments, other providers, and the
   top-level default model). Pausing or disabling does not silently remove it.
   A separate **Remove from OpenCode** action removes only that provider.

10. **Local protected key storage.** Keys are entered in masked, write-only UI
    fields or via stdin-only CLI commands, stored in a local-only secrets file
    under `~/.cc-switch/` with `0600` permissions, excluded from cloud sync,
    export, logs, CLI output, arguments, and `opencode.json`. No direct
    Infisical coupling. Saving/testing validates auth and entitlement; invalid
    or unentitled keys make that provider unavailable with a clear error.

11. **Agent-facing CLI group.** Add `cc-switch api-rotation ...` through the
    existing local Unix socket/CLI mechanism. Commands update the same backend
    state as the UI and return JSON. Keys are stdin-only.

12. **Protocol scope for v1.** Expose OpenAI Chat Completions at
    `/rolling/v1/chat/completions` and model listing at `/rolling/v1/models` on
    the existing local proxy. No Responses or Messages routes in v1.

## Architecture

```text
OpenCode provider cc-switch-rolling
  -> http://127.0.0.1:<proxy-port>/rolling/v1/chat/completions
       -> cc-switch local proxy route
            -> OpenCode API rotation engine
                 - resolve alias + per-model mode + allowed providers
                 - apply forced/paused state and shared quota gates
                 - select provider (normal or squeeze)
                 - rewrite upstream model ID
                 - inject provider key; Go adds User-Agent + stable x-opencode-session
            -> OpenCode Go /inference/go/openai/v1/chat/completions
            -> Command Code /provider/v1/chat/completions
            <- stream/non-stream response back to OpenCode
            <- pre-stream failover to other allowed provider when needed

API Rotation page / cc-switch api-rotation CLI
  -> same backend manager / config / runtime status
  -> Tauri commands or local Unix socket requests
  -> auto-sync cc-switch-rolling provider in opencode.json

Background poller
  -> OpenCode Go usage endpoint
  -> Command Code /alpha quota endpoints
  -> in-memory quota snapshots, sticky exhaustion, status updates
```

### Components to add or touch

- **Rotation policy and runtime** (new module(s) under
  `src-tauri/src/services/opencode_api_rotation*`):
  - Pure, testable selection/floor/squeeze/exhaustion policy independent of
    Tauri and network I/O.
  - Runtime manager holding quota snapshots, key states, sticky exhaustion,
    per-model sticky provider selection, forced override, last route/fallback
    status, and last errors.
  - Background poller and immediate refresh hooks (startup, save/test, check
    now, 429, reset boundaries, near-floor fast polling).
- **Quota adapters**:
  - OpenCode Go adapter using documented current usage URL, with legacy URL
    fallback where appropriate; parse `rolling`, `weekly`, `monthly`,
    `status`, `percent`, and `resetsAt`.
  - Command Code adapter reusing the existing `/alpha` parsing logic or
    extracting shared typed quota helpers from `coding_plan.rs`; keep parsing
    fixtures and isolate the undocumented response shape.
- **Local proxy**:
  - Register `/rolling/v1/chat/completions` and `/rolling/v1/models` in
    `src-tauri/src/proxy/server.rs`; keep existing routes untouched.
  - Add handler/forwarding code for model alias resolution, provider request
    rewrite, streaming passthrough, error classification, and pre-stream
    failover.
  - Reuse the existing conversation-fingerprint/session-header logic used for
    opencode.ai upstreams in `forwarder.rs` (extract shared helper if clean)
    or implement equivalent stable session derivation for Chat Completions.
- **Local persistence**:
  - Non-secret rotation config/model catalog under the app config directory,
    e.g. `~/.cc-switch/opencode-rotation.json`.
  - Separate local-only secrets file, e.g.
    `~/.cc-switch/opencode-rotation-secrets.json`, `0600`, atomic writes;
    never included in frontend/status serialization.
- **OpenCode sync**:
  - Use/extend the existing `opencode_config.rs` JSONC-preserving writer logic
    to write only `cc-switch-rolling` in the same section/format style as the
    current provider config (support existing V1 `provider` and V2 `providers`
    layout), without touching other entries or top-level `model`.
- **Tauri commands and frontend**:
  - Commands for status, config/model updates, key set/clear/test, enable,
    disable, pause, resume, check now, forced override, sync/remove OpenCode.
  - New global page in navigation/sidebar/App switch and API/types/i18n files.
- **Local CLI**:
  - Extend `src-tauri/src/main.rs` and `local_cli.rs` for the
    `api-rotation` command group; leave `codex-cli` commands untouched.

## Configuration and Persistence

### Non-secret config

Illustrative shape (exact serialization is a builder choice):

```json
{
  "version": 1,
  "enabled": false,
  "paused": false,
  "syncToOpenCode": true,
  "pollSeconds": 60,
  "providerOrder": ["opencode-go", "command-code"],
  "providers": {
    "opencode-go": {
      "floors": { "fiveHour": 5, "weekly": 5, "monthly": 5 }
    },
    "command-code": {
      "floors": { "fiveHour": 5, "weekly": 5, "monthly": 5 }
    }
  },
  "models": [
    {
      "alias": "glm-5.3",
      "displayName": "GLM-5.3",
      "goModelId": "glm-5.3",
      "cmdModelId": "zai-org/GLM-5.3",
      "goMonthlyUsd": 200,
      "cmdMonthlyUsd": 60,
      "mode": "auto",
      "visible": true,
      "builtin": true
    }
  ]
}
```

- Providers are fixed to OpenCode Go and Command Code; upstream base URLs are
  constants, not user-editable, preventing accidental key exfiltration or SSRF.
- Floors are percentages 0–99 (or an equivalently validated range), default 5,
  editable per provider per window.
- `providerOrder` determines tie-break only; default Go then Command Code.
- Model rows contain alias, display name, optional provider model IDs, optional
  published monthly allowances, mode, visibility, and built-in/custom source
  metadata. Single-provider rows have one model ID `null` and a locked mode.
- Runtime state (quota snapshots, sticky exhausted deadlines, sticky selections,
  current squeeze/normal state, last route/fallback, errors) lives in memory and
  is rebuilt by polling after restart; no secrets in runtime status output.

### Secrets

- Separate local-only file containing only provider keys and non-sensitive
  metadata (configured timestamp/last validation status), mode `0600`, atomic
  write, directory protected like other cc-switch config.
- Never serialize into `get_settings`, rotation status, CLI JSON, or
  `opencode.json`.
- Never log authorization headers, request headers, key values, or raw env/CLI
  input. Ensure error bodies are not echoed with headers/credentials.
- Exclude the secrets file from cloud sync/export/import backup paths if those
  mechanisms traverse the config directory.

## Provider Quota Model

### Snapshot fields

For each provider:

- Windows `fiveHour`, `weekly`, `monthly`: `usedPercent`,
  `remainingPercent = 100 - usedPercent`, `resetsAt`, and status
  (`ok`, `exhausted`, `unknown`). `resetsAt` for a rolling window with 0%
  usage/placeholder time should be treated as no reset countdown, matching
  existing OpenCode Go parser behavior.
- `keyState`: missing, testing, valid, invalid-auth, no-entitlement,
  entitlement-error, error.
- `lastPolledAt`, `lastSuccessAt`, `stale`, `lastError`.

### OpenCode Go adapter

- Query documented usage endpoint with Bearer key; update existing
  `coding_plan.rs` query path to the current `/inference/go/v1/usage` with
  fallback to legacy `/zen/go/v1/usage` if needed.
- Parse each window defensively; missing/unknown windows are skipped rather than
  poisoning the entire provider.
- `status == rate-limited` counts as exhausted; `percent` clamps 0–100.
- Key test and entitlement errors: 401 invalid key; 403 with EntitlementError
  means missing Go subscription/workspace access.

### Command Code adapter

- Reuse cc-switch's existing quota logic for `/alpha/whoami?limits=1`,
  `/alpha/billing/credits`, `/alpha/billing/subscriptions`, and
  `/alpha/usage/summary`, or extract shared typed helpers used by both coding
  plan cards and rotation.
- Parse 5-hour/weekly `windowLimits` (`used`, `cap`, `resetAt`) and monthly plan
  credits/subscription period end. If `limited` is false/unreported, treat those
  windows as unknown/not enforced rather than blocked.
- Ensure extra purchased/free credits do not mask plan-floor exhaustion or
  silently authorize paid overage beyond the plan; rotation governs included
  plan quota and pauses at its floor. Document any live-key caveat discovered
  about `/alpha` fields.
- Key test should verify auth/plan entitlement without spending generation
  tokens where possible (subscription/plan metadata plus quota endpoints); show
  clear errors for 401, missing GOAT API entitlement, and network failures.
- Isolate undocumented response parsing behind fixtures and adapter functions so
  future upstream shape changes are contained.

### Polling and freshness

- Poll both providers when rotation is enabled; also on save/test/check-now,
  immediately after an upstream 429, and near reset boundaries / below-floor
  conditions. Use a reasonable default normal interval (e.g. 60s) and a faster
  near-floor/reset interval (e.g. 15s), configurable or builder-tuned with
  validation. Add backoff on repeated network errors.
- A transient quota poll failure does not delete keys or mark a previously
  valid key invalid. Keep the last known snapshot marked stale and retry.
- Quota-unknown/stale providers are flagged in the UI/status. For routing, use
  last known data when present; if a provider has never produced a numeric quota
  snapshot after key validation, treat it as eligible but quota-unknown and let
  request-time errors/failover and retries obtain data. Missing/invalid/unentitled
  keys are unavailable regardless.
- Sticky exhaustion: a confirmed exhausted window creates an exhausted-until
  reset deadline; do not clear early based on one stale reading. After the reset
  time passes, refresh/quota poll must confirm eligibility again. An upstream 429
  triggers immediate refresh; if a reset cannot be determined, apply a short
  temporary cooldown/failover and refresh, rather than blocking forever.

## Per-Model Routing Policy

### Modes

Each model row has an effective mode:

- `auto`: choose provider by published monthly allowance; ties use remaining
  headroom; sticky.
- `go-first`: prefer OpenCode Go, fallback Command Code when allowed/available.
- `cmd-first`: prefer Command Code, fallback OpenCode Go when allowed/available.
- `go-only`: only OpenCode Go is allowed; no fallback.
- `cmd-only`: only Command Code is allowed; no fallback.

Single-provider rows are locked: Go-only rows display `go-only`; Command
Code-only rows display `cmd-only`. Mode changes for shared rows take effect on
the next request (subject to sticky/runtime reset rules) and sync to OpenCode if
visibility/model settings change.

Define `allowed_providers(model)` from the mode and, if active, the global
`providerLock` restriction. A provider is usable only if its key is
valid/entitled. Missing/invalid/unentitled providers are skipped. A provider
lock is strict: it never falls back to the other provider and hides
unsupported models from the OpenCode catalog/sync without deleting their
per-model mode or visibility settings.

### Provider states and headroom

For a provider and its known quota windows:

- **Normal eligible:** key valid, not sticky-exhausted, not rate-limited, and
  every known window has `remainingPercent > floor` for that window. Unknown or
  unreported windows do not block.
- **Truly exhausted:** key invalid/missing (unavailable), sticky-exhausted until
  unconfirmed reset, rate-limited/explicit exhausted status, or any known window
  has `remainingPercent <= 0`. (A provider can be invalid for a request while
  other allowed provider is usable.)
- **Squeeze eligible:** not truly exhausted, key valid, and no known window is
  at/below zero, even if below floor.
- **Normal headroom score:** lowest across known windows of
  `(remainingPercent - floorPercent)` (higher is better); if no numeric windows,
  treat as quota-unknown and lose numeric comparisons, using provider order.
- **Squeeze headroom score:** lowest across known windows of `remainingPercent`
  (higher is better); priority/mode preference breaks exact ties.

### Selection algorithm

1. If rotation is disabled or paused, return a clear proxy error without calling
   upstream. If model alias is unknown, return a 400-style error naming the
   alias/catalog.
2. Compute allowed providers for the row, restricted by active force-provider if
   set. Keep only valid/entitled providers; if none, return a clear
   authentication/entitlement error.
3. If any allowed provider is normal-eligible:
   - `auto` with a single allowed provider: choose it.
   - `auto` with differing published monthly allowances: choose the currently
     eligible provider with the larger allowance. If its allowance is missing/
     invalid, fall back to headroom/provider order. Keep a valid sticky choice
     while it remains eligible; return to the higher-allowance provider once it
     is eligible again after reset (only switch at eligibility/reset
     transitions, not on every poll).
   - `auto` with equal allowances: choose the sticky current provider if it is
     still normal-eligible; otherwise choose the normal-eligible provider with
     the higher normal headroom score. If an exact tie, use provider order. On a
     provider eligibility/reset transition, re-evaluate headroom so reset
     capacity is used rather than stranded.
   - `go-first` / `cmd-first`: choose the preferred provider if normal-eligible;
     otherwise the other normal-eligible provider.
   - `go-only` / `cmd-only`: choose the only allowed provider if normal-eligible.
4. If no allowed provider is normal-eligible, enter **squeeze mode**:
   - Consider squeeze-eligible allowed providers (key valid, not truly
     exhausted).
   - Choose the provider with the highest squeeze headroom score; exact score
     ties use the mode's preferred provider if allowed, otherwise provider
     order.
   - Continue until a provider resets above floor and returns to normal mode, a
     provider is truly exhausted (mark sticky/retry other allowed provider), a
     policy/settings change occurs, or no squeeze-eligible provider remains.
   - If none remain, return a quota-exhausted error with each provider's reset
     time/state.
5. Record last selected provider, mode, fallback reason (e.g., preferred at
   floor, 429, auth error, squeeze), and timestamp for status/UI. The selection
   must be model-scoped while quota windows remain provider-scoped/shared.

### Forced override and pause (builder-visible behavior)

- **Pause/disable:** `/rolling/v1/models` may still list models; chat requests
  return a clear paused/disabled error and never call upstream. OpenCode config
  remains synced unless **Remove from OpenCode** is used.
- **Provider lock:** Persistent global control (Auto / OpenCode Go only /
  Command Code only), stored as `providerLock` in `opencode-rotation.json`,
  exposed in the API Rotation page and as
  `cc-switch api-rotation provider lock set <auto|opencode-go|command-code>`.
  While active it restricts allowed providers to the locked provider for every
  model that supports it; other models return a clear unavailable error and
  are excluded from `/rolling/v1/models` and OpenCode sync. Floor/squeeze/
  exhaustion logic still applies to the locked provider and never falls back to
  the other provider. Per-model modes and visibility remain stored for when
  the lock is cleared to `auto`.
- **Per-model modes** are the primary per-model routing control; changing a mode
  resets that model's sticky selection as needed on next request.

## Published Volumes and Combined Model Catalog

### Data and policy use

- Published monthly volumes are explicit per-model fields for OpenCode Go and
  Command Code, measured in USD of published monthly allowance when using that
  model exclusively. They are used for `auto` preference, displayed in UI/status,
  and editable/resettable. They are not billing calculations or live spend
  meters.
- Built-in seed is created at implementation time from the verified sources;
  no automatic doc scraping. UI/CLI edits override built-in values and persist.
  Missing/invalid volumes fall back to headroom/provider order rather than
  dividing by zero.
- UI and CLI can configure volumes and model policies. Model ID/display-name
  edits are available in the UI advanced row editing (and resync OpenCode);
  CLI volume/mode/visibility commands are the agent-facing path.

### Shared catalog seed

The verified public comparison identifies the shared paid Chat Completions
models below. Values are seeded from 2026-12-17 OpenCode Go `/models`
`go.monthly_usage.go` and Command Code GOAT plan docs; they are editable in the
feature. Gemini 4 Argon appears in the public Command Code API catalog but was
not listed in the GOAT plan's included/monthly-credits table during verification
— keep it out of the initial shared seed unless the live GOAT key confirms
entitlement, and document the result in the implementation/fixtures.

| Alias / Go ID | Command Code model ID | Go $/mo | GOAT $/mo | Display name |
|---|---|---:|---:|---|
| `deepseek-v4.1-flash` | `deepseek/deepseek-v4.1-flash` | 100 | 100 | DeepSeek V4.1 Flash 1214 |
| `deepseek-v4.1-flash-fast` | `deepseek/deepseek-v4.1-flash-fast` | 20 | 45 | DeepSeek V4.1 Flash 1214 Fast |
| `deepseek-v4-pro` | `deepseek/deepseek-v4-pro` | 15 | 20 | DeepSeek V4 Pro |
| `glm-5.3` | `zai-org/GLM-5.3` | 200 | 60 | GLM-5.3 |
| `glm-5.3-flash` | `z-ai/glm-5.3-flash` | 60 | 100 | GLM-5.3-Flash |
| `glm-5.4` | `zai-org/GLM-5.4` | 15 | 15 | GLM-5.4 |
| `kimi-k3` | `moonshotai/Kimi-K3` | 15 | 20 | Kimi K3 |
| `kimi-k3.1-pro` | `moonshotai/Kimi-K3.1-Pro` | 60 | 60 | Kimi K3.1 Pro |
| `minimax-m3` | `MiniMaxAI/MiniMax-M3` | 60 | 47 | MiniMax-M3 |
| `minimax-m3.1-flash` | `minimax/minimax-m3.1-flash` | 20 | 20 | MiniMax M3.1 Flash |
| `minimax-m4` | `minimax/minimax-m4` | 15 | 20 | MiniMax M4 |
| `mimo-v2.6-flash` | `xiaomi/mimo-v2.6-flash` | 60 | 20 | MiMo-V2.6-Flash |
| `mimo-v2.6-pro` | `xiaomi/mimo-v2.6-pro` | 15 | 20 | MiMo-V2.6-Pro |
| `hy4` | `tencent/hy4` | 60 | 20 | Hy4 |
| `hy4-flash` | `tencent/hy4-flash` | 100 | 15 | Hy4 flash |
| `step-5` | `stepfun/Step-5` | 60 | 20 | Step 5 |
| `qwen3.7-plus` | `Qwen/Qwen3.7-Plus` | 60 | 33 | Qwen3.7 Plus |
| `qwen3.8-flash` | `Qwen/Qwen3.8-Flash` | 30 | 20 | Qwen3.8 Flash |
| `qwen3.8-max` | `Qwen/Qwen3.8-Max` | 15 | 20 | Qwen3.8 Max |
| `qwen4-max` | `Qwen/Qwen4-Max` | 15 | 15 | Qwen4 Max |
| `gpt-5.6-luna` | `gpt-5.6-luna` | 15 | 20 | GPT-5.6 Luna |
| `gpt-6-luna` | `gpt-6-luna` | 15 | 20 | GPT-6 Luna |
| `grok-4.7` | `xai/grok-4.7` | 15 | 20 | Grok 4.7 |
| `muse-ember-1.1` | `meta/muse-ember-1.1` | 60 | 20 | Muse Ember 1.1 |

`gemini-4-argon` (`google/gemini-4-argon`, Go $15) is a candidate pending GOAT
live-key verification.

### Single-provider catalog

- **Command Code-only (`-cmd`):** seed from Command Code's GOAT plan "Models
  included"/monthly-credits list intersected with
  `/provider/v1/models` entries that support `/chat/completions` and are not in
  the shared set. Map docs display names to provider IDs via exact/unique names
  and keep the mapping in editable built-in data. Example aliases:
  `glm-5.2-cmd`, `qwen3.8-max-prime-cmd`, `deepseek-v4-flash-cmd`. Display names
  append `(Command Code only)`. Exclude models not documented as GOAT-included
  (Pro/Max/pay-as-you-go-only), `/messages`-only Claude models, and any
  duplicates of shared rows.
- **OpenCode Go-only (`-go`):** paid Go text models accessible through Go's
  Chat Completions gateway that are not in the shared set and not free-tier
  models; e.g. `longcat-2.5-go`, `claude-haiku-5-5-go` where verified via live
  Go key/translation. Display names append `(OpenCode Go only)`. Exclude free
  Go-tier/contributor models from rotation catalog.
- Ensure alias slugs and suffixes are unique; hidden/custom rows keep
  deterministic IDs. If a provider row lacks a model on one side, it is
  route-only and cannot roll.
- Catalog eligibility/availability (especially new models or the Gemini 4 Argon
  candidate) is validated during live-key testing; editable built-in data and
  volume fields let the owner/agent correct published values without delay.

## Local Proxy Behavior

### Routes

- `POST /rolling/v1/chat/completions`: OpenAI Chat Completions-compatible
  request/response streaming and non-streaming.
- `GET /rolling/v1/models`: OpenAI-style list of available visible model aliases
  with basic metadata; does not call upstream. At minimum OpenCode uses the
  synced provider `models` map, but the route exists for discovery/consistency.
- No other `/rolling` routes in v1. Existing `/v1/...`, `/responses`, Claude,
  Gemini, etc. routes remain unchanged.

### Request processing

1. Accept JSON body, parse logical `model` alias; reject unknown/disabled alias
   with clear OpenAI-style error (400).
2. Resolve model row + allowed providers + selection algorithm. If paused or no
   allowed/valid provider or all exhausted, return clear error without upstream
   request, including reset/state details where safe.
3. Build upstream request:
   - Rewrite `model` to the selected provider's real model ID.
   - Pass through request fields unchanged (stream, messages, tools, stream
     options, temperature, etc.). Do not add non-standard fields. Preserve
     existing proxy body-size constraints.
   - Use official provider URL constants and provider key in `Authorization:
     Bearer`.
   - Use a project-specific non-generic User-Agent for upstream calls.
   - **OpenCode Go:** ensure stable `x-opencode-session` per conversation. Prefer
     a non-empty client-provided `x-opencode-session`/native session header if
     present; otherwise derive a stable fingerprint from conversation prefix
     (system/first user messages, ignoring cache-control churn) using shared
     helper logic; if no conversation content, generate a per-request id.
   - **Command Code:** send the same stable conversation session as
     `CommandCode-Session-Id` (accepted by Command Code and required for
     GOAT/Pro/Max requests starting 2026-12-23). Never leak Go headers to
     Command Code or Command Code headers to Go.
   - **Command Code reasoning variants:** OpenCode synthesizes generic
     `low`/`medium`/`high` variants when a reasoning model has no declared
     controls, then sends `reasoning_effort`. Command Code rejects that field
     for several Command Code-only model families (e.g. Inkling and GLM-5.3
     FlashX). For models without configured variants, declare
     `capabilities.reasoning.supported=true` (no controls) in synced OpenCode
     config to avoid synthetic variants where supported; OpenCode 2.3.0 may
     still synthesize generic variants, so also omit
     `reasoning_effort`/`reasoningEffort` on Command Code upstream requests for
     models without configured variants or Command Code-only routes. Keep
     configured shared-model variants intact.
   - Strip client credentials/headers that belong to the local proxy before
     forwarding; do not leak Go headers to Command Code or vice versa.
4. Commit/stream upstream response:
   - Stream SSE bytes immediately without buffering; preserve content type and
     status semantics; pass through non-stream JSON as received.
   - Do not mutate model IDs/tool payloads/reasoning fields beyond the request
     model rewrite and the Command Code compatibility rule above.
5. Pre-stream failure policy:
   - Retry/fail over once to the other allowed provider only if the first
     attempt fails before any response body/output has been committed to the
     client and the other provider is allowed/usable (normal or squeeze as
     applicable).
   - Retryable classes: transport/connect/timeout before response headers, HTTP
     429/quota, 5xx/overloaded/upstream unavailable, and 401/403 that clearly
     indicate auth/entitlement on the selected provider. Do not retry client
     errors such as malformed request, unsupported model, payload too large,
     content-policy/region refusals, or ZDR/no-provider errors.
   - On 429: trigger immediate quota refresh; mark selected provider
     sticky-exhausted until reset if confirmed, otherwise temporary cooldown;
     try allowed backup before streaming. On auth/entitlement error: update key
     state and try backup if allowed; never silently loop.
   - Once any successful response bytes/stream are delivered, never retry or
     switch providers mid-stream; surface mid-stream errors as stream/upstream
     errors without duplicating output.
   - Update last route/fallback/error status for UI and CLI; every request
     yields at most two upstream attempts and bounded latency.
6. Error responses use a consistent OpenAI-compatible error envelope with clear
   codes/messages (paused/disabled, missing key, no entitlement, unknown model,
   all providers exhausted, upstream failure) and appropriate HTTP status;
   include reset timestamps only when known and never include secrets.

### Timeouts and streaming

- Use a dedicated pooled rolling HTTP client that preserves global proxy
  configuration and hot updates, 30s connect timeout, loopback protections,
  and the existing 600s total deadline for unrelated clients, but has **no
  total request deadline** and a 300s read-idle timeout for streaming bodies.
  Long active streaming responses survive past 600s as long as bytes continue
  to arrive within the idle window; a silent body aborts/fails instead of
  hanging for an hour.
- Bound waiting for upstream response headers (300s) and non-success error-body
  collection (30s). Never replay a response after downstream commitment; the
  existing pre-stream failover path remains bounded to at most one backup
  attempt.
- Command Code's known silent-200 DeepSeek stall is upstream behavior; the
  idle timeout bounds its impact, and active stream throughput remains
  unbuffered.

## OpenCode Provider Sync

- Provider ID: `cc-switch-rolling` (placeholder local API key only). Base URL:
  `http://127.0.0.1:<active local proxy port>/rolling/v1` (default 15721),
  package `@ai-sdk/openai-compatible`, with cache-key options consistent with
  existing OpenAI-compatible provider config and model map for visible catalog
  aliases. Model display names include route-only provider tags; include known
  capabilities/context metadata from the catalog snapshot where available,
  matching existing provider config conventions. Models without configured
  reasoning variants get `capabilities.reasoning: {supported: true}` with no
  variant controls; OpenCode 2.3.0 may still synthesize generic variants, which
  the proxy covers by omitting `reasoning_effort` on Command Code routes for
  those models. When `providerLock` is active, omit models lacking that
  provider's model ID (and keep the existing visibility filter).
- Preserve comments and all unrelated config, including existing
  `cc-switch-chatgpt`, other providers, plugins, permissions, MCP, and top-level
  default `model`/instructions. Write only the `cc-switch-rolling` entry in the
  same section/format style as current provider config; support both existing
  V1 `provider` and V2 `providers` layouts.
- Automatic sync: when rotation is enabled or visible models/settings change
  while `syncToOpenCode` is true (default true), write/update the provider entry.
  Persist `syncToOpenCode` so explicit removal is not undone on startup drift
  reconciliation. A manual **Sync to OpenCode** button/`sync` CLI command sets
  the flag and repairs the entry.
- **Remove from OpenCode** sets `syncToOpenCode=false` and removes only
  `cc-switch-rolling` (not other providers). Pausing/disabling rotation leaves
  the entry in place; proxy returns clear paused/disabled errors.
- If sync fails (config changed concurrently, permissions), surface the error in
  UI/CLI and allow retry; do not corrupt other config entries. OpenCode may need
  a reload/restart to pick up provider/model changes; surface a non-blocking hint.
- Feature requires the cc-switch local proxy server to be running. Do not
  auto-toggle unrelated proxy settings silently; show proxy running/stopped
  state on the API Rotation page and explain any sync/request failure.

## Key Storage, Validation, and Security

- UI fields are masked/write-only: entering a key and pressing Save writes it
  to local secret storage and clears the field; subsequent UI/status shows
  `configured`/state, not the key. Provide Clear key and Test key actions.
- CLI key set uses stdin only:
  `cc-switch api-rotation key set <provider> --stdin`; reject positional key
  arguments. Accept piped/heredoc input from a password manager/Infisical; trim
  only trailing newline; enforce non-empty and max length. Never print key on
  stdout/stderr or in error messages; no command-line arguments or logs.
- Secrets file local-only, `0600`, atomic creation/write with restrictive
  permissions from first write; no cloud sync/export. Keep non-secret config
  separate so routine settings writes cannot erase secrets.
- Validation on save/test/startup (when configured):
  - OpenCode Go: query usage endpoint; 401 invalid key, 403
    EntitlementError missing subscription, 200 valid + populate quota snapshot.
  - Command Code: validate auth + GOAT/API plan entitlement via quota
    subscription/credits/whoami data without generation tokens; distinguish
    invalid key, missing GOAT API access/plan, and network/quota shape error.
  - Missing/invalid/unentitled providers are unavailable and skipped by router;
    UI/CLI shows actionable error. Key test never mutates routing into an
    invalid state; successful test refreshes quota.
- Ensure serialized settings/status/CLI/status JSON tests assert key substrings
  are absent, logs redact headers/keys, and `opencode.json` contains only the
  placeholder key.
- Leave existing Codex/other secrets and global redaction behavior intact.

## UI — Dedicated “API Rotation” Page

Add a new global sidebar page (`GlobalPage`/navigation/i18n/types/API) named
**API Rotation**, separate from Codex settings. Implement using existing
settings/design-system components and dense utilitarian styling; support light/
dark and all existing locale files.

Sections:

1. **Header/status controls**
   - Enabled switch, Pause/Resume, Check now, optional temporary force-provider
     selector (Auto / Force OpenCode Go / Force Command Code) with countdown and
     clear action.
   - Summary state: local proxy running/stopped, current normal/squeeze/paused/
     disabled state, active provider(s), next reset, last switch/decision, last
     error, OpenCode sync state.
2. **Provider cards** (OpenCode Go, Command Code)
   - Masked write-only key field with Save & Test, Clear, Test; configured/
     missing/invalid/no-entitlement/error status and last validation time/message.
   - Priority/tie order (default Go first) and per-window floor inputs
     (5h/weekly/monthly, default 5).
   - Live 5h/weekly/monthly meters showing remaining/used percentages, reset
     countdowns, sticky exhaustion/stale/unknown indicators, last poll time/error.
3. **Model routing table**
   - Search/filter: All / Shared / Command Code only / OpenCode Go only;
     enough rows per viewport/virtualization or compact table to handle combined
     catalog comfortably.
   - Columns: alias, display name, Go model ID + published monthly $, Command
     Code model ID + published monthly $, auto preference summary (e.g. “Go
     3.3×”, “Command Code 1.7×”, “Tie → headroom”, “Command Code only”), mode
     selector (`auto`, `go-first`, `cmd-first`, `go-only`, `cmd-only`; locked for
     single-provider rows), visible toggle, last/current route + fallback reason
     / squeeze/error state. Inline save/reset for published volumes, reset to
     built-in, and advanced edit for model IDs/display name where needed; edits
     update local config and trigger OpenCode sync.
4. **OpenCode sync card**
   - Show target config/path, provider sync status/synced state, proxy base URL,
     last sync error, manual **Sync to OpenCode** and **Remove from OpenCode**
     actions, and concise auto-sync explanation. Note when OpenCode reload/restart
     is needed to see config changes.

Use live status refresh/polling or existing Tauri event patterns; avoid flashing
or resetting unsaved draft inputs on status polls. Add i18n strings to existing
locale files and frontend tests for controls/serialization states.

## Local CLI / Agent Command Surface

Extend existing local CLI socket channel (`codex-cli` untouched) with:

```text
cc-switch api-rotation status
cc-switch api-rotation check [opencode-go|command-code]
cc-switch api-rotation enable
cc-switch api-rotation disable
cc-switch api-rotation pause
cc-switch api-rotation resume
cc-switch api-rotation key set <opencode-go|command-code> --stdin
cc-switch api-rotation key clear <opencode-go|command-code>
cc-switch api-rotation key test <opencode-go|command-code>
cc-switch api-rotation floor set <opencode-go|command-code> <five-hour|weekly|monthly> <percent>
cc-switch api-rotation priority set <opencode-go|command-code> [<opencode-go|command-code>]
cc-switch api-rotation provider lock set <auto|opencode-go|command-code>
cc-switch api-rotation volume list
cc-switch api-rotation volume set <opencode-go|command-code> <alias> <monthly-usd>
cc-switch api-rotation volume reset <opencode-go|command-code> <alias>
cc-switch api-rotation model list [--all|--shared|--cmd-only|--go-only]
cc-switch api-rotation model show <alias>
cc-switch api-rotation model mode set <alias> <auto|go-first|cmd-first|go-only|cmd-only>
cc-switch api-rotation model visible set <alias> <true|false>
cc-switch api-rotation sync
cc-switch api-rotation remove-opencode
```

- All commands talk to the running cc-switch app over the existing user-only
  Unix socket (`~/.cc-switch/cli.sock`); same backend commands/state as UI.
- Output is JSON (existing CLI prints JSON result line); errors exit non-zero with
  safe stderr message/JSON. No status command returns keys.
- Key stdin command reads only stdin, validates length/non-empty, never echoes
  it; reject key arguments. Socket JSON line limit must accommodate request but
  never log key.
- Mutations update config and trigger auto-sync to OpenCode when applicable,
  matching UI behavior. `check`/`key test` may need extended CLI read timeout
  similar to quota checks and must not hang indefinitely.
- Validation errors (invalid provider/window/mode/percent/volume/alias,
  single-provider mode change) return clear errors and change nothing.
- Add unit tests for argument parsing, request JSON, stdin handling, JSON output,
  and key redaction. If relevant, update existing CLI usage/help text.

## Error Handling and Status Semantics

- Clear distinguishable states surfaced consistently in UI and CLI status:
  - `paused` / `disabled`
  - key `missing`, `invalid`, `no_entitlement`, `error`
  - provider `normal`, `squeeze`, `exhausted_until(reset)`, `stale/unknown`,
    `rate_limited/temporary_cooldown`
  - model last route/fallback reason (`preferred`, `tie_headroom`, `fallback_floor`,
    `fallback_error`, `squeeze`, `forced`, `no_provider`) and timestamp
  - OpenCode `synced`, `not_synced`, `removed`, `error(message)`
- Never expose keys in any serialized status, error, or log. Bound error message
  lengths and avoid echoing large upstream bodies/headers.

## Testing and Verification

### Rust / backend unit and integration tests

- Pure policy tests (no Tauri/network): per-model auto preference, equal-volume
  tie + sticky headroom, exact tie provider order, all modes, single-provider
  rows, configurable floors, normal→squeeze fallback, squeeze provider choice,
  true exhaustion/sticky reset confirmation, unknown windows, stale telemetry,
  pause/disable/forced override, model rewrite choices.
- Quota parser tests with fixtures: documented OpenCode Go usage windows
  (including `rate-limited`, percent 0 placeholder reset), Command Code real/
  post-key fixtures, malformed responses, auth/entitlement errors, legacy Go URL
  fallback behavior.
- Mock upstream HTTP server tests for proxy: logical alias→provider ID rewrite,
  Go auth/user-agent/stable x-opencode-session derivation (including multi-turn
  stability and no leak to Command Code), streaming passthrough first-byte/no
  buffering, non-stream passthrough, pre-stream failover on retryable errors,
  no retry on client/content errors, no mid-stream failover/duplicate output,
  429→refresh/exhaustion behavior, auth state updates, all error envelopes.
- Key storage tests: file permissions/location, atomic write, secrets not in
  settings/status/CLI JSON/logs, stdin-only key command, clear/test flows.
- OpenCode sync tests with temporary config dirs: V1 `provider` and V2
  `providers` layouts, JSONC comments preserved, other providers/default model
  untouched, create/update/repair/remove `cc-switch-rolling`, remove leaves
  others, concurrent config unchanged guard, sync error path.
- CLI parser/request tests; no regressions in existing `codex-cli`/rotation tests.

### Frontend tests/build

- Component tests for API Rotation page: provider key masked entry (never
  renders key), meters/floors, enable/pause/check controls, model table
  filter/mode/visibility/volume edits, sync/remove actions, proxy error states.
- `pnpm typecheck`, `pnpm format:check`, `pnpm test:unit`,
  `pnpm build:renderer` through normal CI (and `opencode-build` for heavy local
  builds if ever needed; no local Rust builds on VPS).

### Runner / CI

- Add new Rust rotation module tests to the appropriate workflow step(s); the
  existing `linux-vps-build.yml` already builds the Linux artifact on GitHub.
  Ensure CI runs frontend checks plus backend tests/clippy/rustfmt as applicable.
- Download/build verification artifact only through the GitHub runner; do not
  run cargo on the VPS.

### Live-key verification checklist (after keys exist)

- OpenCode Go: key test/auth entitlement, `/inference/go/v1/usage` against live
  key, model list `go.monthly_usage.go` matches seed, Chat Completions smoke
  request with session header succeeds; update legacy/documented route decision.
- Command Code GOAT: key test/entitlement+plan, verify `/alpha` quota shapes and
  window/monthly math against Studio usage, verify `/provider/v1/models` and
  GOAT-eligible filtering, Chat Completions smoke request succeeds, check
  pinned DeepSeek 1214 alias availability and any newer model eligibility
  (Gemini 4 Argon candidate).
- OpenCode end-to-end: auto-sync writes `cc-switch-rolling`; OpenCode model
  picker shows shared + `-cmd`/`-go` models with proper display names; a shared
  model routes per expected Auto provider (e.g. GLM-5.3 → Go, GLM-5.3 Flash →
  Command Code while both eligible); quota meters match provider usage; check
  no keys appear in `opencode.json`, logs, CLI status, or UI inspection.
- Test failure/floor behavior with mocked or carefully controlled low-cost
  requests rather than consuming substantial subscription quota.

## Rollout / Implementation Handoff

- Design doc lives on the cc-switch feature branch (current branch
  `feat/opencode-api-rotation`). After owner approval, write the implementation
  plan via the software planning workflow, implement with mocked tests first,
  run GitHub CI/Linux artifact build, and verify live only when the owner
  provides subscriptions/keys through the UI or protected stdin path.
- No product code or database migration is part of this design phase.

## Builder Calls (Left to Implementation Planning)

These are technical choices a competent builder can settle without changing
the owner's product decisions:

- Exact Rust module/file split, data types, helper extraction from
  `forwarder.rs`/`coding_plan.rs`, and whether runtime state is attached to
  `ProxyState` or shared via an initialized manager.
- Exact poll interval defaults/timeout/backoff constants within the stated
  constraints (normal ~60s, faster near floor/reset, immediate on save/test/429).
- Exact UI component decomposition, table pagination/virtualization, and styling
  consistent with existing cc-switch settings pages.
- Exact JSON shapes for error envelopes/status/CLI responses, validation message
  wording, and internal alias slug generation for single-provider catalog rows.
- Exact timeout values and how to share proxy HTTP client configuration.
- Whether temporary global force override appears in v1 UI/CLI exactly as
  described, as long as pause/resume, per-model modes, and safe forced-provider
  semantics remain available if included.
