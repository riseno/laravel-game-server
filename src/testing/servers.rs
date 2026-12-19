//! `testing::ready_server`: a server that allocation finds, without a match server.

use std::collections::BTreeMap;
use std::fmt;

use laravel::str::Ulid;

use crate::integrations::organization::unscoped;
use crate::models::lifecycle::{self, Registration};
use crate::{FleetKey, GameServer};

/// A server registered for a test, with its credentials, as a match server would hold them.
/// `Debug` hides the token and the secret.
///
/// ```no_run
/// use laravel_game_server::testing;
///
/// # async fn example() {
/// let server = testing::ready_server("eu-ranked").await;
/// println!("{server:?}");     // TestServer { id: 01K7.., .. }
/// # }
/// ```
#[non_exhaustive]
pub struct TestServer {
    pub id: Ulid,
    /// Its server token, the bearer token of its routes.
    pub token: String,
    /// The secret its join tokens are signed with, for the client crate's `JoinToken::verify`.
    pub signing_secret: String,
}

impl fmt::Debug for TestServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TestServer")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// A server of `fleet` at `127.0.0.1` with a `game` port of 7777 and a capacity of 1,
/// registered through the same code as `POST {path}/servers` with a new fleet key, and ready,
/// so `GameServers::allocate` finds it. With the `organization` feature it's the current
/// organization's, as the key is.
///
/// ```no_run
/// use std::time::SystemTime;
/// use laravel_game_server::prelude::*;
/// use laravel_game_server::testing;
/// use laravel_game_server_client::JoinToken;
///
/// # async fn example() -> laravel::Result<()> {
/// let server = testing::ready_server("eu-ranked").await;
/// let allocation = GameServers::allocate(AllocationRequest::new("eu").players(["7"])).await?;
/// assert_eq!(allocation.server_id, server.id);
/// let join = JoinToken::verify(&server.signing_secret, &allocation.join_tokens["7"], SystemTime::now()).unwrap();
/// assert_eq!(join.player, "7");
/// # Ok(()) }
/// ```
///
/// # Panics
///
/// When the fleet isn't defined, the provider isn't registered, or the database can't be
/// written, with the error that says which.
pub async fn ready_server(fleet: &str) -> TestServer {
    register_ready(fleet).await.unwrap_or_else(|error| {
        panic!(
            "testing::ready_server({fleet:?}) couldn't register a server: {error} (it needs GameServerServiceProvider with the fleet, and the crate's migrations run)"
        )
    })
}

/// A ready server of `fleet`, with a key of its own, as `ready_server` describes.
async fn register_ready(fleet: &str) -> laravel::Result<TestServer> {
    let key = FleetKey::issue(fleet).await?.key;
    let registration = Registration {
        address: "127.0.0.1".to_owned(),
        ports: BTreeMap::from([("game".to_owned(), 7777)]),
        capacity: 1,
        labels: BTreeMap::new(),
    };
    let registered = lifecycle::register(&key, registration).await?;
    let id: Ulid = registered.id.parse()?;
    let server = unscoped(GameServer::find(id))
        .await?
        .ok_or_else(|| laravel::Error::msg("the server's row is gone"))?;
    lifecycle::ready(&server).await?;
    Ok(TestServer {
        id,
        token: registered.token,
        signing_secret: registered.signing_secret,
    })
}
