#![doc = include_str!("../README.md")]

#[cfg(not(any(feature = "aws-lc-rs", feature = "ring")))]
compile_error!(
    "laravel-game-server-client needs a TLS provider: keep its default feature, aws-lc-rs, or enable ring"
);

mod error;
mod join_token;
pub mod protocol;
mod registration;
mod report;
mod server;
pub mod testing;

pub use error::Error;
pub use join_token::{Join, JoinToken};
pub use registration::Registration;
pub use report::{InvalidReport, PendingReport};
pub use server::GameServer;

/// What most code needs: `use laravel_game_server_client::prelude::*;`.
pub mod prelude {
    pub use crate::protocol::{Assignment, ServerState};
    pub use crate::testing::FakeApp;
    pub use crate::{Error, GameServer, Join, JoinToken, Registration};
}
