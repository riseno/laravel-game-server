//! The commands: `game-server:fleet-key`, and the scheduled `game-server:sweep` every five
//! seconds and `game-server:prune` daily, each on one server.

mod fleet_key;
pub(crate) mod prune;
pub(crate) mod sweep;

use laravel::container::Registrar;

/// `one` for a count of 1, else `many`, for the commands' lines.
pub(crate) fn plural<'a, N: PartialEq + From<u8>>(
    count: N,
    one: &'a str,
    many: &'a str,
) -> &'a str {
    if count == N::from(1) { one } else { many }
}

/// Register the commands and their schedules.
pub(crate) fn register(app: &mut Registrar) {
    fleet_key::register(app);
    sweep::register(app);
    prune::register(app);
}
