//! The HTTP API's bodies, as the app sends and reads them. The app crate serializes its answers with
//! these same types, so the two ends can't drift. A server in another language reads this module as
//! the API's reference, with the routes in the app crate's `docs/api.md`.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `{"data": ..}`: every answer of the app's API is wrapped in it.
///
/// ```
/// use laravel_game_server_client::protocol::{Data, Reported};
///
/// let answer: Data<Reported> =
///     serde_json::from_str(r#"{"data": {"match_id": "01K7", "recorded": true}}"#).unwrap();
/// assert!(answer.data.recorded);
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Data<T> {
    pub data: T,
}

/// The body of `POST {path}/servers`, sent with the fleet key as the bearer token. The fleet, its
/// region and its organization come from the key, never from the body.
///
/// ```
/// use laravel_game_server_client::protocol::RegisterRequest;
///
/// let body = RegisterRequest {
///     address: "203.0.113.7".into(),
///     ports: [("game".to_owned(), 7777)].into(),
///     capacity: 1,
///     labels: [("version".to_owned(), "1.4.2".to_owned())].into(),
/// };
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterRequest {
    /// Where players connect: a host name or an IP address.
    pub address: String,
    /// The server's ports by name, such as `{"game": 7777}`: one or more.
    pub ports: BTreeMap<String, u16>,
    /// How many matches it can run at once: 1 to 100.
    pub capacity: u32,
    /// Its own labels, beside its fleet's, such as `{"version": "1.4.2"}`.
    pub labels: BTreeMap<String, String>,
}

/// The answer to a registration: who the server is now, and its credentials. It's the only answer
/// that holds `token` and `signing_secret`, and `Debug` hides both.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registered {
    /// The server's id, in the paths of its routes.
    pub id: String,
    /// The server token, its bearer token from now on.
    pub token: String,
    /// The secret its players' join tokens are signed with.
    pub signing_secret: String,
    pub fleet: String,
    pub region: String,
    /// Its fleet's labels and its own.
    pub labels: BTreeMap<String, String>,
    pub capacity: u32,
    pub state: ServerState,
    /// How often to send a heartbeat.
    pub heartbeat_seconds: u32,
    /// How many heartbeats in a row it may miss before the app takes it out.
    pub unhealthy_after: u32,
}

impl fmt::Debug for Registered {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Registered")
            .field("id", &self.id)
            .field("token", &"[hidden]")
            .field("signing_secret", &"[hidden]")
            .field("fleet", &self.fleet)
            .field("region", &self.region)
            .field("labels", &self.labels)
            .field("capacity", &self.capacity)
            .field("state", &self.state)
            .field("heartbeat_seconds", &self.heartbeat_seconds)
            .field("unhealthy_after", &self.unhealthy_after)
            .finish()
    }
}

/// The answer to `ready`, a heartbeat and a deregistration: the server's state, and every match it
/// has now, not only the new ones.
///
/// ```
/// use laravel_game_server_client::protocol::{Data, ServerState, ServerStatus};
///
/// let answer: Data<ServerStatus> =
///     serde_json::from_str(r#"{"data": {"state": "ready", "matches": []}}"#).unwrap();
/// assert_eq!(answer.data.state, ServerState::Ready);
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServerStatus {
    pub state: ServerState,
    pub matches: Vec<Assignment>,
}

/// A match the app allocated to this server: its id, its players, their teams, and the session the
/// app gave it.
///
/// ```
/// use laravel_game_server_client::protocol::Assignment;
///
/// let assignment: Assignment = serde_json::from_str(
///     r#"{"match_id": "01K7", "players": ["7", "9"], "teams": [{"name": "red", "players": ["7"]}], "session": {"map": "dust"}}"#,
/// )
/// .unwrap();
/// assert_eq!(assignment.teams[0].players, ["7"]);
/// assert_eq!(assignment.session["map"], "dust");
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Assignment {
    pub match_id: String,
    /// The players' ids, as the app knows them.
    pub players: Vec<String>,
    /// The teams, if the app gave any: each player is on one at most.
    #[serde(default)]
    pub teams: Vec<Team>,
    /// What the app passed with the allocation, such as the map: any JSON, `{}` for none.
    #[serde(default = "empty")]
    pub session: Value,
}

/// A team of a match, by name.
///
/// ```
/// use laravel_game_server_client::protocol::Team;
///
/// let red = Team { name: "red".into(), players: vec!["7".into(), "9".into()] };
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Team {
    pub name: String,
    pub players: Vec<String>,
}

/// The body of `POST {path}/matches/{match}/result`.
///
/// ```
/// use laravel_game_server_client::protocol::{Placement, ReportRequest};
///
/// let body = ReportRequest {
///     placements: vec![Placement { player: "7".into(), place: 1 }],
///     scores: [("7".to_owned(), 30)].into(),
///     stats: serde_json::json!({}),
///     then_shutdown: false,
/// };
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportRequest {
    /// Where each player finished: the match's players, each once; ties share a place.
    pub placements: Vec<Placement>,
    /// Each player's score, by player.
    #[serde(default)]
    pub scores: BTreeMap<String, i64>,
    /// Anything else, such as kills by weapon: any JSON up to 16 KB, `{}` for none.
    #[serde(default = "empty")]
    pub stats: Value,
    /// Whether the server shuts down with this report, in the same transaction, so no match lands
    /// in between.
    #[serde(default)]
    pub then_shutdown: bool,
}

/// Where a player finished: 1 for the winner. Players who tie share a place, as a team does.
///
/// ```
/// use laravel_game_server_client::protocol::Placement;
///
/// let first = Placement { player: "7".into(), place: 1 };
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    pub player: String,
    pub place: u32,
}

/// The answer to a report: `recorded` is `false` when the match's result was already in, from an
/// earlier report, which this one didn't change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reported {
    pub match_id: String,
    pub recorded: bool,
}

/// Where a server is in its life, as the app has it.
///
/// ```
/// use laravel_game_server_client::protocol::ServerState;
///
/// assert!(ServerState::Ready.is_live());
/// assert!(!ServerState::Unhealthy.is_live());
/// assert_eq!(serde_json::to_string(&ServerState::Registering).unwrap(), r#""registering""#);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ServerState {
    /// Registered, and loading: it gets no match yet.
    Registering,
    /// It can take a match.
    Ready,
    /// It has one match or more.
    Allocated,
    /// Its fleet key was revoked: it gets no new match, and the app shuts it down when its last
    /// match ends.
    Draining,
    /// It left. Final.
    Shutdown,
    /// It missed its heartbeats. Final: a live server registers again.
    Unhealthy,
}

impl ServerState {
    /// Whether the app still counts it: registering, ready, allocated or draining.
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(
            self,
            Self::Registering | Self::Ready | Self::Allocated | Self::Draining
        )
    }
}

/// A refusal's body: a message in plain words, the error's code, such as `server_gone`, and its
/// fields.
///
/// ```
/// use laravel_game_server_client::protocol::ErrorBody;
///
/// let body: ErrorBody = serde_json::from_str(
///     r#"{"message": "That match isn't on this server.", "error": "unknown_match", "match_id": "01K7"}"#,
/// )
/// .unwrap();
/// assert_eq!(body.error, "unknown_match");
/// assert_eq!(body.fields["match_id"], "01K7");
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub message: String,
    pub error: String,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

fn empty() -> Value {
    Value::Object(Map::new())
}
