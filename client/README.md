# laravel-game-server-client

The match server's side of [laravel-game-server](https://github.com/riseno/laravel-game-server):
register with a fleet key, send heartbeats, get the matches the app allocates, check players'
join tokens locally, and report results. For tokio and Bevy servers, with a fake for tests. It has
no Laravel dependency: reqwest, tokio, serde and HMAC.

> Pass 1 is in progress: the wire types and join tokens are built; `GameServer` and the fake come
> in step 4.

## At a glance

```toml
laravel-game-server-client = "0.1"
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

- **Heartbeats** go out every period the app gives, on a tokio task. When the app takes the server
  out (it missed its heartbeats), `next_assignment` returns `Err(Error::Gone)`: register again.
- **`verify_join`** checks the token's HMAC signature with this server's secret and its expiry,
  without calling the app; for a match the server hasn't heard of yet, it asks the app once.
- **`report(..).then_shutdown()`** reports and shuts down in one request, so no match lands in
  between.
- **Tests**: `let (server, app) = GameServer::fake();` gives a ready server and the app it talks
  to: `app.assign(Assignment::new(["7", "9"]))`, `app.join_token(..)`, `app.report(..)`.
- **Other languages** speak the same HTTP API; the `protocol` module and `JoinToken` document the
  bodies and the token format.

MIT licensed.
