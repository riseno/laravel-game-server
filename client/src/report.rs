//! A match's result, as the server reports it. Step 4 builds it; the signatures are the sketch's.

use std::future::{Future, IntoFuture};
use std::pin::Pin;

use crate::Error;

/// A report on its way: [`GameServer::report`](crate::GameServer::report) starts it, the
/// placements, scores and stats chain on, and awaiting sends it.
///
/// ```no_run
/// # async fn example(server: laravel_game_server_client::GameServer, assignment: laravel_game_server_client::protocol::Assignment) -> Result<(), laravel_game_server_client::Error> {
/// server.report(&assignment).place("7", 1).place("9", 2).score("7", 30).await?;
/// # Ok(()) }
/// ```
#[derive(Debug)]
#[must_use = "a report is sent when it's awaited"]
pub struct PendingReport {
    _todo: (),
}

impl PendingReport {
    /// Where `player` finished: 1 for the winner. Players who tie share a place.
    pub fn place(self, player: impl Into<String>, place: u32) -> Self {
        let _ = (player.into(), place);
        todo!("step 4")
    }

    /// Where every player of the team `team` finished.
    pub fn place_team(self, team: &str, place: u32) -> Self {
        let _ = (team, place);
        todo!("step 4")
    }

    /// `player`'s score.
    pub fn score(self, player: impl Into<String>, score: i64) -> Self {
        let _ = (player.into(), score);
        todo!("step 4")
    }

    /// Anything else about the match, such as kills by weapon: any JSON up to 16 KB.
    pub fn stats(self, stats: serde_json::Value) -> Self {
        let _ = stats;
        todo!("step 4")
    }

    /// Shut the server down with this report, in the same request, so no match lands in between.
    pub fn then_shutdown(self) -> Self {
        todo!("step 4")
    }
}

impl IntoFuture for PendingReport {
    type Output = Result<(), Error>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async { todo!("step 4") })
    }
}
