//! The fake app, for a game's tests: a registered, ready server, matches assigned from the test,
//! join tokens signed for them, and the reports kept. Step 4 builds it; the signatures are the
//! sketch's.

use crate::GameServer;
use crate::protocol::{Assignment, ReportRequest};

/// The app a [`GameServer::fake`] talks to.
///
/// ```no_run
/// use laravel_game_server_client::prelude::*;
///
/// # async fn example() -> Result<(), laravel_game_server_client::Error> {
/// let (server, app) = GameServer::fake();
/// let assignment = app.assign(Assignment::new(["7", "9"]));
/// let token = app.join_token(&assignment.match_id, "7");
/// server.verify_join(&token).await?;
/// server.report(&assignment).place("7", 1).await?;
/// assert_eq!(app.report(&assignment.match_id).unwrap().placements[0].place, 1);
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub struct FakeApp {
    _todo: (),
}

impl GameServer {
    /// A registered, ready server and the fake app it talks to, with no network.
    #[must_use]
    pub fn fake() -> (Self, FakeApp) {
        todo!("step 4")
    }
}

impl FakeApp {
    /// Allocate `assignment` to the server: its next heartbeat brings it.
    pub fn assign(&self, assignment: Assignment) -> Assignment {
        let _ = assignment;
        todo!("step 4")
    }

    /// A join token for `player` in `match_id`, signed as the app signs them.
    #[must_use]
    pub fn join_token(&self, match_id: &str, player: &str) -> String {
        let _ = (match_id, player);
        todo!("step 4")
    }

    /// The report the server made for `match_id`, if it made one.
    #[must_use]
    pub fn report(&self, match_id: &str) -> Option<ReportRequest> {
        let _ = match_id;
        todo!("step 4")
    }

    /// Take the server out, as the sweeper does: its next heartbeat is refused with `Gone`.
    pub fn take_out(&self) {
        todo!("step 4")
    }
}

impl Assignment {
    /// An assignment of `players`, with a new match id, for [`FakeApp::assign`].
    ///
    /// ```no_run
    /// use laravel_game_server_client::protocol::Assignment;
    ///
    /// let assignment = Assignment::new(["7", "9"]).team("red", ["7"]).team("blue", ["9"]);
    /// ```
    #[must_use]
    pub fn new<P: ToString>(players: impl IntoIterator<Item = P>) -> Self {
        let _ = players.into_iter().map(|player| player.to_string());
        todo!("step 4")
    }

    /// Add the team `name` of `players`.
    #[must_use]
    pub fn team<P: ToString>(self, name: &str, players: impl IntoIterator<Item = P>) -> Self {
        let _ = (name, players.into_iter().map(|player| player.to_string()));
        todo!("step 4")
    }

    /// Hand the server `session`.
    #[must_use]
    pub fn session(self, session: serde_json::Value) -> Self {
        let _ = session;
        todo!("step 4")
    }
}
