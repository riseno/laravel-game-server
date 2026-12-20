//! `testing::ready_server`: a server that allocation finds, without a match server.

use std::collections::BTreeMap;
use std::fmt;
use std::future::{Future, IntoFuture};
use std::pin::Pin;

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
            .field("id", &format_args!("{}", self.id))
            .finish_non_exhaustive()
    }
}

/// A server of `fleet` at `127.0.0.1` with a `game` port of 7777 and a capacity of 1, unless the
/// chain says otherwise, registered through the same code as `POST {path}/servers` with a new
/// fleet key, and ready, so `GameServers::allocate` finds it. With the `organization` feature it's
/// the current organization's, as the key is.
///
/// ```no_run
/// use std::time::SystemTime;
/// use laravel_game_server::prelude::*;
/// use laravel_game_server::testing;
/// use laravel_game_server_client::JoinToken;
///
/// # async fn example() -> laravel::Result<()> {
/// let server = testing::ready_server("eu-ranked").await;
/// let allocation = GameServers::allocate("eu").players(["7"]).await?;
/// assert_eq!(allocation.server_id, server.id);
/// let join = JoinToken::verify(&server.signing_secret, &allocation.join_tokens["7"], SystemTime::now()).unwrap();
/// assert_eq!(join.player, "7");
///
/// // Two matches at once, on a server of its own version:
/// let packed = testing::ready_server("eu-ranked").capacity(2).label("version", "1.4.2").await;
/// # Ok(()) }
/// ```
///
/// # Panics
///
/// When awaited, if the fleet isn't defined, the provider isn't registered, the registration
/// is one the app refuses, or the database can't be written, with the error that says which.
pub fn ready_server(fleet: &str) -> PendingTestServer {
    PendingTestServer {
        fleet: fleet.to_owned(),
        registration: Registration {
            address: "127.0.0.1".to_owned(),
            ports: BTreeMap::from([("game".to_owned(), 7777)]),
            capacity: 1,
            labels: BTreeMap::new(),
        },
    }
}

/// A test's server on its way: [`ready_server`] starts it, its address, ports, labels and capacity
/// chain on, and awaiting registers it and makes it ready.
///
/// ```no_run
/// # async fn example() {
/// let server = laravel_game_server::testing::ready_server("eu-ranked")
///     .address("10.0.0.7")
///     .port("voice", 7778)
///     .label("version", "1.4.2")
///     .capacity(4)
///     .await;
/// # }
/// ```
#[derive(Debug)]
#[must_use = "a test's server is registered when it's awaited"]
pub struct PendingTestServer {
    fleet: String,
    registration: Registration,
}

impl PendingTestServer {
    /// Where players connect, `127.0.0.1` unless it's set.
    ///
    /// ```no_run
    /// # async fn example() {
    /// let server = laravel_game_server::testing::ready_server("eu-ranked").address("10.0.0.7").await;
    /// # }
    /// ```
    pub fn address(mut self, address: impl Into<String>) -> Self {
        self.registration.address = address.into();
        self
    }

    /// A port by name, beside `game` at 7777 (or in its place, as `.port("game", ..)`).
    ///
    /// ```no_run
    /// # async fn example() {
    /// let server = laravel_game_server::testing::ready_server("eu-ranked").port("voice", 7778).await;
    /// # }
    /// ```
    pub fn port(mut self, name: impl Into<String>, port: u16) -> Self {
        self.registration.ports.insert(name.into(), port);
        self
    }

    /// One of the server's own labels, beside its fleet's, as a match server's registration has.
    ///
    /// ```no_run
    /// # async fn example() {
    /// let server = laravel_game_server::testing::ready_server("eu-ranked").label("version", "1.4.2").await;
    /// # }
    /// ```
    pub fn label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.registration.labels.insert(key.into(), value.into());
        self
    }

    /// How many matches it runs at once: 1 unless it's set.
    ///
    /// ```no_run
    /// # async fn example() {
    /// let server = laravel_game_server::testing::ready_server("eu-ranked").capacity(2).await;
    /// # }
    /// ```
    pub const fn capacity(mut self, capacity: u32) -> Self {
        self.registration.capacity = capacity;
        self
    }
}

/// Registers the server and makes it ready: see [`ready_server`].
impl IntoFuture for PendingTestServer {
    type Output = TestServer;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let fleet = self.fleet.clone();
            register_ready(self).await.unwrap_or_else(|error| {
                panic!(
                    "testing::ready_server({fleet:?}) couldn't register a server: {error} (it needs GameServerServiceProvider with the fleet, and the crate's migrations run)"
                )
            })
        })
    }
}

/// The ready server `pending` describes, with a key of its own.
async fn register_ready(pending: PendingTestServer) -> laravel::Result<TestServer> {
    let key = FleetKey::issue(&pending.fleet).await?.key;
    let registered = lifecycle::register(&key, pending.registration).await?;
    let id: Ulid = registered.id.parse()?;
    let server = unscoped(|| GameServer::find(id))
        .await?
        .ok_or_else(|| laravel::Error::msg("the server's row is gone"))?;
    lifecycle::ready(&server).await?;
    Ok(TestServer {
        id,
        token: registered.token,
        signing_secret: registered.signing_secret,
    })
}
