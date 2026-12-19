//! `testing::ready_server`. Step 2 builds it; the signatures are the sketch's.

use std::fmt;

use laravel::str::Ulid;

/// A server registered for a test, with its credentials, as a match server would hold them.
/// `Debug` hides the token and the secret.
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

/// A server of `fleet`, registered through the same code as `POST {path}/servers` with a new
/// fleet key, and ready, so `GameServers::allocate` finds it.
///
/// ```no_run
/// # async fn example() {
/// let server = laravel_game_server::testing::ready_server("eu-ranked").await;
/// # }
/// ```
///
/// # Panics
///
/// When the fleet isn't defined, or the database can't be written.
pub async fn ready_server(fleet: &str) -> TestServer {
    let _ = fleet;
    todo!("step 2")
}
