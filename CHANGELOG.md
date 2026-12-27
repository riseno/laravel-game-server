# Changelog

## 0.3.0

Released on 2026-12-27. Supports Laravel Rust 0.7.0. laravel-game-server 0.2.x stays on Laravel
Rust 0.5. The HTTP API, the tables and the client crate (`laravel-game-server-client` 0.1.1)
don't change.

### laravel-game-server

- **Laravel Rust `=0.7.0`**, and laravel-organization `0.6` for the `organization` feature. No
  public API change was forced.
- Writes outside a transaction are as described under 0.2.0.

## 0.2.0

Released on 2026-12-23. Supports Laravel Rust 0.5.0. laravel-game-server 0.1.x stays on Laravel
Rust 0.4. The HTTP API, the tables and the client crate (`laravel-game-server-client` 0.1.1, which
has no framework dependency) don't change.

### laravel-game-server

- **Laravel Rust `=0.5.0`**, and laravel-organization `0.5` for the `organization` feature (it was
  `0.3`, so an app on organization 0.4 or 0.5 no longer builds a second `Organization` type). No
  public API change was forced.
- Laravel Rust 0.5.0 runs a write outside a transaction a second time after a dropped connection.
  Every write of fleets, servers, matches and results is in a transaction or is one conditional
  statement, so the outbox is the one place to look: a publisher's claim (`attempts + 1` and the
  lease) that committed before the drop makes its repeat find the row taken, so the event goes out
  on the next tick after the lease, and `attempts` can count one extra. Marking a row published,
  or keeping its error, gives the same row when repeated.

## 0.1.1

Released on 2026-12-20. What laravel-matchmaking's whole-stack test and the packages.atomesh.io
guides found.

Upgrading: no migration. `game_match.seat` for a stranger to the match now returns the new
`NotInMatch` error, so code that matched `Invalid` for that case should handle it too.

### laravel-game-server

- **laravel-organization's `DatabasePerOrganization`**: the crate's tables stay in the central
  database by themselves. `FleetKey::issue`, `GameServers::allocate`, `game_match.seat`,
  `revoke`, `game-server:fleet-key`, the match servers' routes, the outbox and `testing` run there
  from inside an organization, past the guard that keeps a scoped model's table to the
  organization's database, with no `central(..)` in the app. Until now `FleetKey::issue` in an
  organization wrote to the organization's database, which has no `game_fleet_keys`, and a
  registration was `500 No organization is current`. Listeners still run as the match's
  organization, on its database: the README says to read users there with `central(..)`.
- `game_match.seat(player)` for a player who isn't in the match is `NotInMatch` (`403`,
  `not_in_match`, `is_not_in_match()`), not `Invalid` (`422 invalid_game_server_input`), so a
  seat route that passes the signed-in user answers a stranger to the match with a `403`.
- `testing::JoinToken`, the client crate's, so an app's tests check a seat's token without the
  client crate as a dependency.
- The README and the reference link the client crate on crates.io, where `client/README.md`
  doesn't exist, and a test covers a route behind `IdentifyOrganization::guests()` that allocates.

### laravel-game-server-client

- No change of its own: its version moves with laravel-game-server's, which pins it exactly.

## 0.1.0

Released on 2026-12-20: the first version of both crates, `laravel-game-server` for Laravel Rust
0.4.0 and `laravel-game-server-client`, which has no Laravel dependency.

### laravel-game-server

Dedicated match servers for Laravel Rust 0.4, on SQLite, PostgreSQL and MySQL, safe on any number
of app servers. The [README](README.md) shows each part and
[docs/api.md](docs/api.md) lists every item.

- Fleets defined in code on `GameServerServiceProvider`: a region, labels, and a heartbeat period
  and how many may be missed. Boot refuses a fleet or a `GAME_SERVER_*` setting that can't work,
  naming what to fix.
- Fleet keys (`FleetKey::issue`, `revoke`, `game-server:fleet-key` with `--list`, `--json` and
  `--organization <slug or id>`), `{id}|{secret}` kept as their SHA-256 and compared in constant
  time; a fleet can have several at once. A revoked key's servers drain (`draining`: no new match,
  shut down when their last ends), or shut down at once with `revoke().now()` and `--now`.
- The match servers' HTTP API under `GAME_SERVER_PATH`: register with a fleet key, `ready`,
  heartbeats that bring every match the server has, results, and `DELETE`, behind the
  `ServerTokens` guard, registrations rate-limited per fleet key and requests per server. A
  server's own labels can't use a key any fleet sets.
- `GameServers::allocate(region)...await`: a match on a live, healthy server of the region,
  fleet and labels with a free slot, fullest first, claimed in one transaction with
  `FOR UPDATE SKIP LOCKED` and one conditional `UPDATE`, so a slot goes to one match on any number
  of app servers; `NoServerReady` writes nothing, says `Retry-After: 1` and isn't reported; an
  allocation key makes retries with the same players get the same match; a join token per player,
  signed with HMAC-SHA256 by the server's own secret, sent in each player's `Seat`
  (`allocation.seat(player)`, and `game_match.seat(player)` for a fresh one).
- Results applied once, however often and on however many app servers they're sent, with
  `then_shutdown` taking the server out in the same transaction, so no allocation lands between
  them.
- `MatchCompleted` and `MatchAbandoned` at least once, through the `game_server_outbox` table:
  written in the transaction that ended the match, published after the commit, and again by the
  `game-server:outbox` tick after a crash or a listener's failure, with the match's id to drop a
  repeat.
- `game-server:sweep` every five seconds, which takes out a server that stopped beating and hands
  back its matches with `MatchAbandoned` (as do `DELETE` and `then_shutdown`), and
  `game-server:prune` daily (servers that ended and events published), each on one runner, with
  no cache lock.
- On MySQL the columns of names, regions, addresses, labels and allocation keys are
  `utf8mb4_bin`, so "Bob" and "bob" are two keys, as on PostgreSQL and SQLite; MySQL's default
  collation merges them.
- Needs `laravel-rust` `=0.4.0`. Forced by 0.4: `ServerTokens` implements `RequestGuard::user(&self,
  &mut Request)`, so a guard of your own that wraps it takes `&mut Request` too; ids are
  lowercase `laravel::str::Ulid`s. Nothing else of the public API changed. With the `organization`
  feature it needs laravel-organization 0.3, whose `IdentifyOrganization::guests()` serves a route
  before sign-in.
- Feature `organization`: keys, servers, matches and results per laravel-organization
  organization, the organization always the key's, and events fired as the match's; a key or an
  allocation with no organization current is refused.
- `testing::ready_server` (with its address, ports, labels and capacity) and `testing::sweep`, and
  errors with a status, a client's message and a JSON body.

### laravel-game-server-client

The match server's side, for tokio and Bevy servers, with no Laravel
dependency. Its [README](client/README.md) shows each part.

- `GameServer::register(Registration)`, checked as the app would (an `http://` API URL only to
  this machine, or with `.allow_insecure_http()`), with heartbeats on a tokio task that retry
  after a failure and stop at the app's `410`, the last clone, or `shutdown()`.
- `ready`, `next_assignment` (each match once), `assignments`, `state` (`Draining` once its key is
  revoked), `verify_join` (the token checked locally, with one shared, spaced heartbeat for a
  player who arrives before their match), `report(..)` with places, teams, scores, stats and
  `then_shutdown`, checked as the app checks it before it's sent, and `shutdown`.
- `GameServer::fake()` and `FakeApp`: the same code above the HTTP layer, answering and refusing
  as the app does, with `expired_join_token` for a player whose token ran out, and `take_out`,
  `drain` and `drain_now` for the ways the app takes a server out.
- `protocol`, every body of the HTTP API; `JoinToken::sign` and `verify`; and
  `ReportRequest::check`, the app's own checks of a result.
- HTTP/1.1 on hyper, with HTTPS on rustls with the aws-lc-rs provider by default, or ring with the
  `ring` feature, given to the client alone, and the system's CA certificates; no reqwest, so a
  game's own reqwest keeps the features it asks for.
