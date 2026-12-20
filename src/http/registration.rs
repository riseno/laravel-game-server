//! `POST {path}/servers` with a fleet key, and `POST {path}/servers/{server}/ready` with the
//! server's token.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::http::{Created, Json, Request};
use laravel::rate_limit::{self, Limit};
use laravel::routing::{Params, Router};
use laravel_game_server_client::protocol::{Data, Registered, ServerStatus};

use crate::http::admit;
use crate::models::lifecycle::{self, Registration};
use crate::{FleetKey, GameServer, GameServerConfig};

/// The route that takes a fleet key.
pub(super) fn routes(route: &mut Router) {
    route.post("/servers", register);
}

/// The routes that take the server's token.
pub(super) fn server_routes(route: &mut Router) {
    route.post("/servers/{server}/ready", ready);
}

/// A registration's body, as the client crate's `RegisterRequest` sends it.
#[laravel::input]
struct Registering {
    address: String,
    ports: BTreeMap<String, u16>,
    capacity: Option<u32>,
    labels: Option<BTreeMap<String, String>>,
}

/// `POST {path}/servers` `{address, ports, capacity?, labels?}` with a fleet key as the bearer
/// token: a new server of the key's fleet, in the key's organization, `registering`. Limited to
/// `GAME_SERVER_REGISTRATIONS_PER_MINUTE` per fleet key, counted once the key is checked, so a
/// request without the key can't spend the servers' minute.
async fn register(request: Request) -> laravel::Result<Created<Data<Registered>>> {
    let key = FleetKey::authenticate(request.bearer_token()).await?;
    let limit = Limit::per_minute(GameServerConfig::current().registrations_per_minute);
    rate_limit::attempt(&format!("game-server:register:{}", key.id), limit).await??;
    let Registering {
        address,
        ports,
        capacity,
        labels,
    } = request.parse()?;
    let registration = Registration {
        address,
        ports,
        capacity: capacity.unwrap_or(1),
        labels: labels.unwrap_or_default(),
    };
    let registered = lifecycle::register(&key, registration).await?;
    Ok(Created(Data { data: registered }))
}

/// `POST {path}/servers/{server}/ready`: the server can take a match. A heartbeat too.
async fn ready(
    Params(path_server): Params<String>,
    Authenticated(server): Authenticated<GameServer>,
) -> laravel::Result<Json<Data<ServerStatus>>> {
    admit(&server, Some(&path_server)).await?;
    let status = lifecycle::ready(&server).await?;
    Ok(Json(Data { data: status }))
}
