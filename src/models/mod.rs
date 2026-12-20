//! The fleets, their keys and servers, the matches on them and their results, and the calls that
//! move a server through its life.

pub(crate) mod allocation;
pub(crate) mod credentials;
pub(crate) mod ending;
pub(crate) mod fleet;
mod fleet_key;
mod game_match;
mod game_server;
pub(crate) mod lifecycle;
mod match_result;

pub use allocation::{Allocation, AllocationRequest, GameServers, Seat};
pub use fleet::Fleet;
pub use fleet_key::{FleetKey, NewFleetKey, PendingRevoke, Revoked};
pub use game_match::{GameMatch, MatchState};
pub use game_server::{GameServer, ServerState};
pub use laravel_game_server_client::protocol::{Placement, Team};
pub use match_result::MatchResult;
