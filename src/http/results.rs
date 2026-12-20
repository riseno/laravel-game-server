//! `POST {path}/matches/{match}/result`, with the server's token.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::http::{Json, Request};
use laravel::routing::{Params, Router};
use laravel_game_server_client::protocol::{Data, Placement, ReportRequest, Reported};
use serde_json::{Value, json};

use crate::GameServer;
use crate::http::admit;
use crate::models::ending;

/// The route, behind the server's token.
pub(super) fn routes(route: &mut Router) {
    route.post("/matches/{match}/result", report);
}

/// A result's body, as the client crate's `ReportRequest` sends it.
#[laravel::input]
struct Reporting {
    placements: Vec<Placed>,
    scores: Option<BTreeMap<String, i64>>,
    stats: Option<Value>,
    #[serde(default)]
    then_shutdown: bool,
}

/// One of a result's placements.
#[laravel::input]
struct Placed {
    player: String,
    place: u32,
}

/// `POST {path}/matches/{match}/result` `{placements, scores?, stats?, then_shutdown?}`: the
/// result of one of the server's matches, applied once however often it's sent.
async fn report(
    Params(match_id): Params<String>,
    Authenticated(server): Authenticated<GameServer>,
    request: Request,
) -> laravel::Result<Json<Data<Reported>>> {
    admit(&server, None).await?;
    let Reporting {
        placements,
        scores,
        stats,
        then_shutdown,
    } = request.parse()?;
    let report = ReportRequest {
        placements: placements
            .into_iter()
            .map(|Placed { player, place }| Placement { player, place })
            .collect(),
        scores: scores.unwrap_or_default(),
        stats: stats.unwrap_or_else(|| json!({})),
        then_shutdown,
    };
    let reported = ending::report(&server, &match_id, report).await?;
    Ok(Json(Data { data: reported }))
}
