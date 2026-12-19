//! `game-server:fleet-key <fleet>`: issue a fleet key, shown once, or revoke one.

use laravel::console::{Console, clap};
use laravel::container::Registrar;
use laravel::str::Ulid;

use crate::FleetKey;
use crate::integrations::organization::unscoped;

/// Issue a key for a fleet's servers to register with, shown once, or revoke one with `--revoke`.
#[derive(clap::Parser)]
#[command(name = "game-server:fleet-key")]
pub(crate) struct FleetKeyCommand {
    /// The fleet, as `Fleet::define` names it.
    fleet: String,
    /// The id of a key of the fleet to revoke, instead of issuing one.
    #[arg(long)]
    revoke: Option<Ulid>,
    /// The organization the key is for.
    #[cfg(feature = "organization")]
    #[arg(long)]
    organization: Option<i64>,
}

#[laravel::console::command]
impl FleetKeyCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        #[cfg(feature = "organization")]
        if let Some(id) = self.organization {
            let organization = laravel_organization::Organization::find(id)
                .await?
                .ok_or_else(|| {
                    laravel::Error::msg(format!(
                        "No organization has the id {id}: give the id of one, as Organization::find finds it"
                    ))
                })?;
            let fleet = self.fleet.clone();
            let revoke = self.revoke;
            let line = organization.execute(|| run(fleet, revoke)).await?;
            console.info(line);
            return Ok(());
        }
        let line = run(self.fleet, self.revoke).await?;
        console.info(line);
        Ok(())
    }
}

/// Issue or revoke, and what to print.
async fn run(fleet: String, revoke: Option<Ulid>) -> laravel::Result<String> {
    let Some(id) = revoke else {
        let issued = FleetKey::issue(&fleet).await?;
        return Ok(format!(
            "Fleet key {} for {fleet}, shown this once: {}",
            issued.key.id, issued.plain_text
        ));
    };
    let key = unscoped(
        FleetKey::query()
            .filter(FleetKey::id.eq(id) & FleetKey::fleet.eq(fleet.as_str()))
            .first(),
    )
    .await?;
    let Some(mut key) = key else {
        return Err(laravel::Error::msg(format!(
            "No key of the fleet {fleet:?} has the id {id}: list them with FleetKey::query()"
        )));
    };
    key.revoke().await?;
    Ok(format!("Fleet key {id} for {fleet} is revoked."))
}

/// The command.
pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<FleetKeyCommand>();
}
