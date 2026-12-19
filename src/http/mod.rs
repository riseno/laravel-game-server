//! The match servers' routes, under `GAME_SERVER_PATH`: outside the `web` group (no session, no
//! CSRF token), JSON in and out, every answer wrapped in `data`. Registration takes a fleet key;
//! the rest take the server's token, through [`ServerTokens`].

mod guard;
mod heartbeats;
mod registration;
mod results;

use laravel::auth::Authenticate;
use laravel::container::Registrar;
use laravel::http::{HeaderValue, Next, Request, Response, header, middleware};
use laravel::rate_limit::{self, Limit};

pub use guard::ServerTokens;

use crate::{Error, GameServer, GameServerConfig};

/// Register the routes under `GAME_SERVER_PATH`, and the guard their servers sign in with.
pub(crate) fn register(app: &mut Registrar) {
    app.instance(ServerTokens);
    let path = app.config().section::<GameServerConfig>().path.clone();
    app.routing().routes(move |route| {
        route.prefix(&path).middleware(json).group(|route| {
            registration::routes(route);
            route
                .middleware(Authenticate::via::<ServerTokens>())
                .group(|route| {
                    registration::server_routes(route);
                    heartbeats::routes(route);
                    results::routes(route);
                });
        });
    });
}

/// Every request to the routes expects JSON, whatever its `Accept` says, so a server in any
/// language gets JSON refusals, the framework's own (`422`, `429`) among them.
#[middleware]
async fn json(request: Request, next: Next) -> Response {
    let mut request = request.into_http();
    request
        .headers_mut()
        .insert(header::ACCEPT, HeaderValue::from_static("application/json"));
    next.run(Request::from_http(request)).await
}

/// Refuse a request whose path names another server than its token's (`None` for a route without
/// `{server}`), then count it against the server's `GAME_SERVER_REQUESTS_PER_MINUTE`.
pub(crate) async fn admit(server: &GameServer, path_server: Option<&str>) -> laravel::Result<()> {
    if path_server.is_some_and(|path_server| server.id.to_string() != path_server) {
        return Err(Error::UnknownServerToken.into());
    }
    let limit = Limit::per_minute(GameServerConfig::current().requests_per_minute);
    rate_limit::attempt(&format!("game-server:server:{}", server.id), limit).await??;
    Ok(())
}
