//! A match's result, as the server reports it, and the checks the app makes on it.

use std::collections::{BTreeMap, BTreeSet};
use std::future::{Future, IntoFuture};
use std::pin::Pin;

use crate::protocol::{Assignment, Placement, ReportRequest, Team};
use crate::{Error, GameServer};

/// The most bytes of JSON a result's stats can be.
const LARGEST_STATS: usize = 16 * 1_024;

/// A report on its way: [`GameServer::report`] starts it, the placements, scores and stats chain
/// on, and awaiting sends it.
///
/// ```no_run
/// # async fn example(server: laravel_game_server_client::GameServer, assignment: laravel_game_server_client::protocol::Assignment) -> Result<(), laravel_game_server_client::Error> {
/// server.report(&assignment).place("7", 1).place("9", 2).score("7", 30).await?;
/// # Ok(()) }
/// ```
#[derive(Debug)]
#[must_use = "a report is sent when it's awaited"]
pub struct PendingReport {
    server: GameServer,
    match_id: String,
    players: Vec<String>,
    teams: Vec<Team>,
    body: ReportRequest,
    /// The first `place_team` of a team the match doesn't have.
    unknown_team: Option<Error>,
}

impl PendingReport {
    pub(crate) fn new(server: GameServer, assignment: &Assignment) -> Self {
        Self {
            server,
            match_id: assignment.match_id.clone(),
            players: assignment.players.clone(),
            teams: assignment.teams.clone(),
            body: ReportRequest {
                placements: Vec::new(),
                scores: BTreeMap::new(),
                stats: serde_json::json!({}),
                then_shutdown: false,
            },
            unknown_team: None,
        }
    }

    /// Where `player` finished: 1 for the winner. Players who tie share a place. The app takes a
    /// report that places every player of the match once.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, assignment: laravel_game_server_client::protocol::Assignment) -> Result<(), laravel_game_server_client::Error> {
    /// server.report(&assignment).place("7", 1).place("9", 2).place("4", 2).await?;
    /// # Ok(()) }
    /// ```
    pub fn place(mut self, player: impl Into<String>, place: u32) -> Self {
        self.body.placements.push(Placement {
            player: player.into(),
            place,
        });
        self
    }

    /// Where every player of the team `team` finished, as the assignment's teams have them.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, assignment: laravel_game_server_client::protocol::Assignment) -> Result<(), laravel_game_server_client::Error> {
    /// server.report(&assignment).place_team("red", 1).place_team("blue", 2).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// Awaiting the report is [`Error::Invalid`] if the match has no team `team`.
    pub fn place_team(mut self, team: &str, place: u32) -> Self {
        match self.teams.iter().find(|candidate| candidate.name == team) {
            Some(found) => {
                for player in &found.players {
                    self.body.placements.push(Placement {
                        player: player.clone(),
                        place,
                    });
                }
            }
            None => {
                let teams: Vec<&str> = self.teams.iter().map(|team| team.name.as_str()).collect();
                let unknown = Error::Invalid(format!(
                    "report(..).place_team({team:?}, {place}): match {} has no team {team:?}; its teams are {teams:?}",
                    self.match_id
                ));
                self.unknown_team.get_or_insert(unknown);
            }
        }
        self
    }

    /// `player`'s score: any whole number, for a player of the match.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, assignment: laravel_game_server_client::protocol::Assignment) -> Result<(), laravel_game_server_client::Error> {
    /// server.report(&assignment).place("7", 1).place("9", 2).score("7", 30).score("9", -5).await?;
    /// # Ok(()) }
    /// ```
    pub fn score(mut self, player: impl Into<String>, score: i64) -> Self {
        self.body.scores.insert(player.into(), score);
        self
    }

    /// Anything else about the match, such as kills by weapon: any JSON up to 16 KB.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, assignment: laravel_game_server_client::protocol::Assignment) -> Result<(), laravel_game_server_client::Error> {
    /// let stats = serde_json::json!({"kills": {"7": 12, "9": 4}});
    /// server.report(&assignment).place("7", 1).place("9", 2).stats(stats).await?;
    /// # Ok(()) }
    /// ```
    pub fn stats(mut self, stats: serde_json::Value) -> Self {
        self.body.stats = stats;
        self
    }

    /// Shut the server down with this report, in the same request, so no match lands in between:
    /// the server's last request. Any other match it still has is handed back.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, assignment: laravel_game_server_client::protocol::Assignment) -> Result<(), laravel_game_server_client::Error> {
    /// server.report(&assignment).place("7", 1).place("9", 2).then_shutdown().await?;
    /// assert!(server.next_assignment().await?.is_none());
    /// # Ok(()) }
    /// ```
    pub const fn then_shutdown(mut self) -> Self {
        self.body.then_shutdown = true;
        self
    }
}

/// Checks the report as the app does ([`ReportRequest::check`]), then sends it. Safe to retry:
/// the app applies a match's result once, and answers a repeat as done.
///
/// # Errors
///
/// [`Error::Invalid`], before anything is sent, for a report the app would refuse (naming the
/// player to place, for one) or a `place_team` of a team the match doesn't have;
/// [`Error::Refused`] when the app refuses it (`404 unknown_match`, or `409 match_ended` for a
/// match it handed back); and [`Error::Http`] when it can't be reached.
impl IntoFuture for PendingReport {
    type Output = Result<(), Error>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if let Some(error) = self.unknown_team {
                return Err(error);
            }
            if let Err(invalid) = self.body.check(&self.players) {
                return Err(Error::Invalid(format!(
                    "report(..) of match {} {}",
                    self.match_id, invalid.detail
                )));
            }
            self.server.send_report(&self.match_id, &self.body).await
        })
    }
}

/// Why the app refuses a report: `reason` in plain words, which its `422` answers with, and
/// `detail`, which names what to fix.
///
/// ```
/// use laravel_game_server_client::protocol::{Placement, ReportRequest};
///
/// let report = ReportRequest {
///     placements: vec![Placement { player: "7".into(), place: 1 }],
///     scores: Default::default(),
///     stats: serde_json::json!({}),
///     then_shutdown: false,
/// };
/// let invalid = report.check(&["7".into(), "9".into()]).unwrap_err();
/// assert_eq!(invalid.reason, "Every player of the match needs a placement.");
/// assert!(invalid.detail.contains(r#""9""#));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct InvalidReport {
    /// What's wrong, in words a player could read, such as `A player is placed twice.`
    pub reason: &'static str,
    /// What to fix, naming the player or the size, such as `places "7" twice: place each of the
    /// match's players once`.
    pub detail: String,
}

impl ReportRequest {
    /// The checks the app makes on a report of a match of `players`, which a [`PendingReport`]
    /// makes before it's sent, so the two refuse the same reports: every player placed once, no
    /// one else, places from 1 (players who tie share one); scores only of the match's players;
    /// stats up to 16 KB as JSON.
    ///
    /// ```
    /// use laravel_game_server_client::protocol::{Placement, ReportRequest};
    ///
    /// let report = ReportRequest {
    ///     placements: vec![Placement { player: "7".into(), place: 1 }, Placement { player: "9".into(), place: 1 }],
    ///     scores: [("7".to_owned(), 30)].into(),
    ///     stats: serde_json::json!({"rounds": 12}),
    ///     then_shutdown: false,
    /// };
    /// assert!(report.check(&["7".into(), "9".into()]).is_ok());
    /// ```
    ///
    /// # Errors
    ///
    /// The first [`InvalidReport`] found, in that order.
    pub fn check(&self, players: &[String]) -> Result<(), InvalidReport> {
        let invalid = |reason, detail| Err(InvalidReport { reason, detail });
        let players: BTreeSet<&str> = players.iter().map(String::as_str).collect();
        let mut placed = BTreeSet::new();
        for Placement { player, place } in &self.placements {
            if !players.contains(player.as_str()) {
                return invalid(
                    "A placement names a player who isn't in that match.",
                    format!(
                        "places {player:?}, who isn't one of the match's players: place each of them once"
                    ),
                );
            }
            if !placed.insert(player.as_str()) {
                return invalid(
                    "A player is placed twice.",
                    format!("places {player:?} twice: place each of the match's players once"),
                );
            }
            if *place == 0 {
                return invalid(
                    "Places start at 1.",
                    format!(
                        "places {player:?} at 0: give 1 for the winner, and players who tie the same place"
                    ),
                );
            }
        }
        if let Some(player) = players.difference(&placed).next() {
            return invalid(
                "Every player of the match needs a placement.",
                format!(
                    "doesn't place {player:?}: place each of the match's players once, players who tie, such as no-shows, at the same place"
                ),
            );
        }
        if let Some(player) = self
            .scores
            .keys()
            .find(|player| !players.contains(player.as_str()))
        {
            return invalid(
                "A score names a player who isn't in that match.",
                format!("scores {player:?}, who isn't one of the match's players: score only them"),
            );
        }
        let size = self.stats.to_string().len();
        if size > LARGEST_STATS {
            return invalid(
                "Those stats are too large.",
                format!("has stats of {size} bytes as JSON: send up to {LARGEST_STATS}"),
            );
        }
        Ok(())
    }
}
