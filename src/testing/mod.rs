//! Helpers for an app's tests: a ready server that allocation finds, the sweeper run now, and
//! the join tokens' check.

mod servers;
mod sweeper;

/// The client crate's join tokens, so an app's test checks a seat's token without depending on
/// `laravel-game-server-client` itself.
///
/// ```no_run
/// use laravel_game_server::prelude::*;
/// use laravel_game_server::testing::{self, JoinToken};
///
/// # async fn example() -> laravel::Result<()> {
/// let server = testing::ready_server("eu-ranked").await;
/// let allocation = GameServers::allocate("eu").players(["7"]).await?;
/// let seat = allocation.seat("7").unwrap();
/// let join = JoinToken::verify(&server.signing_secret, &seat.token, std::time::SystemTime::now())?;
/// assert_eq!(join.player, "7");
/// # Ok(()) }
/// ```
pub use laravel_game_server_client::JoinToken;
pub use servers::{PendingTestServer, TestServer, ready_server};
pub use sweeper::sweep;
