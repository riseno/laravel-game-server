//! `game-server:prune`, daily with `on_one_runner()`: servers that ended more than
//! `GAME_SERVER_PRUNE_AFTER_DAYS` ago, and their labels, are deleted, and so are the events the
//! outbox published that long ago. Matches and results stay.

use laravel::console::{Console, clap};
use laravel::container::Registrar;
use laravel::db::{self, col};
use laravel::str::Ulid;
use laravel::time::SignedDuration;

use super::plural;
use crate::integrations::organization::unscoped;
use crate::models::lifecycle::ATTEMPTS;
use crate::{GameServer, GameServerConfig};

/// How many servers one statement deletes.
const AT_ONCE: u64 = 1_000;

/// Delete the servers that ended more than GAME_SERVER_PRUNE_AFTER_DAYS ago and their labels, and
/// the events published that long ago.
#[derive(clap::Parser)]
#[command(name = "game-server:prune")]
pub(crate) struct PruneCommand;

#[laravel::console::command]
impl PruneCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let days = GameServerConfig::current().prune_after_days;
        let before = laravel::now().timestamp() - SignedDuration::from_hours(24 * i64::from(days));
        let mut pruned = 0;
        loop {
            let ids: Vec<Ulid> = unscoped(|| {
                GameServer::query()
                    .filter(GameServer::ended_at.lt(before))
                    .limit(AT_ONCE)
                    .pluck(GameServer::id)
            })
            .await?;
            if ids.is_empty() {
                break;
            }
            pruned += unscoped(|| {
                db::transaction_with_attempts(ATTEMPTS, async |_| {
                    db::table("game_server_labels")
                        .filter(col("server_id").is_in(ids.clone()))
                        .delete()
                        .await?;
                    GameServer::query()
                        .filter(GameServer::id.is_in(ids.clone()))
                        .delete()
                        .await
                })
            })
            .await?;
        }
        let mut events = 0;
        loop {
            let ids: Vec<i64> = db::table("game_server_outbox")
                .filter(col("published_at").lt(before))
                .limit(AT_ONCE)
                .pluck("id")
                .await?;
            if ids.is_empty() {
                break;
            }
            events += db::table("game_server_outbox")
                .filter(col("id").is_in(ids))
                .delete()
                .await?;
        }
        console.info(format!(
            "Pruned {pruned} {} that ended and {events} {} published more than {days} {} ago.",
            plural(pruned, "server", "servers"),
            plural(events, "event", "events"),
            plural(days, "day", "days"),
        ));
        Ok(())
    }
}

/// The command, and its schedule.
pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<PruneCommand>();
    app.schedule()
        .command("game-server:prune")
        .daily()
        .on_one_runner();
}
