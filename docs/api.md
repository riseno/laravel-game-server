# Reference

Everything public in `laravel-game-server`, the HTTP API its match servers speak, and the match
server's crate, [`laravel-game-server-client`](https://crates.io/crates/laravel-game-server-client)
(its README is its guide).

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
| `GAME_SERVER_REGISTRATIONS_PER_MINUTE` | `120` | Registrations each fleet key may make a minute, counted once the key is checked: 1 or more |
| `GAME_SERVER_REQUESTS_PER_MINUTE` | `600` | Requests each registered server may make a minute, on all its routes: 1 or more |
| `GAME_SERVER_PRUNE_AFTER_DAYS` | `7` | How long `game-server:prune` keeps a server that ended, and an event published: 1 to 3,650 |

## Types and calls

| Item | What it is |
| --- | --- |
| `FleetKey::issue(fleet).await -> NewFleetKey { key, plain_text }` | A new key, in the current organization (`Config` with the `organization` feature and none current); `plain_text` is `{id}\|{secret}`, shown once |
| `fleet_key.revoke()` `.now()` `.await -> Revoked { shut_down, draining, abandoned }` | A `PendingRevoke`: the key registers no more servers, its servers with a match drain and the others shut down; `.now()` shuts them all down and abandons their matches |
| `GameServer` | Model of `game_servers`: `id`, `organization_id`, `fleet`, `fleet_key_id`, `region`, `address`, `ports`, `labels`, `capacity`, `matches`, `state`, `heartbeats`, `last_heartbeat_at`, `healthy_until`, `ready_at`, `ended_at`, timestamps; `Authenticatable` |
| `ServerState` | `Registering`, `Ready`, `Allocated`, `Draining` (its key revoked: no new match, shut down when its last ends), `Shutdown`, `Unhealthy`; `is_live()`, `LIVE` |
| `ServerTokens` | `RequestGuard<User = GameServer>`: `Authenticate::via::<ServerTokens>()` |
| `GameMatch`, `MatchState` | Model of `game_matches`; `Allocated`, `Completed`, `Abandoned`. Its `allocated_at` is when its allocation began, not when the slot was claimed |
| `game_match.seat(player).await -> Seat` | A player's seat with a join token signed now, for a player who reconnects; `MatchEnded` once the match isn't `allocated`, `NotInMatch` (`403`) for a player not in it |
| `MatchResult` | Model of `match_results`: `placements`, `scores`, `stats` |
| `Team`, `Placement` | The client crate's, re-exported |
| `GameServers::allocate(region)` `.fleet` `.label` `.allocation_key` `.players` `.team` `.session` `.await -> Allocation` | An `AllocationRequest`, awaited: a match in the current organization (`Config` with the `organization` feature and none current) on a ready or allocated, healthy server of the request with a free slot, fullest first, then oldest; `NoServerReady` when there's none, with nothing written; a retry with the allocation key and the same players gets the same match while it's allocated, and anything else `AllocationKeyUsed` |
| `AllocationRequest::new(region)` | The same request, for code that builds one to await later |
| `Allocation { match_id, server_id, fleet, region, address, ports, join_tokens, join_tokens_expire_at }` | Where the match got, and each player's join token; `Serialize` leaves `join_tokens` out, and `Debug` hides them |
| `allocation.seat(player) -> Option<Seat>` | A player's seat, to send that player; `None` for a player not in the match |
| `Seat { match_id, player, address, ports, token, expires_at }` | Where one player connects, and their own join token; `Serialize`, and `Debug` hides the token |
| `testing::ready_server(fleet)` `.address` `.port(name, port)` `.label(key, value)` `.capacity(n)` `.await -> TestServer { id, token, signing_secret }` | A registered, ready server, at `127.0.0.1:7777` with capacity 1 and its fleet's labels unless the chain says otherwise, in the current organization; `Debug` hides the token and the secret; it panics with what failed |
| `testing::sweep().await` | The sweeper, now; it panics with what failed |
| `testing::JoinToken` | The client crate's `JoinToken`, re-exported, so an app's tests check a seat's token without depending on the client crate |
| `MatchCompleted { game_match, result }` | Published at least once when a match's result is in, as the match's organization |
| `MatchAbandoned { game_match, reason }`, `AbandonReason` | Published at least once for each match whose server ended before its result: `ServerUnhealthy` (swept) or `ServerShutdown` (`DELETE`, another match's `then_shutdown`, or its key revoked `now`) |

The events go through the `game_server_outbox` table: written in the transaction that ended the
match, published after the commit, and again by the `game-server:outbox` tick (every second in
each long-lived process) when a publisher died or a listener failed, a minute after it was taken.
`game_match.id` is the same on each delivery, so a listener can drop a repeat.

An allocation's region and fleet are names, as a fleet's; its labels as a fleet's; 1 to 1,000
players once deduplicated (in the order first given, by `players` or `team`), each 1 to 64
characters with no control character and no space at either end (laravel's input middleware trims
a result's); an allocation key of 1 to 128 characters with no control character; teams named 1 to
64 such characters, each name once, a player on one team at most; a session of up to 16,384 bytes
of JSON; a fleet of the request's region. Anything else is `Invalid`, before anything is read or
written.

## Commands

| Command | Schedule | What it does |
| --- | --- | --- |
| `game-server:fleet-key <fleet> [--list \| --revoke <id> [--now]] [--json] [--organization <slug or id>]` | | Issues a key and prints it once; or lists the fleet's keys (id, created, last used, revoked, live servers); or revokes one of the organization's: its servers drain, or shut down with `--now`, and it prints how many (a key revoked already says when, and `--now` stops the ones still draining). `--json` prints `{id, fleet, key}`, the list, or `{id, fleet, revoked_at, shut_down, draining, abandoned}` on stdout. `--organization` is required with the `organization` feature |
| `game-server:sweep` | every five seconds, on one runner | Takes out up to 500 live servers past their threshold (`unhealthy`) and abandons their matches; prints `N servers missed their heartbeats and are unhealthy; M of their matches were abandoned.` (`1 server missed its heartbeats and is unhealthy; ..`) |
| `game-server:prune` | daily, on one runner | Deletes, 1,000 at a time, the servers that ended more than `GAME_SERVER_PRUNE_AFTER_DAYS` ago and their labels, and the events published before then; matches and results stay. Prints `Pruned N servers that ended and E events published more than D days ago.` |

The schedule needs `schedule:run` in cron every minute; it repeats the sweep every five seconds
for the rest of the minute.

## The HTTP API

Under `GAME_SERVER_PATH`, outside the `web` group, JSON in and out, every answer in `data`.

| Route | Auth | Body | Answer |
| --- | --- | --- | --- |
| `POST /servers` | fleet key | `{address, ports, capacity?, labels?}` | `201 {data: {id, token, signing_secret, fleet, region, labels, capacity, state, heartbeat_seconds, unhealthy_after}}` |
| `POST /servers/{server}/ready` | server token | `{}` | `200 {data: {state, matches}}` |
| `POST /servers/{server}/heartbeat` | server token | `{}` | `200 {data: {state, matches}}`, every match it has now |
| `DELETE /servers/{server}` | server token | | `200 {data: {state: shutdown, matches: []}}`; its matches are abandoned |
| `POST /matches/{match}/result` | server token | `{placements: [{player, place}], scores?, stats?, then_shutdown?}` | `200 {data: {match_id, recorded}}`; `recorded: false` for a repeat, which changes nothing |

A registration's `address` is 1 to 253 characters with no space; `ports` 1 to 16, each name 1 to
32 of `a-z`, `0-9`, `-`, each port 1 to 65535; `capacity` 1 to 100 (1 without it); `labels` as a
fleet's, up to 32 with the fleet's, none of the keys any fleet sets.

A result places every player of the match exactly once, at places from 1 (players who tie share
one); `scores` are whole numbers of the match's players; `stats` any JSON up to 16,384 bytes. With
`then_shutdown`, the server is `shutdown` in the result's transaction and its other matches are
abandoned. A match of another server, or an id that isn't one, is `404`; an abandoned match `409`.
A route of a server that isn't live is `410 server_gone {state}`, apart from the result's route,
so a retry of a server's last report still gets `recorded: false`.

A join token is `v1.<payload>.<signature>`: `payload` is base64url (no padding) of the JSON
`{"m": match_id, "p": player, "x": expiry as Unix seconds}`, and `signature` base64url of
HMAC-SHA256 over `v1.<payload>`, keyed with the server's `signing_secret` as UTF-8 bytes.

## Errors

| Variant | Status | Code |
| --- | --- | --- |
| `UnknownFleet { fleet }` | 404 | `unknown_fleet` |
| `UnknownFleetKey` | 401 | `unknown_fleet_key` |
| `UnknownServerToken` | 401 | `unknown_server_token` |
| `ServerGone { state }` | 410 | `server_gone` |
| `NoServerReady { region, fleet, labels }` | 503, `Retry-After: 1` | `no_server_ready`: an expected answer, not reported |
| `AllocationKeyUsed { allocation_key, match_id, state }` | 409 | `allocation_key_used` |
| `UnknownMatch { match_id }` | 404 | `unknown_match` |
| `MatchEnded { match_id, state }` | 409 | `match_ended` |
| `NotInMatch { match_id, player }` | 403 | `not_in_match`: `seat` of a player who isn't in the match |
| `Invalid { reason, message }` | 422 | `invalid_game_server_input` |
| `Config { setting, message }` | 500 | `game_server_misconfigured` |

A JSON client gets `{"message", "error", ..fields}`; laravel-rust's own `422` (a body of the wrong
shape) and `429` (a rate limit) are JSON on the match servers' routes too. Of the `5xx`s, only
`Config` is a failure that laravel logs and reports; `allocate`'s `NoServerReady` is kept out of
both, so a handler returns it with `?`.

## Tables

Ids are ULIDs, `laravel::str::Ulid` in the models (`id.parse::<laravel::str::Ulid>()?`). With the
`organization` feature, the four models' tables (marked *scoped*) are behind laravel-organization's
guard: read them inside an organization, or with `without_organization_scope()`. With
`DatabasePerOrganization`, every table stays in the central database, where the crate's calls go
by themselves: an app's own query of them inside an organization is
`central(|| without_organization_scope(GameMatch::scoped()..))`.

| Table | Columns | Indexes |
| --- | --- | --- |
| `game_fleet_keys` (scoped) | `id` ULID, `organization_id`, `fleet`, `key_hash`, `last_used_at`, `revoked_at`, timestamps | `(organization_id, fleet)` |
| `game_servers` (scoped) | `id` ULID, `organization_id`, `fleet`, `fleet_key_id` ULID, `region`, `address`, `ports` JSON, `labels` JSON, `capacity`, `matches`, `state`, `token_hash`, `signing_secret` (encrypted), `heartbeats`, `last_heartbeat_at`, `healthy_until`, `ready_at`, `ended_at`, timestamps | `(organization_id, region, state, healthy_until)`, `(state, healthy_until)`, `(ended_at)`, `(fleet_key_id, state)` |
| `game_server_labels` | `id`, `server_id`, `key`, `value` | unique `(server_id, key)`, `(key, value, server_id)` |
| `game_matches` (scoped) | `id` ULID, `organization_id`, `allocation_key`, `server_id`, `fleet`, `region`, `players` JSON, `teams` JSON, `session` JSON, `state`, `allocated_at`, `ended_at`, timestamps | unique `(organization_id, allocation_key)`, `(server_id, state)` |
| `match_results` (scoped) | `id`, `organization_id`, `match_id` ULID, `server_id`, `placements` JSON, `scores` JSON, `stats` JSON, timestamps | unique `(match_id)` |
| `game_server_outbox` | `id`, `match_id` ULID, `name`, `payload` JSON text, `attempts`, `locked_until`, `published_at`, `last_error`, `created_at` | unique `(match_id)`, `(published_at, id)` |

## The match server's crate

`laravel-game-server-client`: no Laravel dependency; `use laravel_game_server_client::prelude::*;`.

| Item | What it is |
| --- | --- |
| `GameServer::register(Registration).await -> GameServer` | Checks the registration as the app would, registers, and starts the heartbeats on a tokio task |
| `Registration::new(api_url, fleet_key)` `.address` `.port(name, port)` `.label(key, value)` `.capacity(n)` `.allow_insecure_http()` | What the server tells the app; `Debug` hides the key. The API URL is `https://`, or `http://` to this machine, or to another with `.allow_insecure_http()` |
| `server.id()`, `server.state()`, `server.assignments()` | As the app last answered; `assignments()` oldest first |
| `server.ready().await` | It can take a match |
| `server.next_assignment().await -> Option<Assignment>` | Each match the app allocates here, once; `None` after a shutdown |
| `server.verify_join(token).await -> Join { match_id, player, expires_at }` | The token checked with the server's secret and clock, and its match one of the server's: one heartbeat at once for a match it doesn't know yet, shared and a second apart at least |
| `server.report(&assignment)` `.place(player, place)` `.place_team(team, place)` `.score(player, n)` `.stats(json)` `.then_shutdown()` `.await` | A `PendingReport`, checked as the app checks it before it's sent; safe to retry |
| `server.shutdown().await` | Deregisters and stops the heartbeats; `Ok` again after a shutdown |
| `GameServer: Clone + Send + Sync` | Clones share one registration; the heartbeats stop with the last one |
| `GameServer::fake() -> (GameServer, FakeApp)` | A ready server on a fake app, the same code above HTTP |
| `FakeApp` `.assign(Assignment)` `.join_token(match_id, player)` `.expired_join_token(..)` `.report(match_id) -> Option<ReportRequest>` `.take_out()` `.drain()` `.drain_now()` | The fake's side: it answers and refuses as the app does; `take_out` as the sweeper, `drain` and `drain_now` as a key's revoke and `--now`. It takes every match a test assigns |
| `Assignment::new(players)` `.team(name, players)` `.session(json)` | A match for the fake, with a ULID-shaped id |
| `JoinToken::sign(secret, &Join)`, `JoinToken::verify(secret, token, now) -> Join` | The token format above, both ends |
| `ReportRequest::check(players) -> Result<(), InvalidReport { reason, detail }>` | The app's checks of a result, which a report makes before it's sent |
| `protocol::{Data, RegisterRequest, Registered, ServerStatus, Assignment, Team, ReportRequest, Placement, Reported, ServerState, ErrorBody}` | Every body of the HTTP API, which the app serializes too |

| `Error` | When |
| --- | --- |
| `Refused { status, code, message }` | The app refused the request with its JSON body: `code` is its `error`; `Display` says what to do about the status |
| `Gone` | The app took the server out (`410`): register again |
| `InvalidJoinToken` | Not a token this server's secret signed |
| `JoinTokenExpired { match_id, player }` | Signed here, but expired |
| `UnknownMatch { match_id }` | Signed here, for a match that isn't the server's |
| `ShutDown` | After `shutdown()` or a `then_shutdown` report |
| `Invalid(message)` | A registration the app would refuse (an `http://` API URL to another machine, for one), a report the app would refuse or a `place_team` of a team the match doesn't have, or a machine without CA certificates |
| `Http { url, status, message }` | The app couldn't be reached at `url` (`status` `None`), or what answered isn't its API (`status` such as a wrong path's `404`, which says to add `GAME_SERVER_PATH`) |

| Feature | Default | What it does |
| --- | --- | --- |
| `aws-lc-rs` | on | HTTPS on rustls's aws-lc-rs provider, post-quantum key exchange first; needs a C compiler to build |
| `ring` | off | HTTPS on ring, for a platform where aws-lc-rs is hard to build; used only without `aws-lc-rs` |

Requests are HTTP/1.1 on hyper and time out after 10 s; no redirect is followed. The provider is
the client's own: none is installed for the process, and a game's own reqwest is untouched.
