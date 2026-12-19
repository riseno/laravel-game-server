# laravel-game-server

Dedicated match servers for [Laravel Rust](https://github.com/laravel/rust-framework): fleets
defined in code, match servers that register with a fleet key and send heartbeats, allocation
that never gives one slot to two matches on any number of app servers, signed join tokens the
match server checks without calling the app, a sweeper for servers that stop beating, and match
results with a `MatchCompleted` event. Its match-server side is
[laravel-game-server-client](client/README.md).

> Pass 1 is in progress: fleets, fleet keys, registration, `ready` and the guard are built;
> sections marked _Step N._ come with that step.

## At a glance

```toml
laravel-game-server = "0.1"          # features: organization
```

```rust,no_run
# use laravel::Application;
# use laravel_game_server::prelude::*;
# async fn example(players: Vec<u64>) -> laravel::Result<()> {
# Application::configure().with_providers(|providers| {
providers.add(                                                  // src/app.rs; then `laravel migrate`
    GameServerServiceProvider::new()
        .fleet(Fleet::define("eu-ranked").region("eu").label("mode", "ranked")),
);
# });
// laravel game-server:fleet-key eu-ranked    -> a key for the fleet's match servers, shown once

let allocation = GameServers::allocate(AllocationRequest::new("eu").players(&players)).await?;
// allocation.address, allocation.ports["game"], allocation.join_tokens["7"]: one token per player

// MatchCompleted { game_match, result } once the match server reports: placements, scores
// MatchAbandoned { game_match, reason } when a server dies mid-match: hand its players back
# Ok(()) }
```

The match server (any language; in Rust, `laravel-game-server-client`) registers with the key,
calls `ready`, gets the match on its next heartbeat, checks each player's join token locally, and
reports the result. Every type, route, error, setting and table is in the
[reference](docs/api.md); the design is in [the API sketch](docs/api-sketch.md).

## Contents

- [Install](#install)
- [Define a fleet](#define-a-fleet)
- [Give the fleet a key](#give-the-fleet-a-key)
- [Register a match server](#register-a-match-server)
- [Allocate a match](#allocate-a-match)
- [Heartbeats, results and the sweeper](#heartbeats-results-and-the-sweeper)
- [When a call is refused](#when-a-call-is-refused)
- [Test your app](#test-your-app)
- [Organizations](#organizations)
- [Many app servers at once](#many-app-servers-at-once)
- [Testing the crate](#testing-the-crate)

## Install

```toml
[dependencies]
laravel-game-server = "0.1"
# fleets, servers and matches per laravel-organization organization: features = ["organization"]
```

```rust,no_run
# use laravel::Application;
# use laravel_game_server::prelude::*;
// src/app.rs
Application::configure().with_providers(|providers| {
    providers.add(GameServerServiceProvider::new().fleet(Fleet::define("eu-ranked").region("eu")));
});
```

Run `laravel migrate` for its tables. Every app server must share `APP_KEY`, as a Laravel app's
servers do: the servers' signing secrets are stored encrypted with it.

## Define a fleet

```rust,no_run
# use laravel_game_server::prelude::*;
use laravel::time::ToSpan;

let ranked = Fleet::define("eu-ranked").region("eu").label("mode", "ranked");
let quick = Fleet::define("us-quick").region("us-east").heartbeat_every(2.seconds()).unhealthy_after(5);
```

A fleet is a kind of match server: its region (required), its labels, and how often its servers
send a heartbeat (5 s unless it's set) and how many in a row they may miss (3) before the sweeper
takes them out. Boot refuses a fleet that can't work, with an error that names what to fix.

## Give the fleet a key

```text
laravel game-server:fleet-key eu-ranked                    # prints the key once, and its id
laravel game-server:fleet-key eu-ranked --revoke 01K7X..   # a revoked key registers no more servers
```

```rust,no_run
# use laravel_game_server::FleetKey;
# async fn example() -> laravel::Result<()> {
let issued = FleetKey::issue("eu-ranked").await?;   // issued.plain_text is the key, shown once
# Ok(()) }
```

A key is `{id}|{secret}`, kept only as its SHA-256 and compared in constant time. A fleet can
have several keys at once: issue the new one, move the servers to it, revoke the old one.

## Register a match server

```text
POST /game/servers                     Authorization: Bearer <fleet key>
{"address": "203.0.113.7", "ports": {"game": 7777}, "capacity": 1, "labels": {"version": "1.4.2"}}

201 {"data": {"id": "01K7..", "token": "01K7..|..", "signing_secret": "..", "state": "registering",
              "fleet": "eu-ranked", "region": "eu", "labels": {..}, "capacity": 1,
              "heartbeat_seconds": 5, "unhealthy_after": 3}}

POST /game/servers/{id}/ready          Authorization: Bearer <server token>
200 {"data": {"state": "ready", "matches": []}}
```

- The answer is the only place the server token and the signing secret appear: the server keeps
  them in memory. The fleet, its region and the organization come from the key, never the body.
- A server is `registering` until `ready`; then `ready`, `allocated` while it has matches, and
  ready again when its last match ends. `shutdown` and `unhealthy` are final: a live server
  registers again, as a new server, when it's told `410 server_gone`.
- The routes are outside the `web` group (no session, no CSRF token) and always answer JSON.
  Registrations are limited per client IP, and a server's requests per server; on several app
  servers the limits need a shared cache store (`CACHE_STORE=database` or `redis`).
- An app's own routes for match servers can sign them in with the crate's guard:
  `route.middleware(Authenticate::via::<ServerTokens>())`, then `Authenticated<GameServer>`.

## Allocate a match

_Step 2._

```rust,no_run
# use laravel_game_server::prelude::*;
# async fn example(players: Vec<u64>) -> laravel::Result<()> {
let request = AllocationRequest::new("eu").label("mode", "ranked").allocation_key("ticket-81").players(&players);
let allocation = GameServers::allocate(request).await?;
# Ok(()) }
```

## Heartbeats, results and the sweeper

_Step 3._

## When a call is refused

```rust,no_run
# use laravel_game_server::prelude::*;
# async fn example(players: Vec<u64>) -> laravel::Result<()> {
match GameServers::allocate(AllocationRequest::new("eu").players(&players)).await {
    Ok(allocation) => { /* send each player the address and their own join token */ }
    Err(error) if error.is_no_server_ready() => { /* try again in a moment */ }
    Err(error) => return Err(error),
}
# Ok(()) }
```

Each refusal is an `Error` with a check on `laravel::Error` (`is_unknown_fleet_key()`, ..), a plain
`message()`, and a `code()`. A JSON client gets `{"message", "error", ..fields}`, never a key, a
token or a secret. The reference lists them all.

## Test your app

_Steps 2 and 3:_ `testing::ready_server("eu-ranked")` gives a ready server that `allocate` finds,
and `testing::sweep()` runs the sweeper now.

## Organizations

With the `organization` feature, a fleet key belongs to the laravel-organization organization
current when it's issued (`--organization <id>` from the console), and a server registered with it
belongs to that organization and acts only in it, whatever it sends. A key issued outside an
organization is organization `0`'s, as everything is without the feature.

## Many app servers at once

Allocation, heartbeats, the sweeper and results are each one conditional statement or one claim
of a row in a transaction, so they're safe on any number of app servers; none uses a cache lock,
which deadlocks on MySQL in Laravel Rust 0.3.0. The tests race several apps as servers on SQLite,
PostgreSQL 16 and MySQL 8.4.

## Testing the crate

```text
cargo test --all-features --features laravel/database-sqlite
TEST_DATABASE_URL=postgres://postgres:password@127.0.0.1:5432/game_server cargo test --all-features --features laravel/database-postgres --lib --tests
```

MIT licensed.
