//! `testing::sweep`. Step 3 builds it; the signature is the sketch's.

/// Run the sweeper now, as `game-server:sweep` does every five seconds.
///
/// ```no_run
/// # async fn example() {
/// laravel_game_server::testing::sweep().await;
/// # }
/// ```
///
/// # Panics
///
/// When the database can't be written, or a `MatchAbandoned` listener fails.
pub async fn sweep() {
    todo!("step 3")
}
