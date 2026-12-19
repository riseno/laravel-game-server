use std::collections::BTreeMap;

use laravel::db::Json;
use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;
use laravel_game_server_client::protocol::Placement;
use serde::Deserialize;

/// A match's result, as its server reported it: where each player finished, their scores, and
/// anything else. One per match: a second report of the same match changes nothing.
/// [`MatchCompleted`](crate::MatchCompleted) carries it.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_game_server::MatchCompleted;
///
/// #[listener]
/// pub async fn announce(event: Event<MatchCompleted>) -> laravel::Result<()> {
///     for placement in event.result.placements.iter() {
///         println!("{} finished #{}", placement.player, placement.place);
///     }
///     Ok(())
/// }
/// ```
#[cfg_attr(
    feature = "organization",
    laravel_organization::belongs_to_organization
)]
#[model(table = "match_results", hooks)]
#[derive(Deserialize, PartialEq)]
#[non_exhaustive]
pub struct MatchResult {
    pub id: i64,
    /// The organization it belongs to, its match's; `0` without the `organization` feature.
    #[default]
    pub organization_id: i64,
    pub match_id: Ulid,
    pub server_id: Ulid,
    /// Where each player finished: 1 for the winner, ties sharing a place.
    pub placements: Json<Vec<Placement>>,
    /// Each player's score, by player.
    pub scores: Json<BTreeMap<String, i64>>,
    /// Anything else the server reported: any JSON, `{}` for none.
    pub stats: serde_json::Value,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
