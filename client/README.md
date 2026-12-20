# laravel-game-server-client

The match server's side of [laravel-game-server](https://github.com/riseno/laravel-game-server):
register with a fleet key, send heartbeats, get the matches the app allocates, check players'
join tokens locally, and report results. For tokio and Bevy servers, with a fake for tests. It has
no Laravel dependency: hyper, rustls, tokio, serde and HMAC.

## At a glance

```toml
laravel-game-server-client = "0.1"     # HTTPS on aws-lc-rs, or on ring: see HTTPS
```

```rust,no_run
use laravel_game_server_client::prelude::*;

# async fn example(fleet_key: String, token: String) -> Result<(), laravel_game_server_client::Error> {
let server = GameServer::register(
    Registration::new("https://app.example.com/game", fleet_key)   // the app's URL and GAME_SERVER_PATH
        .address("203.0.113.7")                                     // where players connect
        .port("game", 7777),
)
.await?;                                                            // heartbeats start in the background
server.ready().await?;

while let Some(assignment) = server.next_assignment().await? {      // a match the app allocated here
    let join = server.verify_join(&token).await?;                   // each player's token, checked locally
    server.report(&assignment).place(&join.player, 1).await?;       // the app applies it once
}
# Ok(()) }
```

`let (server, app) = GameServer::fake();` gives a game's tests a ready server and the app it
talks to. Servers in other languages speak the same HTTP API: the `protocol` module and
`JoinToken` document the bodies and the token format.

## Contents

- [The match server](#the-match-server)
- [Testing a match server](#testing-a-match-server)
- [HTTPS](#https)

## The match server

```rust,no_run
use laravel_game_server_client::prelude::*;

# async fn example(fleet_key: String, token: String) -> Result<(), laravel_game_server_client::Error> {
let server = GameServer::register(
    Registration::new("https://app.example.com/game", fleet_key)    // the app's URL and GAME_SERVER_PATH
        .address("203.0.113.7")                                      // where players connect
        .port("game", 7777)
        .label("version", "1.4.2")                                   // allocations can ask for it
        .capacity(2),                                                // matches at once: 1 unless set
)
.await?;                                                             // heartbeats start in the background
server.ready().await?;

while let Some(assignment) = server.next_assignment().await? {      // each match the app allocates here, once
    // start assignment.match_id with assignment.players, assignment.teams and assignment.session
    let join = server.verify_join(&token).await?;                    // each player's join token, checked here
    server.report(&assignment).place_team("red", 1).place_team("blue", 2).score("7", 30).await?;
}
server.shutdown().await?;                                            // on SIGTERM: the app hands back its matches
# Ok(()) }
```

- **Heartbeats** go out every period the app gave, on a tokio task. A failed one is logged and the
  next tick sends another; the app's sweeper decides health. When the sweeper takes the server out
  (it missed its heartbeats), `next_assignment` returns `Err(Error::Gone)`: register again, as a
  new server.
- **`Draining`** is `state()` once the server's fleet key is revoked: it gets no new match, and
  its matches go on to their reports. With its last match reported, it's `Shutdown` and
  `next_assignment` returns `Ok(None)`. A server with no match when its key is revoked, or any
  server of a key revoked `--now`, is `Shutdown` at its next heartbeat, with `Ok(None)` too, not
  `Gone`: register again with a new key if it should go on.
- **`verify_join`** checks the token's HMAC signature with this server's secret and its expiry
  without calling the app. For a match a heartbeat hasn't brought yet, it sends one at once;
  players who arrive together share it, and such heartbeats are a second apart at least, so a
  replayed old token can't use up the server's request limit.
- **`report(..)`** places every player of the match once (players who tie share a place); the app
  applies it once, so a retry is safe, and the match leaves `assignments()` at once.
  `.then_shutdown()` reports and shuts down in one request, so no match lands in between;
  `next_assignment` then returns `Ok(None)`. Awaiting it makes the app's own checks first
  (`ReportRequest::check`): a report the app would refuse, such as one that leaves a player out,
  is `Err(Error::Invalid(..))` naming the player, and isn't sent.
- **After a shutdown** (`shutdown()` or a `then_shutdown` report), `ready` and `verify_join` are
  `Err(Error::ShutDown)`, a second `shutdown()` is `Ok`, and a report still goes to the app, so a
  retry after a lost answer learns what the app kept.
- `GameServer` is `Clone + Send + Sync`: give each of the game's tasks a clone. A Bevy server runs
  it on a tokio runtime and passes assignments to its systems over a channel.
- Requests time out after 10 s. `Debug` hides the server token and the signing secret, and no log
  line holds them.

## Testing a match server

```rust,no_run
use laravel_game_server_client::prelude::*;

# async fn example() -> Result<(), laravel_game_server_client::Error> {
let (server, app) = GameServer::fake();                 // a ready server and the app it talks to
let assignment = app.assign(Assignment::new(["7", "9"]).team("red", ["7"]).team("blue", ["9"]));
assert_eq!(server.next_assignment().await?, Some(assignment.clone()));
server.verify_join(&app.join_token(&assignment.match_id, "7")).await?;
server.report(&assignment).place_team("red", 1).place_team("blue", 2).await?;
assert_eq!(app.report(&assignment.match_id).unwrap().placements[0].place, 1);
app.take_out();                                         // as the sweeper would: next_assignment is Err(Gone)
# Ok(()) }
```

The fake runs the same code as a real server above the HTTP layer and answers as the app does:
it answers a repeated report as done, refuses one for a match it handed back, and hands back the
matches of a server that shut down. `app.expired_join_token(..)` tests a player whose token ran
out; `app.drain()` revokes the server's key (`Draining`, then `Shutdown` with its last report)
and `app.drain_now()` revokes it `--now`. It takes every match a test assigns, whatever the
server's capacity. It needs a tokio runtime, and its server beats every 10 ms, so an assigned
match arrives at once.

## HTTPS

```toml
laravel-game-server-client = "0.1"                                                    # aws-lc-rs
laravel-game-server-client = { version = "0.1", default-features = false, features = ["ring"] }
```

The client speaks HTTPS with rustls on its default provider, aws-lc-rs, whose key exchange is
post-quantum first (X25519MLKEM768). aws-lc-rs compiles C, so its build needs a C compiler. Where
that's hard, the `ring` feature builds ring instead, which has no post-quantum key exchange (and
which rustls deprecates for it). With both features on, aws-lc-rs is used.

Either way the provider is given to this crate's HTTP client alone: nothing is installed for the
process, so a game that uses rustls elsewhere chooses its own. The client is hyper's, not
reqwest's, so a game's own reqwest is built with the features it asks for, and no more: cargo
turns a crate's features on for every user of it in a build. (rustls's provider features are
shared the same way: a game that builds its own `rustls::ClientConfig::builder()` on the other
provider installs one with `CryptoProvider::install_default`, as rustls says to when both are
on.) The app's certificate is checked against the system's CA certificates: install them
(`ca-certificates`) in the server's image, or `register` is `Error::Invalid` saying so.

`Registration::new` takes an `https://` API URL, or `http://` to this machine (`localhost`,
`127.0.0.1`, `::1`) for local tests: over `http://` the fleet key, the server token and the
signing secret cross the network in the clear. On a network you trust, such as one between
containers, `.allow_insecure_http()` takes `http://` to another machine. No redirect is followed,
so the key and the token go to the API URL's host alone. Requests speak HTTP/1.1.

MIT licensed.
