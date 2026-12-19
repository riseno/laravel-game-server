//! What the crate dispatches. Both events fire after the commit that ended the match, once per
//! match, as the match's organization; neither carries a token or a secret.

use laravel::event::Event;
use serde::{Deserialize, Serialize};

use crate::{GameMatch, MatchResult};

/// A match's server reported its result: where each player finished, their scores and stats.
/// It fires once per match, after the result's commit; a second report of the match changes
/// nothing and fires nothing. Key what a listener does by `game_match.id`.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_game_server::MatchCompleted;
///
/// #[listener]
/// pub async fn record(event: Event<MatchCompleted>) -> laravel::Result<()> {
///     let winners: Vec<&str> = event
///         .result
///         .placements
///         .iter()
///         .filter(|placement| placement.place == 1)
///         .map(|placement| placement.player.as_str())
///         .collect();
///     println!("match {} won by {winners:?}", event.game_match.id);
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Event)]
#[non_exhaustive]
pub struct MatchCompleted {
    /// The match, `completed`, with its players, teams and session.
    pub game_match: GameMatch,
    pub result: MatchResult,
}

/// A match ended without a result: its server stopped beating, or left. Its players are the app's
/// to hand back, such as to the matchmaking queue. It fires once per match, after the commit that
/// ended it.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_game_server::MatchAbandoned;
///
/// #[listener]
/// pub async fn requeue(event: Event<MatchAbandoned>) -> laravel::Result<()> {
///     for player in event.game_match.players.iter() {
///         println!("{player} goes back in the queue ({:?})", event.reason);
///     }
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Event)]
#[non_exhaustive]
pub struct MatchAbandoned {
    /// The match, `abandoned`.
    pub game_match: GameMatch,
    pub reason: AbandonReason,
}

/// Why a match was abandoned.
///
/// ```
/// use laravel_game_server::AbandonReason;
///
/// assert_eq!(serde_json::to_string(&AbandonReason::ServerUnhealthy).unwrap(), r#""server_unhealthy""#);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AbandonReason {
    /// Its server missed its heartbeats, and the sweeper took it out.
    ServerUnhealthy,
    /// Its server shut down before reporting it.
    ServerShutdown,
}
