# Reference

Everything public in `laravel-game-server` and the HTTP API its match servers speak. The match
server's crate, `laravel-game-server-client`, has its own docs (`client/README.md` and rustdoc).
Pass 1 is in progress: rows marked _Step N._ come with that step.

## Setup

```rust,ignore
GameServerServiceProvider::new() -> Self
    .fleet(Fleet) -> Self
Fleet::define(name) -> Fleet
Fleet .region(region) .label(key, value) .heartbeat_every(span) .unhealthy_after(missed)
```

| Fleet setting | Default | Bounds |
| --- | --- | --- |
| name | | 1 to 64 of `a-z`, `0-9`, `-`, `_`, `.`; one fleet per name |
| `region` | none: required | as a name |
| `label` | none | up to 32; key 1 to 63 of `a-z`, `0-9`, `-`, `_`, `.`, `/`; value up to 63 characters, no control character |
| `heartbeat_every` | 5 s | whole seconds, 1 to 60 |
| `unhealthy_after` | 3 | 1 to 10 |

## Settings (`GameServerConfig`)

| Variable | Default | What it sets |
| --- | --- | --- |
| `GAME_SERVER_PATH` | `/game` | Where the match servers' routes are |
| `GAME_SERVER_JOIN_TOKEN_TTL_SECONDS` | `300` | How long a join token is good for: 30 to 86,400 |
| `GAME_SERVER_REGISTRATIONS_PER_MINUTE` | `120` | Registrations each client IP may make a minute: 1 or more |
| `GAME_SERVER_REQUESTS_PER_MINUTE` | `600` | Requests each registered server may make a minute, on all its routes: 1 or more |
| `GAME_SERVER_PRUNE_AFTER_DAYS` | `7` | How long `game-server:prune` keeps a server that ended: 1 to 3,650 |

## Types and calls

| Item | What it is |
| --- | --- |
| `FleetKey::issue(fleet).await -> NewFleetKey { key, plain_text }` | A new key, in the current organization; `plain_text` is `{id}\|{secret}`, shown once |
| `fleet_key.revoke().await` | It registers no more servers |
| `GameServer` | Model of `game_servers`: `id`, `organization_id`, `fleet`, `region`, `address`, `ports`, `labels`, `capacity`, `matches`, `state`, `heartbeats`, `last_heartbeat_at`, `healthy_until`, `ready_at`, `ended_at`, timestamps; `Authenticatable` |
| `ServerState` | `Registering`, `Ready`, `Allocated`, `Shutdown`, `Unhealthy`; `is_live()`, `LIVE` |
| `ServerTokens` | `RequestGuard<User = GameServer>`: `Authenticate::via::<ServerTokens>()` |
| `GameMatch`, `MatchState` | Model of `game_matches`; `Allocated`, `Completed`, `Abandoned` |
| `MatchResult` | Model of `match_results`: `placements`, `scores`, `stats` |
| `Team`, `Placement` | The client crate's, re-exported |
| `GameServers::allocate(AllocationRequest).await -> Allocation` | _Step 2._ |
| `AllocationRequest::new(region)` `.fleet` `.label` `.allocation_key` `.players` `.team` `.session` | _Step 2._ |
| `Allocation { match_id, server_id, fleet, region, address, ports, join_tokens, join_tokens_expire_at }` | _Step 2._ |
| `testing::ready_server(fleet).await -> TestServer { id, token, signing_secret }` | _Step 2._ |
| `testing::sweep().await` | _Step 3._ |
| `MatchCompleted { game_match, result }`, `MatchAbandoned { game_match, reason }`, `AbandonReason` | The events; dispatched by step 3 |

## Commands

| Command | Schedule | What it does |
| --- | --- | --- |
| `game-server:fleet-key <fleet> [--revoke <id>] [--organization <id>]` | | Issues a key and prints it once, or revokes one |
| `game-server:sweep` | every five seconds, on one runner | _Step 3._ |
| `game-server:prune` | daily, on one runner | _Step 3._ |

## The HTTP API

Under `GAME_SERVER_PATH`, outside the `web` group, JSON in and out, every answer in `data`.

| Route | Auth | Body | Answer |
| --- | --- | --- | --- |
| `POST /servers` | fleet key | `{address, ports, capacity?, labels?}` | `201 {data: {id, token, signing_secret, fleet, region, labels, capacity, state, heartbeat_seconds, unhealthy_after}}` |
| `POST /servers/{server}/ready` | server token | `{}` | `200 {data: {state, matches}}` |
| `POST /servers/{server}/heartbeat` | server token | `{}` | _Step 3._ |
| `DELETE /servers/{server}` | server token | | _Step 3._ |
| `POST /matches/{match}/result` | server token | `{placements, scores?, stats?, then_shutdown?}` | _Step 3._ |

A registration's `address` is 1 to 253 characters with no space; `ports` 1 to 16, each name 1 to
32 of `a-z`, `0-9`, `-`, each port 1 to 65535; `capacity` 1 to 100 (1 without it); `labels` as a
fleet's, up to 32 with the fleet's, none of the fleet's keys.

## Errors

| Variant | Status | Code |
| --- | --- | --- |
| `UnknownFleet { fleet }` | 404 | `unknown_fleet` |
| `UnknownFleetKey` | 401 | `unknown_fleet_key` |
| `UnknownServerToken` | 401 | `unknown_server_token` |
| `ServerGone { state }` | 410 | `server_gone` |
| `NoServerReady { region, fleet, labels }` | 503 | `no_server_ready` |
| `AllocationKeyUsed { allocation_key, match_id, state }` | 409 | `allocation_key_used` |
| `UnknownMatch { match_id }` | 404 | `unknown_match` |
| `MatchEnded { match_id, state }` | 409 | `match_ended` |
| `Invalid { reason, message }` | 422 | `invalid_game_server_input` |
| `Config { setting, message }` | 500 | `game_server_misconfigured` |

A JSON client gets `{"message", "error", ..fields}`; laravel-rust's own `422` (a body of the wrong
shape) and `429` (a rate limit) are JSON on the match servers' routes too.

## Tables

| Table | Columns | Indexes |
| --- | --- | --- |
| `game_fleet_keys` | `id` ULID, `organization_id`, `fleet`, `key_hash`, `last_used_at`, `revoked_at`, timestamps | `(organization_id, fleet)` |
| `game_servers` | `id` ULID, `organization_id`, `fleet`, `region`, `address`, `ports` JSON, `labels` JSON, `capacity`, `matches`, `state`, `token_hash`, `signing_secret` (encrypted), `heartbeats`, `last_heartbeat_at`, `healthy_until`, `ready_at`, `ended_at`, timestamps | `(organization_id, region, state, healthy_until)`, `(state, healthy_until)`, `(ended_at)` |
| `game_server_labels` | `id`, `server_id`, `key`, `value` | unique `(server_id, key)`, `(key, value, server_id)` |
| `game_matches` | `id` ULID, `organization_id`, `allocation_key`, `server_id`, `fleet`, `region`, `players` JSON, `teams` JSON, `session` JSON, `state`, `allocated_at`, `ended_at`, timestamps | unique `(organization_id, allocation_key)`, `(server_id, state)` |
| `match_results` | `id`, `organization_id`, `match_id` ULID, `server_id`, `placements` JSON, `scores` JSON, `stats` JSON, timestamps | unique `(match_id)` |
