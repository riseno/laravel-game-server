# Changelog

## laravel-game-server: Unreleased

0.1.0, the first version: dedicated match servers for Laravel Rust 0.3, on SQLite, PostgreSQL and
MySQL, safe on any number of app servers. The [README](README.md) shows each part and
[docs/api.md](docs/api.md) lists every item.

- Fleets defined in code on `GameServerServiceProvider`: a region, labels, and a heartbeat period
  and how many may be missed. Boot refuses a fleet or a `GAME_SERVER_*` setting that can't work,
  naming what to fix.
- Fleet keys (`FleetKey::issue`, `revoke`, `game-server:fleet-key`), `{id}|{secret}` kept as their
  SHA-256 and compared in constant time; a fleet can have several at once.
- The match servers' HTTP API under `GAME_SERVER_PATH`: register with a fleet key, `ready`,
  heartbeats that bring every match the server has, results, and `DELETE`, behind the
  `ServerTokens` guard, rate-limited per client IP and per server.
- `GameServers::allocate(AllocationRequest)`: a match on a live, healthy server of the region,
  fleet and labels with a free slot, fullest first, claimed in one transaction with
  `FOR UPDATE SKIP LOCKED` and one conditional `UPDATE`, so a slot goes to one match on any number
  of app servers; `NoServerReady` writes nothing; an allocation key makes retries get the same
  match; a join token per player, signed with HMAC-SHA256 by the server's own secret.
- Results applied once, however often and on however many app servers they're sent, with
  `then_shutdown` taking the server out in the same transaction, so no allocation lands between
  them; `MatchCompleted` once per match, after the commit.
- `game-server:sweep` every five seconds, which takes out a server that stopped beating and hands
  back its matches with `MatchAbandoned` (as do `DELETE` and `then_shutdown`), and
  `game-server:prune` daily, each on one runner, with no cache lock.
- Feature `organization`: keys, servers, matches and results per laravel-organization
  organization, the organization always the key's, and events fired as the match's.
- `testing::ready_server` and `testing::sweep`, and errors with a status, a client's message and a
  JSON body.

## laravel-game-server-client: Unreleased

0.1.0, the first version: the match server's side, for tokio and Bevy servers, with no Laravel
dependency. Its [README](client/README.md) shows each part.

- `GameServer::register(Registration)`, checked as the app would, with heartbeats on a tokio task
  that retry after a failure and stop at the app's `410`, the last clone, or `shutdown()`.
- `ready`, `next_assignment` (each match once), `assignments`, `verify_join` (the token checked
  locally, with one shared, spaced heartbeat for a player who arrives before their match),
  `report(..)` with places, teams, scores, stats and `then_shutdown`, and `shutdown`.
- `GameServer::fake()` and `FakeApp`: the same code above the HTTP layer, answering and refusing
  as the app does, with `expired_join_token` for a player whose token ran out.
- `protocol`, every body of the HTTP API; `JoinToken::sign` and `verify`; and
  `ReportRequest::check`, the app's own checks of a result.
- HTTPS on rustls with the aws-lc-rs provider by default, or ring with the `ring` feature, given
  to the client alone, and the system's CA certificates.
