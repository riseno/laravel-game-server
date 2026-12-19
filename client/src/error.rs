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
        "The app refused the request with {status} {code}: {message}. Check the fleet key, the server's registration and the app's GAME_SERVER_* settings"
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

    /// The request didn't reach the app, or its answer couldn't be read.
    #[error("The app couldn't be reached: {0}. Check the API URL and the network")]
    Http(#[from] reqwest::Error),
}
