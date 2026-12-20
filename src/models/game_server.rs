use std::collections::BTreeMap;
use std::fmt;

use laravel::auth::Authenticatable;
use laravel::crypt::Encrypted;
use laravel::db::Json;
use laravel::hash::PasswordHash;
use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;
use laravel_game_server_client::protocol;
use serde::{Deserialize, Serialize};

/// Where a server is in its life:
///
/// ```text
/// registering ──ready──▶ ready ──allocate──▶ allocated ──last match ends──▶ ready
/// ready, allocated ──its fleet key is revoked──▶ draining ──last match ends──▶ shutdown
/// any of them ──▶ shutdown, or unhealthy (both final)
/// ```
///
/// A server that isn't [live](Self::is_live) answers `410 server_gone` and registers again, as a
/// new server.
///
/// ```
/// use laravel_game_server::ServerState;
///
/// assert!(ServerState::Allocated.is_live());
/// assert!(!ServerState::Unhealthy.is_live());
/// assert_eq!(ServerState::Shutdown.to_string(), "shutdown");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ServerState {
    /// Registered and loading: heartbeats keep it, and it gets no match.
    Registering,
    /// It can take a match.
    Ready,
    /// It has one match or more; with a capacity over 1 it can take more until it's full.
    Allocated,
    /// Its fleet key was revoked: it takes no new match, and shuts down when its last one ends.
    Draining,
    /// It deregistered, or its last report shut it down. Final.
    Shutdown,
    /// The sweeper saw its heartbeats stop. Final.
    Unhealthy,
}

impl ServerState {
    /// The states the app still counts a server in.
    pub const LIVE: [Self; 4] = [
        Self::Registering,
        Self::Ready,
        Self::Allocated,
        Self::Draining,
    ];

    /// Whether the app still counts the server: registering, ready, allocated or draining.
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(
            self,
            Self::Registering | Self::Ready | Self::Allocated | Self::Draining
        )
    }
}

impl fmt::Display for ServerState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Registering => "registering",
            Self::Ready => "ready",
            Self::Allocated => "allocated",
            Self::Draining => "draining",
            Self::Shutdown => "shutdown",
            Self::Unhealthy => "unhealthy",
        })
    }
}

impl From<ServerState> for protocol::ServerState {
    fn from(state: ServerState) -> Self {
        match state {
            ServerState::Registering => Self::Registering,
            ServerState::Ready => Self::Ready,
            ServerState::Allocated => Self::Allocated,
            ServerState::Draining => Self::Draining,
            ServerState::Shutdown => Self::Shutdown,
            ServerState::Unhealthy => Self::Unhealthy,
        }
    }
}

/// One registered match server process: where players connect, its labels and capacity, and
/// where it is in its life. A server registers with a fleet key over HTTP (`POST {path}/servers`),
/// or through the client crate's `GameServer::register`; a server that re-registers is a new row.
///
/// ```no_run
/// use laravel_game_server::prelude::*;
///
/// # async fn example() -> laravel::Result<()> {
/// let ready = GameServer::query()
///     .filter(GameServer::region.eq("eu") & GameServer::state.eq(ServerState::Ready))
///     .count()
///     .await?;
/// # Ok(()) }
/// ```
///
/// Its server token is kept only as its SHA-256 and its signing secret encrypted with the app key;
/// neither is serialized. With the `organization` feature it belongs to its fleet key's
/// organization, and laravel-organization refuses an app's own read without its scope: read them
/// with `GameServer::scoped()`.
#[cfg_attr(
    feature = "organization",
    laravel_organization::belongs_to_organization
)]
#[model(table = "game_servers", hooks)]
#[non_exhaustive]
pub struct GameServer {
    pub id: Ulid,
    /// The organization it belongs to, its fleet key's; `0` without the `organization` feature.
    #[default]
    pub organization_id: i64,
    pub fleet: String,
    /// The [`FleetKey`](crate::FleetKey) it registered with: revoking the key drains it.
    pub fleet_key_id: Ulid,
    /// Its fleet's region.
    pub region: String,
    /// Where players connect: a host name or an IP address.
    pub address: String,
    /// Its ports by name, such as `{"game": 7777}`.
    pub ports: Json<BTreeMap<String, u16>>,
    /// Its fleet's labels and its own.
    pub labels: Json<BTreeMap<String, String>>,
    /// How many matches it runs at once.
    pub capacity: i32,
    /// How many matches it has now.
    #[default]
    pub matches: i32,
    pub state: ServerState,
    /// How many heartbeats it sent, `ready` among them.
    #[default]
    pub heartbeats: i64,
    pub last_heartbeat_at: Timestamp,
    /// When it's unhealthy unless another heartbeat comes: its last heartbeat and its fleet's
    /// period times threshold.
    pub healthy_until: Timestamp,
    /// When it was first ready.
    pub ready_at: Option<Timestamp>,
    /// When it shut down or was found unhealthy.
    pub ended_at: Option<Timestamp>,
    #[serde(skip)]
    pub(crate) token_hash: String,
    #[serde(skip)]
    pub(crate) signing_secret: Encrypted<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A server signs in as itself, by its server token, through [`ServerTokens`](crate::ServerTokens):
/// it has no password and no remember token.
impl Authenticatable for GameServer {
    type Id = Ulid;

    fn auth_id(&self) -> Ulid {
        self.id
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}
