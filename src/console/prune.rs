//! `game-server:prune`, daily with `on_one_runner()`: servers that ended more than
//! `GAME_SERVER_PRUNE_AFTER_DAYS` ago, and their labels, are deleted. Step 3 builds it.

use laravel::container::Registrar;

/// The command and its schedule.
pub(crate) fn register(app: &mut Registrar) {
    let _ = app;
}
