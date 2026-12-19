//! `game-server:sweep`, every five seconds with `on_one_runner()`: servers that missed their
//! heartbeats become `unhealthy`, and their matches are handed back with `MatchAbandoned`. Step 3
//! builds it.

use laravel::container::Registrar;

/// The command and its schedule.
pub(crate) fn register(app: &mut Registrar) {
    let _ = app;
}
