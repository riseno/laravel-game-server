//! The commands: `game-server:fleet-key`, and the scheduled `game-server:sweep` every five
//! seconds and `game-server:prune` daily, each on one server.

mod fleet_key;
pub(crate) mod prune;
pub(crate) mod sweep;

use laravel::container::Registrar;

/// Register the commands and their schedules.
pub(crate) fn register(app: &mut Registrar) {
    fleet_key::register(app);
    sweep::register(app);
    prune::register(app);
}
