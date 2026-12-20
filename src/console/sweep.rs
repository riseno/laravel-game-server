//! `game-server:sweep`, every five seconds with `on_one_runner()`: servers that missed their
//! heartbeats become `unhealthy`, and their matches are handed back with `MatchAbandoned`.

use laravel::console::{Console, clap};
use laravel::container::Registrar;

use crate::models::ending;

/// Take out the servers that missed their heartbeats, and hand their matches back.
#[derive(clap::Parser)]
#[command(name = "game-server:sweep")]
pub(crate) struct SweepCommand;

#[laravel::console::command]
impl SweepCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let swept = ending::sweep().await?;
        console.info(format!(
            "{} servers missed their heartbeats and are unhealthy; {} of their matches were abandoned.",
            swept.servers, swept.matches
        ));
        Ok(())
    }
}

/// The command, and its schedule. `on_one_runner()` only saves work: the sweep's conditional
/// `UPDATE` takes each server out once, however many app servers sweep at once.
pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<SweepCommand>();
    app.schedule()
        .command("game-server:sweep")
        .every_five_seconds()
        .on_one_runner();
}
