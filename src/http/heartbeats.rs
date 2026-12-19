//! `POST {path}/servers/{server}/heartbeat` and `DELETE {path}/servers/{server}`. Step 3 builds
//! them, on `lifecycle::beat`, `lifecycle::status` and `models::ending`.

use laravel::routing::Router;

/// The routes, behind the server's token.
pub(super) fn routes(route: &mut Router) {
    let _ = route;
}
