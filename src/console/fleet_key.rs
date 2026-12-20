//! `game-server:fleet-key <fleet>`: issue a fleet key, shown once, or revoke one and drain its
//! servers.

use laravel::console::{Console, clap};
use laravel::container::Registrar;
use laravel::str::Ulid;

use crate::FleetKey;
use crate::integrations::organization::{current_organization, unscoped};

/// Issue a key for a fleet's servers to register with, shown once, or revoke one with `--revoke`:
/// its servers drain, or shut down at once with `--now`.
#[derive(clap::Parser)]
#[command(name = "game-server:fleet-key")]
pub(crate) struct FleetKeyCommand {
    /// The fleet, as `Fleet::define` names it.
    fleet: String,
    /// The id of a key of the fleet to revoke, instead of issuing one.
    #[arg(long)]
    revoke: Option<Ulid>,
    /// Shut the revoked key's servers down now, abandoning their matches, rather than drain them.
    #[arg(long, requires = "revoke")]
    now: bool,
    /// The organization the key is for.
    #[cfg(feature = "organization")]
    #[arg(long)]
    organization: i64,
}

#[laravel::console::command]
impl FleetKeyCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        #[cfg(feature = "organization")]
        let line = {
            let id = self.organization;
            let organization = laravel_organization::Organization::find(id)
                .await?
                .ok_or_else(|| {
                    laravel::Error::msg(format!(
                        "No organization has the id {id}: give the id of one, as Organization::find finds it"
                    ))
                })?;
            organization.execute(|| run(self)).await?
        };
        #[cfg(not(feature = "organization"))]
        let line = run(self).await?;
        console.info(line);
        Ok(())
    }
}

/// Issue or revoke, and what to print.
async fn run(command: FleetKeyCommand) -> laravel::Result<String> {
    let fleet = command.fleet;
    let Some(id) = command.revoke else {
        let issued = FleetKey::issue(&fleet).await?;
        return Ok(format!(
            "Fleet key {} for {fleet}, shown this once: {}",
            issued.key.id, issued.plain_text
        ));
    };
    let organization_id = current_organization("game-server:fleet-key --revoke")?;
    let key = unscoped(
        FleetKey::query()
            .filter(
                FleetKey::id.eq(id)
                    & FleetKey::fleet.eq(fleet.as_str())
                    & FleetKey::organization_id.eq(organization_id),
            )
            .first(),
    )
    .await?;
    let Some(mut key) = key else {
        return Err(laravel::Error::msg(format!(
            "No key of the fleet {fleet:?} has the id {id}: list them with FleetKey::query()"
        )));
    };
    if command.now {
        let revoked = key.revoke().now().await?;
        return Ok(format!(
            "Fleet key {id} for {fleet} is revoked: {} of its servers shut down, and {} of their matches were abandoned.",
            revoked.shut_down, revoked.abandoned
        ));
    }
    let revoked = key.revoke().await?;
    Ok(format!(
        "Fleet key {id} for {fleet} is revoked: {} of its servers shut down, and {} drain: they take no new match and shut down when their matches end.",
        revoked.shut_down, revoked.draining
    ))
}

/// The command.
pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<FleetKeyCommand>();
}
