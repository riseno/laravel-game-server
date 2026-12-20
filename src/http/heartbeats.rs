//! `POST {path}/servers/{server}/heartbeat` and `DELETE {path}/servers/{server}`, with the
//! server's token.

use laravel::auth::Authenticated;
use laravel::http::Json;
use laravel::routing::{Params, Router};
use laravel_game_server_client::protocol::{Data, ServerStatus};

use crate::GameServer;
use crate::http::admit;
use crate::models::{ending, lifecycle};

/// The routes, behind the server's token.
pub(super) fn routes(route: &mut Router) {
    route.post("/servers/{server}/heartbeat", heartbeat);
    route.delete("/servers/{server}", deregister);
}

/// `POST {path}/servers/{server}/heartbeat`: the server is healthy for its fleet's threshold
/// more. Its state and every match it has now, so a lost answer loses nothing.
async fn heartbeat(
    Params(path_server): Params<String>,
    Authenticated(server): Authenticated<GameServer>,
) -> laravel::Result<Json<Data<ServerStatus>>> {
    admit(&server, Some(&path_server)).await?;
    let status = lifecycle::status(&lifecycle::beat(&server).await?).await?;
    Ok(Json(Data { data: status }))
}

/// `DELETE {path}/servers/{server}`: the server shuts down, and its matches are handed back with
/// `MatchAbandoned`.
async fn deregister(
    Params(path_server): Params<String>,
    Authenticated(server): Authenticated<GameServer>,
) -> laravel::Result<Json<Data<ServerStatus>>> {
    admit(&server, Some(&path_server)).await?;
    let status = ending::deregister(&server).await?;
    Ok(Json(Data { data: status }))
}
