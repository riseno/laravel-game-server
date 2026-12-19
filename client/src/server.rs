//! The match server's handle on the app: registration, heartbeats, assignments, join tokens,
//! reports and shutdown. Step 4 builds it; the signatures are the sketch's.

use crate::protocol::{Assignment, ServerState};
use crate::{Error, Join, PendingReport, Registration};

/// A registered match server. [`register`](Self::register) starts its heartbeats on a tokio task,
/// which runs until [`shutdown`](Self::shutdown) or until the app takes the server out. Clones
/// share the one registration, so the game's tasks can each hold one.
///
/// ```no_run
/// use laravel_game_server_client::prelude::*;
///
/// # async fn example(fleet_key: String, token: String) -> Result<(), laravel_game_server_client::Error> {
/// let server = GameServer::register(
///     Registration::new("https://app.example.com/game", fleet_key).address("203.0.113.7").port("game", 7777),
/// )
/// .await?;
/// server.ready().await?;
/// while let Some(assignment) = server.next_assignment().await? {
///     let join = server.verify_join(&token).await?;
///     server.report(&assignment).place(&join.player, 1).await?;
/// }
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub struct GameServer {
    _todo: (),
}

impl GameServer {
    /// Register with the app as a server of the fleet key's fleet, then send heartbeats in the
    /// background, every period the app gave. The server is `registering` until
    /// [`ready`](Self::ready).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a registration without an address or a port, [`Error::Refused`]
    /// when the app refuses it (such as `unknown_fleet_key`), and [`Error::Http`] when it can't be
    /// reached.
    pub async fn register(registration: Registration) -> Result<Self, Error> {
        let _ = registration;
        todo!("step 4")
    }

    /// The server's id, as the app gave it.
    #[must_use]
    pub fn id(&self) -> &str {
        todo!("step 4")
    }

    /// The server's state, as the app last answered.
    #[must_use]
    pub fn state(&self) -> ServerState {
        todo!("step 4")
    }

    /// Tell the app the server can take a match.
    ///
    /// # Errors
    ///
    /// [`Error::Gone`] when the app took the server out, and [`Error::Http`] when it can't be
    /// reached.
    pub async fn ready(&self) -> Result<(), Error> {
        todo!("step 4")
    }

    /// The next match the app allocated here, once a heartbeat brings it; `Ok(None)` once the
    /// server is shut down.
    ///
    /// # Errors
    ///
    /// [`Error::Gone`] when the app took the server out: register again.
    pub async fn next_assignment(&self) -> Result<Option<Assignment>, Error> {
        todo!("step 4")
    }

    /// The matches the server has now.
    #[must_use]
    pub fn assignments(&self) -> Vec<Assignment> {
        todo!("step 4")
    }

    /// The claims of a player's join token, checked locally: this server's secret signed it, it
    /// hasn't expired, and its match is one of this server's. For a match it doesn't know yet, it
    /// sends a heartbeat at once and looks again.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidJoinToken`], [`Error::JoinTokenExpired`] and [`Error::UnknownMatch`].
    pub async fn verify_join(&self, token: &str) -> Result<Join, Error> {
        let _ = token;
        todo!("step 4")
    }

    /// Report `assignment`'s result: chain the placements, scores and stats, then await it. Safe
    /// to retry: the app applies a match's result once.
    pub fn report(&self, assignment: &Assignment) -> PendingReport {
        let _ = assignment;
        todo!("step 4")
    }

    /// Deregister, and stop the heartbeats. The app hands back any match the server still had.
    ///
    /// # Errors
    ///
    /// [`Error::Http`] when the app can't be reached.
    pub async fn shutdown(&self) -> Result<(), Error> {
        todo!("step 4")
    }
}
