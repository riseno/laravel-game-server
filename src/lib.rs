#![doc = include_str!("../README.md")]

mod console;
mod error;
mod events;
mod http;
mod integrations;
mod models;
mod service_provider;
pub mod testing;

pub use error::{Error, GameServerError};
pub use events::{AbandonReason, MatchAbandoned, MatchCompleted};
pub use http::ServerTokens;
pub use models::*;
pub use service_provider::{GameServerConfig, GameServerServiceProvider};

/// What most code needs: `use laravel_game_server::prelude::*;`.
pub mod prelude {
    pub use crate::{
        AbandonReason, Allocation, AllocationRequest, Error, Fleet, FleetKey, GameMatch,
        GameServer, GameServerConfig, GameServerError, GameServerServiceProvider, GameServers,
        MatchAbandoned, MatchCompleted, MatchResult, MatchState, Seat, ServerState,
    };
}
