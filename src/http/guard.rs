use laravel::auth::RequestGuard;
use laravel::http::Request;

use crate::integrations::organization::unscoped;
use crate::models::credentials;
use crate::{Error, GameServer};

/// Signs a match server in by its server token, the bearer token its registration answered:
/// `{id}|{secret}`, the id finding the server and the secret's SHA-256 compared with the stored
/// one in constant time. The crate's routes use it; an app's own routes for match servers can
/// too, and take `Authenticated<GameServer>`:
///
/// ```no_run
/// use laravel::auth::{Authenticate, Authenticated};
/// use laravel::routing::Router;
/// use laravel_game_server::{GameServer, ServerTokens};
///
/// async fn loadout(Authenticated(server): Authenticated<GameServer>) -> String {
///     format!("hello, {}", server.id)
/// }
///
/// # fn routes(route: &mut Router) {
/// route.middleware(Authenticate::via::<ServerTokens>()).group(|route| {
///     route.get("/game/loadout", loadout);
/// });
/// # }
/// ```
///
/// A missing or wrong token is `401 unknown_server_token`, the same body whatever was wrong. A
/// server that isn't live still signs in, so a route can tell it `410 server_gone`; check
/// `server.state.is_live()` in a route of your own.
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct ServerTokens;

impl RequestGuard for ServerTokens {
    type User = GameServer;

    async fn user(&self, request: &mut Request) -> laravel::Result<Option<GameServer>> {
        let (id, secret) = request
            .bearer_token()
            .and_then(credentials::split)
            .ok_or(Error::UnknownServerToken)?;
        // The request has no organization current: the server says whose it is.
        let server = unscoped(|| GameServer::query().filter(GameServer::id.eq(id)).first()).await?;
        match server {
            Some(server) if credentials::matches(secret, &server.token_hash) => Ok(Some(server)),
            _ => Err(Error::UnknownServerToken.into()),
        }
    }
}
