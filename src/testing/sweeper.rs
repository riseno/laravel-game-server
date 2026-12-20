//! `testing::sweep`: the sweeper, now.

/// Run the sweeper now, as `game-server:sweep` does every five seconds: each live server whose
/// heartbeats stopped (`healthy_until` before now) becomes `unhealthy`, and its matches are
/// abandoned with `MatchAbandoned`. Move the test's clock past a server's threshold first.
///
/// ```no_run
/// use laravel::time::ToSpan;
/// use laravel_game_server::prelude::*;
///
/// # async fn example(app: laravel::Application) {
/// let server = laravel_game_server::testing::ready_server("eu-ranked").await;
/// app.travel(16.seconds());                         // past 5 s × 3 without a heartbeat
/// laravel_game_server::testing::sweep().await;
///
/// let swept = GameServer::find(server.id).await.unwrap().unwrap();
/// assert_eq!(swept.state, ServerState::Unhealthy);
/// # }
/// ```
///
/// # Panics
///
/// When the database can't be written, or a `MatchAbandoned` listener fails.
pub async fn sweep() {
    if let Err(error) = crate::models::ending::sweep().await {
        panic!(
            "testing::sweep() failed: {error} (a MatchAbandoned listener's error, or the database's: it needs the crate's migrations run)"
        );
    }
}
