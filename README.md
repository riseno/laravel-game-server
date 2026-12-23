# laravel-game-server

Dedicated match servers for [Laravel Rust](https://github.com/laravel/rust-framework): fleets
defined in code, match servers that register with a fleet key and send heartbeats, allocation
that never gives one slot to two matches on any number of app servers, signed join tokens the
match server checks without calling the app, a sweeper for servers that stop beating, and match
results with a `MatchCompleted` event that comes at least once. Its match-server side is
[laravel-game-server-client](https://crates.io/crates/laravel-game-server-client).

## At a glance

```toml
laravel-game-server = "0.2"          # features: organization
```

```rust,no_run
# use laravel::Application;
# use laravel::event::{Event, listener};
# use laravel_game_server::prelude::*;
# async fn example(players: Vec<u64>) -> laravel::Result<()> {
# Application::configure().with_providers(|providers| {
providers.add(                                                  // src/app.rs; then `laravel migrate`
    GameServerServiceProvider::new()
        .fleet(Fleet::define("eu-ranked").region("eu").label("mode", "ranked")),
);
# });
// laravel game-server:fleet-key eu-ranked    -> a key for the fleet's match servers, shown once

let allocation = GameServers::allocate("eu").players(&players).await?;
let seat = allocation.seat(7);         // for player 7: the address, the ports and their own join token
# Ok(()) }

#[listener]                                                     // once the match server reports
async fn record(event: Event<MatchCompleted>) -> laravel::Result<()> { /* event.result.placements */ Ok(()) }
// MatchAbandoned { game_match, reason } when a server dies or leaves mid-match: hand its players back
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
laravel-game-server = "0.2"
# fleets, servers and matches per laravel-organization organization: features = ["organization"]
laravel-rust = { version = "=0.5.0", .. }    # the crate needs Laravel Rust 0.5
```

The crate is built on Laravel Rust 0.5.0, which a `laravel new` app is on. Keep the app's
`laravel-rust` at `=0.5.0` or a later version this crate has moved to: two versions in one build
fail to compile. For Laravel Rust 0.4, use `laravel-game-server = "0.1"`.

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
laravel game-server:fleet-key eu-ranked                          # prints the key once, and its id
laravel game-server:fleet-key eu-ranked --list                   # its keys: used, revoked, live servers
laravel game-server:fleet-key eu-ranked --revoke 01K7X..         # no more servers; its own drain
laravel game-server:fleet-key eu-ranked --revoke 01K7X.. --now   # and its servers shut down now
laravel game-server:fleet-key eu-ranked --json                   # {"id", "fleet", "key"} for a script
```

```rust,no_run
# use laravel_game_server::FleetKey;
# async fn example() -> laravel::Result<()> {
let mut issued = FleetKey::issue("eu-ranked").await?;   // issued.plain_text is the key, shown once
let revoked = issued.key.revoke().await?;                // or .revoke().now() for a key that leaked
# Ok(()) }
```

A key is `{id}|{secret}`, kept only as its SHA-256 and compared in constant time. A fleet can
have several keys at once: issue the new one, move the servers to it, revoke the old one.

A revoked key registers no more servers, and the servers it registered drain: one with a match is
`draining`, which takes no new match, still reports the matches it has, and shuts down when the
last one ends; one with no match shuts down now. `--now` (`.revoke().now()`) shuts them all down
at once and abandons their matches. The command prints how many servers it drained or stopped;
revoking a key again says when it was revoked, and `--now` then stops the ones still draining.
`--json` prints the new key, the list or what a revoke did as JSON on stdout, for a deploy script.
With the `organization` feature, `--organization` names the organization by its slug or its id.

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
  ready again when its last match ends, or `draining` once its key is revoked. `shutdown` and
  `unhealthy` are final: a live server registers again, as a new server, when it's told
  `410 server_gone`.
- The routes are outside the `web` group (no session, no CSRF token) and always answer JSON.
  Registrations are limited per fleet key, counted once the key is checked, and a server's
  requests per server; on several app servers the limits need a shared cache store
  (`CACHE_STORE=database` or `redis`).
- A server may add labels of its own, but not a label key any fleet sets, so a server of one fleet
  can't pass for another's.
- Serve the app over `https://`: the fleet key, the server token and the signing secret go over
  the API's URL.
- An app's own routes for match servers can sign them in with the crate's guard:
  `route.middleware(Authenticate::via::<ServerTokens>())`, then `Authenticated<GameServer>`.

## Allocate a match

```rust,no_run
# use laravel_game_server::prelude::*;
# async fn example(red: Vec<u64>, blue: Vec<u64>) -> laravel::Result<()> {
let allocation = GameServers::allocate("eu")              // a fleet's region
    .label("mode", "ranked")                              // only servers with every label asked for
    .allocation_key("ticket-81")                          // a retry gets the same match
    .team("red", &red)
    .team("blue", &blue)                                  // a team's players play in the match
    .session(serde_json::json!({ "map": "dust" }))        // the server gets it with the match
    .await?;
for player in red.iter().chain(&blue) {
    let seat = allocation.seat(player);                   // Some(Seat { address, ports, token, .. })
    // send `player` their seat: their own token, never the others'
}
# Ok(()) }
```

```rust,no_run
# use laravel::prelude::*;
# use laravel_game_server::prelude::*;
# async fn example(match_id: laravel::str::Ulid, user_id: u64) -> laravel::Result<Json<Seat>> {
// A player who lost their connection, or whose token expired, while the match goes on:
let game_match = GameMatch::find_or_fail(match_id).await?;
Ok(Json(game_match.seat(user_id).await?))                // a join token signed now
# }
```

- It takes a live server of the region (and of `.fleet(..)`, a fleet of that region) with every
  label asked for, a heartbeat within its threshold and a free slot: the fullest first, then the
  oldest, as Agones' Packed. One transaction writes the match, locks the server's row
  (`FOR UPDATE SKIP LOCKED`) and claims the slot with one conditional `UPDATE`, so a slot goes to
  one match on any number of app servers. The server gets the match on its next heartbeat.
- **`NoServerReady`** (`503`, `Retry-After: 1`) when no server can take it, and nothing is
  written: try again in a moment. It's an expected answer, so a handler returns it with `?` and it
  isn't logged as an error or sent to the reporters (an error tracker).
- **The allocation key** is unique in the organization. A retry with the same players, in any
  order, while its match is allocated gets that match, with fresh join tokens; other players, or a
  match that ended, get `AllocationKeyUsed` (`409`). Two allocations at once with one key make one
  match.
- **Players** are the app's ids, as strings of 1 to 64 characters with no control character and
  no space at either end (Laravel trims a result's strings), 1 to 1,000 a match. A player
  given twice plays once, in the order first given. A player on two teams, two teams of one name,
  or a session over 16 KB of JSON is `Invalid` (`422`), and so is a fleet of another region.
- **Seats and join tokens**: `allocation.seat(player)` is a player's `Seat` (the match, the
  address, the ports, their join token and its expiry), `Serialize`, so a handler answers
  `Json(allocation.seat(user.id).or_abort(404)?)`. A join token is signed with the server's own
  secret and good for `GAME_SERVER_JOIN_TOKEN_TTL_SECONDS`, by the app server's clock against the
  match server's: keep both on NTP. It's the player's bearer credential: `Allocation`'s
  `Serialize` leaves the tokens out and its `Debug` hides them, as `Seat`'s does.
- **A player who reconnects** gets `game_match.seat(player).await?`: a token signed now, while the
  match is `allocated` (`MatchEnded` once it isn't). A player who isn't in the match is
  `NotInMatch` (`403`), so a seat route that passes the signed-in user answers a stranger with a
  `403`. The match's id is `allocation.match_id`; ids
  are `laravel::str::Ulid` (`id.parse::<laravel::str::Ulid>()?` from a request's string).
- `game_matches.allocated_at` is when its allocation began (the app server's clock at the start of
  its transaction), not when the slot was claimed, so two matches on one slot can overlap by a few
  milliseconds by their timestamps.

## Heartbeats, results and the sweeper

```text
POST /game/servers/{id}/heartbeat        Authorization: Bearer <server token>     every heartbeat_seconds
200 {"data": {"state": "allocated", "matches": [{"match_id": "01K7..", "players": ["7", "9"], "teams": [], "session": {}}]}}

POST /game/matches/{match_id}/result     Authorization: Bearer <server token>
{"placements": [{"player": "7", "place": 1}, {"player": "9", "place": 2}], "scores": {"7": 30}, "stats": {}, "then_shutdown": false}
200 {"data": {"match_id": "01K7..", "recorded": true}}

DELETE /game/servers/{id}                Authorization: Bearer <server token>
200 {"data": {"state": "shutdown", "matches": []}}
```

```rust,no_run
use laravel::event::{Event, listener};
use laravel_game_server::{MatchAbandoned, MatchCompleted};

#[listener]
pub async fn record(event: Event<MatchCompleted>) -> laravel::Result<()> {
    for placement in event.result.placements.iter() { /* placement.player finished placement.place */ }
    Ok(())
}

#[listener]
pub async fn requeue(event: Event<MatchAbandoned>) -> laravel::Result<()> {
    for player in event.game_match.players.iter() { /* back in the queue */ }
    Ok(())
}
```

- A heartbeat keeps a server healthy for its fleet's `heartbeat_every × unhealthy_after`, and
  answers every match it has now, not only the new ones, so a lost answer loses nothing.
- A result places every player of the match once: players who tie share a place, so place
  no-shows last together. Scores name any of them; stats are any JSON up to 16 KB. Sent again, it
  answers `recorded: false` and changes nothing. Another server's match is `404 unknown_match`;
  an abandoned one is `409 match_ended`.
- `"then_shutdown": true` takes the server out in the same transaction, so no match lands after
  it; any other match it had is abandoned. With `capacity` over 1, report the others first. A
  retry of that report, after a lost answer, is still `200 recorded: false`.
- `DELETE` shuts the server down and abandons its matches. A server that ended has no matches.
- `game-server:sweep` runs every five seconds on one server (keep `schedule:run` in cron every
  minute): a server past its threshold is `unhealthy`, and its matches are abandoned with
  `MatchAbandoned { reason: ServerUnhealthy }`. `game-server:prune` deletes, daily, the servers
  that ended more than `GAME_SERVER_PRUNE_AFTER_DAYS` ago, and the events published before then;
  matches and results stay.
- The events come at least once, as the match's organization. Each is written to
  `game_server_outbox` in the transaction that ended its match, and published after the commit.
  The `game-server:outbox` tick, every second in each of the app's long-lived processes,
  publishes what's left: at once if the app server died before publishing, a minute later if it
  died while publishing or a listener failed (its error is reported and kept on the row), to
  every listener again. `event.game_match.id` is the same on each delivery: a listener that
  mustn't count a match twice drops one it has seen.
- Laravel's input middleware trims every string of a body and turns an empty one into `null`,
  inside `stats` too.

## When a call is refused

```rust,no_run
# use laravel_game_server::prelude::*;
# async fn example(players: Vec<u64>) -> laravel::Result<()> {
match GameServers::allocate("eu").players(&players).await {
    Ok(allocation) => { /* send each player the address and their own join token */ }
    Err(error) if error.is_no_server_ready() => { /* try again in a moment */ }
    Err(error) => return Err(error),
}
# Ok(()) }
```

Each refusal is an `Error` with a check on `laravel::Error` (`is_unknown_fleet_key()`, ..), a plain
`message()`, and a `code()`. A JSON client gets `{"message", "error", ..fields}`, never a key, a
token or a secret. The reference lists them all. A handler may return any of them with `?`: they
answer their status, and only `Config` (a `500`) is reported; `NoServerReady`'s `503` isn't.

## Test your app

```rust,no_run
# use laravel::testing::prelude::*;
# use laravel::time::ToSpan;
# use laravel_game_server::prelude::*;
use laravel_game_server::testing::{self, JoinToken};       // the client crate's, re-exported
# async fn example(app: Application) -> laravel::Result<()> {
let server = testing::ready_server("eu-ranked").await;       // registered and ready: 127.0.0.1:7777
let packed = testing::ready_server("eu-ranked").capacity(2).label("version", "1.4.2").await;
let allocation = GameServers::allocate("eu").players(["7", "9"]).await?;
assert_eq!(allocation.server_id, server.id);
let seat = allocation.seat("7").unwrap();
JoinToken::verify(&server.signing_secret, &seat.token, std::time::SystemTime::now())?;

// The match server's report, as that server:
app.post(format!("/game/matches/{}/result", allocation.match_id))
    .token(&server.token)
    .json(serde_json::json!({ "placements": [{ "player": "7", "place": 1 }, { "player": "9", "place": 2 }] }))
    .await
    .assert_ok();

app.travel(61.seconds());                                     // a listener failed: its lease is over
app.tick("game-server:outbox").await?;                        // the outbox sends the event again
testing::sweep().await;                                       // the sweeper, now: MatchAbandoned
# Ok(()) }
```

`ready_server` goes through the same code as a registration, in the current organization: at
`127.0.0.1` with a `game` port of 7777 and a capacity of 1, its fleet's labels, unless
`.address(..)`, `.port(..)`, `.label(..)` or `.capacity(..)` says otherwise. `server.token` calls
the match servers' routes as that server, and `server.signing_secret` checks a join token with
`testing::JoinToken::verify`, the client crate's, so an app's tests need no other dependency. A
test that uses the client crate's prelude too imports one crate's `GameServer`, `ServerState` and
`Error` by path, as both preludes name them. With the
`organization` feature, `game_fleet_keys`, `game_servers`, `game_matches` and `match_results` are
behind laravel-organization's guard: a test counts them inside an organization or with
`GameMatch::without_organization_scope()`, as `app.assert_database_count("game_matches", ..)`
outside one is refused. A match server's own tests use the client crate's fake.

## Organizations

With the `organization` feature, a fleet key belongs to the laravel-organization organization
current when it's issued (`--organization <slug or id>` from the console), and a server registered with it
belongs to that organization and acts only in it, whatever it sends. Issuing a key or allocating
a match with no organization current is `Config` (`500`), rather than act in none; without the
feature everything is organization `0`'s.

A route that allocates before sign-in, as a game client's guest queue on an organization's own
domain, takes laravel-organization 0.5's `route.middleware(IdentifyOrganization::guests())`: it
makes the organization current from its domain, subdomain, path or header, asks for no user, and
so `GameServers::allocate(..)` there is the organization's. The match servers' own routes need
neither middleware: their key says whose they are.

With laravel-organization's `DatabasePerOrganization`, the crate's tables stay in the central
database by themselves, and no organization's database needs them: `FleetKey::issue`,
`GameServers::allocate`, `seat`, `revoke`, the commands, the match servers' routes and `testing`
go there from inside an organization. Your own queries of its models inside an organization go
there with `central(..)`, and past the guard that keeps a scoped model's table to the
organization's database with `without_organization_scope(..)`; `scoped()` still keeps them to the
organization:

```rust,no_run
# use laravel_game_server::prelude::*;
# #[cfg(feature = "organization")]
# async fn example(match_id: laravel::str::Ulid) -> laravel::Result<()> {
use laravel_organization::prelude::*;                         // central, without_organization_scope
let game_match =
    central(|| without_organization_scope(GameMatch::scoped().find_or_fail(match_id))).await?;
# Ok(()) }
```

Your `MatchCompleted` and `MatchAbandoned` listeners run as the match's organization, on its
database: read the users, and the rest of the central tables, with `central(|| User::find(id))`.

## Many app servers at once

Allocation, heartbeats, the sweeper and results are each one conditional statement or one claim
of a row in a transaction, so they're safe on any number of app servers; none uses a cache lock,
which deadlocks on MySQL in Laravel Rust 0.5.0. Every end of a match or a server locks the
server's row first, so an allocation either commits before a `then_shutdown` report (and its
match is handed back with the shutdown) or skips the server. The tests race several apps as
servers on SQLite, PostgreSQL 16 and MySQL 8.4, and run a real match server against a real app
over HTTP.

## Testing the crate

```text
cargo test --all-features --features laravel/database-sqlite
TEST_DATABASE_URL=postgres://postgres:password@127.0.0.1:5432/game_server cargo test --all-features --features laravel/database-postgres --lib --tests
```

MIT licensed.
