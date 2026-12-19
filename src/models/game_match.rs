use std::fmt;

use laravel::db::Json;
use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;
use laravel_game_server_client::protocol::{Assignment, Team};
use serde::{Deserialize, Serialize};

/// Where a match is: on its server, or ended one way or the other.
///
/// ```
/// use laravel_game_server::MatchState;
///
/// assert_eq!(MatchState::Abandoned.to_string(), "abandoned");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MatchState {
    /// On its server, which has it from its next heartbeat on.
    Allocated,
    /// Its server reported the result.
    Completed,
    /// Its server died or left before reporting, and its players were handed back.
    Abandoned,
}

impl fmt::Display for MatchState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Allocated => "allocated",
            Self::Completed => "completed",
            Self::Abandoned => "abandoned",
        })
    }
}

/// One allocated match on one server: its players, their teams, and the session the app handed
/// the server. [`GameServers::allocate`](crate::GameServers::allocate) writes it; the server's
/// heartbeats bring it; its result, or its server's end, ends it.
///
/// ```no_run
/// use laravel_game_server::prelude::*;
///
/// # async fn example(allocation: Allocation) -> laravel::Result<()> {
/// if let Some(game_match) = GameMatch::find(allocation.match_id).await? {
///     println!("{} players on {}", game_match.players.len(), game_match.server_id);
/// }
/// # Ok(()) }
/// ```
///
/// With the `organization` feature, it belongs to the organization current at `allocate`.
#[cfg_attr(
    feature = "organization",
    laravel_organization::belongs_to_organization
)]
#[model(table = "game_matches", hooks)]
#[derive(Deserialize, PartialEq)]
#[non_exhaustive]
pub struct GameMatch {
    pub id: Ulid,
    /// The organization it belongs to, `0` without the `organization` feature.
    #[default]
    pub organization_id: i64,
    /// The caller's key for it, if it gave one: a retry with it returns this match.
    pub allocation_key: Option<String>,
    pub server_id: Ulid,
    pub fleet: String,
    pub region: String,
    /// The players' ids, as the app gave them.
    pub players: Json<Vec<String>>,
    pub teams: Json<Vec<Team>>,
    /// What the app handed the server: any JSON, `{}` for none.
    pub session: serde_json::Value,
    pub state: MatchState,
    pub allocated_at: Timestamp,
    /// When it completed or was abandoned.
    pub ended_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl GameMatch {
    /// The match as its server gets it on a heartbeat.
    pub(crate) fn assignment(&self) -> Assignment {
        Assignment {
            match_id: self.id.to_string(),
            players: self.players.0.clone(),
            teams: self.teams.0.clone(),
            session: self.session.clone(),
        }
    }
}
