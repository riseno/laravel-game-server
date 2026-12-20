use std::collections::BTreeMap;

use laravel::errors::Status;
use serde::Serialize;
use serde_json::{Value, json};

use crate::{MatchState, ServerState};

/// Why a call or a match server's request was refused. Its `Display` is for the developer, and
/// says what to do next; [`message`](Self::message) says it in plain words; [`code`](Self::code)
/// names it for a client.
///
/// The crate's async calls return a `laravel::Error` that carries it. Returned from a handler with
/// `?`, it answers its status: `404` for an unknown fleet or match, `401` for a wrong fleet key or
/// server token, `403` for a seat of a player who isn't in the match, `410` for a server the app
/// took out, `409` for a spent allocation key or an ended match, `422` for a wrong argument, `503`
/// when no server is ready, and `500` for a setting that's wrong. The match servers' routes always
/// answer JSON; any other request that expects JSON gets it too: `{"message": .., "error": ..,
/// ..}`, the plain message, the code and the error's fields. No message or field holds a key, a
/// token or a secret. [`GameServerError`] checks which it is, and [`Error::from_laravel`] gets it
/// back to match on its fields:
///
/// ```no_run
/// use laravel_game_server::prelude::*;
///
/// # async fn example(players: Vec<u64>) -> laravel::Result<()> {
/// match GameServers::allocate("eu").players(&players).await {
///     Ok(allocation) => { /* send each player allocation.address and their join token */ }
///     Err(error) if error.is_no_server_ready() => { /* try again in a moment */ }
///     Err(error) => return Err(error),
/// }
/// # Ok(()) }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Status, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Error {
    /// No fleet has the name `fleet`.
    #[error(
        "No fleet is named {fleet:?}: define it with GameServerServiceProvider::new().fleet(Fleet::define({fleet:?}).region(..))"
    )]
    #[status(404)]
    UnknownFleet { fleet: String },

    /// A registration had no fleet key, or one that isn't a fleet's, or one that was revoked.
    #[error(
        "The request's bearer token isn't a fleet key: send Authorization: Bearer <key>, with a key from `laravel game-server:fleet-key <fleet>` that wasn't revoked"
    )]
    #[status(401)]
    UnknownFleetKey,

    /// A match server's request had no server token, or one that isn't the server's.
    #[error(
        "The request's bearer token isn't the server token of the server in its path: send the token the registration answered, as Authorization: Bearer <token>"
    )]
    #[status(401)]
    UnknownServerToken,

    /// The server is no longer live: it missed its heartbeats, or it shut down.
    #[error(
        "The server is {state}, so the app no longer counts it: register it again, as a new server"
    )]
    #[status(410)]
    ServerGone { state: ServerState },

    /// No live server of the region (and the fleet and labels asked for) has a free slot.
    #[error(
        "No server of region {region:?}{} has a free slot: try again in a moment, or start more servers there",
        describe(fleet.as_deref(), labels)
    )]
    #[status(503)]
    NoServerReady {
        region: String,
        fleet: Option<String>,
        labels: BTreeMap<String, String>,
    },

    /// The allocation key was used for a match that has ended, or for other players.
    #[error(
        "The allocation key {allocation_key:?} was used for match {match_id}, which is {state}: a retry with it gets that match again only with the same players while it's allocated, so give a new key for a new match"
    )]
    #[status(409)]
    AllocationKeyUsed {
        allocation_key: String,
        match_id: String,
        state: MatchState,
    },

    /// No match of the server's has that id.
    #[error(
        "Match {match_id:?} isn't one of this server's: report the matches its heartbeats brought"
    )]
    #[status(404)]
    UnknownMatch { match_id: String },

    /// The match ended before the report came: the app handed its players back.
    #[error(
        "Match {match_id} is {state}, so its result can't be recorded: the app handed its players back when it ended"
    )]
    #[status(409)]
    MatchEnded { match_id: String, state: MatchState },

    /// A seat was asked for a player who isn't one of the match's.
    #[error(
        "Player {player:?} isn't in match {match_id}, so they have no seat in it: give one of game_match.players"
    )]
    #[status(403)]
    NotInMatch { match_id: String, player: String },

    /// An argument isn't one the call can take. `reason` says what to fix in plain words, such as
    /// "That's too many players.", and is the `message` a JSON client gets; `message` says it for
    /// the developer, naming the call.
    ///
    /// ```
    /// use laravel_game_server::Error;
    ///
    /// let error = Error::Invalid {
    ///     reason: "That's too many players.".into(),
    ///     message: ".players(..) has 1001 players: give 1 to 1,000".into(),
    /// };
    /// assert_eq!(error.message(), "That's too many players.");
    /// ```
    #[error("{message}")]
    #[status(422)]
    Invalid {
        #[serde(skip)]
        reason: String,
        message: String,
    },

    /// A setting or a fleet's definition isn't one the crate can work with, as `message` says.
    #[error("{setting} {message}")]
    #[status(500)]
    Config { setting: String, message: String },
}

/// [`Error::NoServerReady`] as `allocate` returns it: an expected answer, not a failure, though
/// it's a `503`, so the provider keeps it out of the error log and the reporters
/// (`dont_report`), and it says to come back in a second (`Retry-After: 1`).
/// [`Error::from_laravel`] and the checks find the error inside.
#[derive(Debug, thiserror::Error, Status)]
#[error(transparent)]
#[status(503)]
pub(crate) struct Busy(pub(crate) Error);

impl Busy {
    /// `error` as the `laravel::Error` of an expected answer.
    pub(crate) fn answer(error: Error) -> laravel::Error {
        laravel::Error::from(Self(error)).with_header("retry-after", "1")
    }
}

/// `NoServerReady`'s fleet and labels, for its message.
fn describe(fleet: Option<&str>, labels: &BTreeMap<String, String>) -> String {
    let mut described = fleet.map_or(String::new(), |fleet| format!(", fleet {fleet:?}"));
    if !labels.is_empty() {
        let labels: Vec<String> = labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
        described.push_str(&format!(" and labels {}", labels.join(", ")));
    }
    described
}

impl Error {
    /// The error of a setting or definition that's wrong, as `message` says.
    pub(crate) fn config(setting: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Config {
            setting: setting.into(),
            message: message.into(),
        }
    }

    /// The error of an argument that's wrong: `reason` in plain words, `message` for the
    /// developer.
    pub(crate) fn invalid(reason: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Invalid {
            reason: reason.into(),
            message: message.into(),
        }
    }

    /// What to tell a client, in plain words, unlike the developer's `Display`. It's the `message`
    /// a JSON client gets.
    ///
    /// ```
    /// use laravel_game_server::Error;
    ///
    /// let unknown = Error::UnknownFleet { fleet: "eu".into() };
    /// assert_eq!(unknown.message(), "We can't find that fleet.");
    /// assert!(unknown.to_string().contains("Fleet::define"));
    /// ```
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::UnknownFleet { .. } => "We can't find that fleet.",
            Self::UnknownFleetKey => "That fleet key isn't valid.",
            Self::UnknownServerToken => "That server token isn't valid.",
            Self::ServerGone { .. } => "This server is no longer registered: register it again.",
            Self::NoServerReady { .. } => {
                "No game server is free right now: try again in a moment."
            }
            Self::AllocationKeyUsed { .. } => "That allocation key was used already.",
            Self::UnknownMatch { .. } => "That match isn't on this server.",
            Self::MatchEnded { .. } => "That match has ended.",
            Self::NotInMatch { .. } => "You're not a player in that match.",
            Self::Invalid { reason, .. } => return reason.clone(),
            Self::Config { .. } => "Game servers aren't set up yet.",
        }
        .to_owned()
    }

    /// The body a JSON client gets: the plain [`message`](Self::message), the
    /// [`code`](Self::code) as `error`, and the error's fields but a `message` of its own.
    pub(crate) fn body(&self) -> Value {
        let mut body = json!({ "message": self.message(), "error": self.code() });
        if let Ok(Value::Object(tagged)) = serde_json::to_value(self)
            && let Some((_, Value::Object(fields))) = tagged.into_iter().next()
        {
            for (field, value) in fields {
                if field != "message" {
                    body[field] = value;
                }
            }
        }
        body
    }

    /// The crate's error inside a `laravel::Error`, as the async calls return it.
    ///
    /// ```
    /// use laravel_game_server::Error;
    ///
    /// let error: laravel::Error = Error::UnknownFleetKey.into();
    ///
    /// assert!(matches!(Error::from_laravel(&error), Some(Error::UnknownFleetKey)));
    /// ```
    #[must_use]
    pub fn from_laravel(error: &laravel::Error) -> Option<&Self> {
        error
            .downcast_ref::<Self>()
            .or_else(|| Some(&error.downcast_ref::<Busy>()?.0))
    }
}

/// The checks of [`GameServerError`], one per variant, each with its doc comment and example.
macro_rules! checks {
    ($($method:ident => $variant:ident,)*) => {
        /// Checks on a `laravel::Error` for each error, so the common case needs no `match`:
        /// `error.is_no_server_ready()`. It's in the prelude. [`Error::from_laravel`] gets the
        /// error back, to match on its fields. No check shares a name with a sibling package's,
        /// so laravel-leaderboard's or laravel-matchmaking's checks can be in scope with it.
        ///
        /// ```no_run
        /// use laravel_game_server::prelude::*;
        ///
        /// # async fn example(players: Vec<u64>) -> laravel::Result<()> {
        /// match GameServers::allocate("eu").players(&players).await {
        ///     Err(error) if error.is_no_server_ready() => { /* try again in a moment */ }
        ///     result => { result?; }
        /// }
        /// # Ok(()) }
        /// ```
        pub trait GameServerError {
            $(
                #[doc = concat!("Whether this is [`Error::", stringify!($variant), "`].")]
                ///
                /// ```
                /// use laravel_game_server::prelude::*;
                ///
                #[doc = concat!("fn refused(error: &laravel::Error) -> bool {\n    error.", stringify!($method), "()\n}")]
                /// ```
                fn $method(&self) -> bool;
            )*
        }

        impl Error {
            /// The error's name for a client, as JSON's `error` gives it: its check's name
            /// without `is_`, such as `no_server_ready` for
            /// [`is_no_server_ready`](GameServerError::is_no_server_ready).
            ///
            /// ```
            /// use laravel_game_server::Error;
            ///
            /// assert_eq!(Error::UnknownServerToken.code(), "unknown_server_token");
            /// ```
            #[must_use]
            pub fn code(&self) -> &'static str {
                match self {
                    $(Self::$variant { .. } => &stringify!($method)[3..],)*
                }
            }
        }

        impl GameServerError for laravel::Error {
            $(
                fn $method(&self) -> bool {
                    matches!(Error::from_laravel(self), Some(Error::$variant { .. }))
                }
            )*
        }
    };
}

checks! {
    is_unknown_fleet => UnknownFleet,
    is_unknown_fleet_key => UnknownFleetKey,
    is_unknown_server_token => UnknownServerToken,
    is_server_gone => ServerGone,
    is_no_server_ready => NoServerReady,
    is_allocation_key_used => AllocationKeyUsed,
    is_unknown_match => UnknownMatch,
    is_match_ended => MatchEnded,
    is_not_in_match => NotInMatch,
    is_invalid_game_server_input => Invalid,
    is_game_server_misconfigured => Config,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_json_clients_a_code_a_plain_message_and_the_fields() {
        let none = Error::NoServerReady {
            region: "eu".into(),
            fleet: Some("eu-ranked".into()),
            labels: [("mode".to_owned(), "ranked".to_owned())].into(),
        };
        assert_eq!(
            none.body(),
            json!({
                "message": "No game server is free right now: try again in a moment.",
                "error": "no_server_ready",
                "region": "eu",
                "fleet": "eu-ranked",
                "labels": {"mode": "ranked"},
            })
        );
        assert_eq!(
            none.to_string(),
            "No server of region \"eu\", fleet \"eu-ranked\" and labels mode=ranked has a free slot: try again in a moment, or start more servers there"
        );
        let anywhere = Error::NoServerReady {
            region: "eu".into(),
            fleet: None,
            labels: BTreeMap::new(),
        };
        assert!(
            anywhere
                .to_string()
                .starts_with("No server of region \"eu\" has"),
            "{anywhere}"
        );

        assert_eq!(
            Error::ServerGone {
                state: ServerState::Unhealthy
            }
            .body(),
            json!({
                "message": "This server is no longer registered: register it again.",
                "error": "server_gone",
                "state": "unhealthy",
            })
        );
        assert_eq!(
            Error::UnknownFleetKey.body(),
            json!({ "message": "That fleet key isn't valid.", "error": "unknown_fleet_key" }),
            "nothing says which keys there are"
        );
        assert_eq!(
            Error::UnknownServerToken.body(),
            json!({ "message": "That server token isn't valid.", "error": "unknown_server_token" })
        );
        assert_eq!(
            Error::invalid("That's too many players.", ".players(..) has 1001").body(),
            json!({ "message": "That's too many players.", "error": "invalid_game_server_input" }),
            "the client is told why, and the developer's message stays in the log"
        );
        assert_eq!(
            Error::MatchEnded {
                match_id: "01K7".into(),
                state: MatchState::Abandoned
            }
            .body(),
            json!({ "message": "That match has ended.", "error": "match_ended", "match_id": "01K7", "state": "abandoned" })
        );
        assert_eq!(
            Error::config("GAME_SERVER_PATH", "is \"game\"").body(),
            json!({
                "message": "Game servers aren't set up yet.",
                "error": "game_server_misconfigured",
                "setting": "GAME_SERVER_PATH",
            })
        );
        assert_eq!(
            Error::AllocationKeyUsed {
                allocation_key: "ticket-1".into(),
                match_id: "01K7".into(),
                state: MatchState::Completed
            }
            .code(),
            "allocation_key_used"
        );
    }
}
