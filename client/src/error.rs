/// Why a call to the app, or a join token, was refused. Each says what to do next.
///
/// ```no_run
/// use laravel_game_server_client::prelude::*;
///
/// # async fn example(server: GameServer, token: &str) -> Result<(), laravel_game_server_client::Error> {
/// match server.verify_join(token).await {
///     Ok(join) => { /* let join.player into join.match_id */ }
///     Err(Error::JoinTokenExpired { .. }) => { /* ask the player to get a new one from the app */ }
///     Err(error) => return Err(error),
/// }
/// # Ok(()) }
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The app refused the request, as its JSON body says: `code` is its `error`, such as
    /// `unknown_fleet_key`, and `message` its plain words.
    #[error(
        "The app refused the request with {status} {code}: {}. {}",
        message.trim_end_matches('.'),
        advice(*status)
    )]
    Refused {
        status: u16,
        code: String,
        message: String,
    },

    /// The app took this server out: it missed its heartbeats, or it shut down. A live server
    /// registers again, as a new server.
    #[error(
        "The app took this server out (it missed its heartbeats, or shut down): register again with GameServer::register(..)"
    )]
    Gone,

    /// The text isn't a join token, or this server's secret didn't sign it.
    #[error(
        "That isn't a join token this server's secret signed: the player gets theirs from the app, with this server's address"
    )]
    InvalidJoinToken,

    /// The token was signed for this server, but it has expired.
    #[error(
        "The join token of player {player} for match {match_id} has expired: the player asks the app for a new one"
    )]
    JoinTokenExpired { match_id: String, player: String },

    /// The token was signed for this server, but for a match it doesn't have, even after asking
    /// the app.
    #[error(
        "The join token is for match {match_id}, which isn't one of this server's matches: it ended, or it's another server's"
    )]
    UnknownMatch { match_id: String },

    /// The server was shut down with `shutdown()` or a report's `then_shutdown()`.
    #[error("This server was shut down: register a new one to take more matches")]
    ShutDown,

    /// A registration the app would refuse, as the message says.
    #[error("{0}")]
    Invalid(String),

    /// The request didn't reach the app at `url` (`status` is `None`), or what answered it wasn't
    /// the app's API (`status` is what answered, such as a wrong path's `404` or a proxy's `502`).
    #[error("{}", unreachable(url, *status, message))]
    Http {
        url: String,
        status: Option<u16>,
        message: String,
    },
}

/// What to do about a refusal with `status`.
fn advice(status: u16) -> &'static str {
    match status {
        401 => "Check the fleet key, or the server token the registration answered",
        404 => "Report only the matches this server's heartbeats brought",
        409 => "The app handed the match's players back when it ended",
        422 => "Fix what the message names",
        429 => "Send fewer requests: the app's GAME_SERVER_*_PER_MINUTE settings limit them",
        _ => "See the app's log",
    }
}

/// [`Error::Http`]'s message: the network's failure, or what answered instead of the app.
fn unreachable(url: &str, status: Option<u16>, message: &str) -> String {
    match status {
        None => format!(
            "The app couldn't be reached at {url}: {message}. Check the API URL and the network"
        ),
        Some(404) => format!(
            "The app's API isn't at {url} (404): give Registration::new(..) the app's URL and GAME_SERVER_PATH, /game unless it's set, such as https://app.example.com/game"
        ),
        Some(status) => format!(
            "{url} answered {status} without the app's JSON body ({message}): check the API URL, and any proxy in front of the app"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_says_what_to_do_about_its_status() {
        let refused = |status| {
            Error::Refused {
                status,
                code: "unknown_fleet_key".into(),
                message: "That fleet key isn't valid.".into(),
            }
            .to_string()
        };
        assert_eq!(
            refused(401),
            "The app refused the request with 401 unknown_fleet_key: That fleet key isn't valid. Check the fleet key, or the server token the registration answered"
        );
        assert!(refused(409).ends_with("The app handed the match's players back when it ended"));
        assert!(refused(500).ends_with("valid. See the app's log"));
    }
}
