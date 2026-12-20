//! `game-server:fleet-key <fleet>`: issue a fleet key, shown once, list the fleet's keys, or
//! revoke one and drain its servers.

use laravel::console::{Console, clap};
use laravel::container::Registrar;
use laravel::str::Ulid;
use laravel::time::Timestamp;
use serde_json::json;

use super::plural;
use crate::integrations::organization::{current_organization, unscoped};
use crate::{FleetKey, GameServer, ServerState};

/// Issue a key for a fleet's servers to register with, shown once; list the fleet's keys with
/// `--list`; or revoke one with `--revoke`: its servers drain, or shut down at once with `--now`.
#[derive(clap::Parser)]
#[command(name = "game-server:fleet-key")]
pub(crate) struct FleetKeyCommand {
    /// The fleet, as `Fleet::define` names it.
    fleet: String,
    /// List the fleet's keys, with their live servers, instead of issuing one.
    #[arg(long, conflicts_with = "revoke")]
    list: bool,
    /// The id of a key of the fleet to revoke, instead of issuing one.
    #[arg(long)]
    revoke: Option<Ulid>,
    /// Shut the revoked key's servers down now, abandoning their matches, rather than drain them.
    #[arg(long, requires = "revoke")]
    now: bool,
    /// Print JSON on stdout, for scripts: the new key, the list, or what the revoke did.
    #[arg(long)]
    json: bool,
    /// The organization the keys are for, by its slug or its id.
    #[cfg(feature = "organization")]
    #[arg(long)]
    organization: String,
}

#[laravel::console::command]
impl FleetKeyCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        #[cfg(feature = "organization")]
        {
            use laravel_organization::Organization;

            let named = &self.organization;
            let organization = match named.parse::<i64>() {
                Ok(id) => Organization::find(id).await?,
                Err(_) => {
                    Organization::query()
                        .filter(Organization::slug.eq(named.as_str()))
                        .first()
                        .await?
                }
            };
            let organization = organization.ok_or_else(|| {
                laravel::Error::msg(format!(
                    "No organization has the slug or id {named:?}: give one of an organization, such as --organization acme"
                ))
            })?;
            organization.execute(|| run(self, console)).await
        }
        #[cfg(not(feature = "organization"))]
        run(self, console).await
    }
}

/// Issue, list or revoke, and print what it did.
async fn run(command: FleetKeyCommand, console: &mut Console) -> laravel::Result<()> {
    let fleet = command.fleet.as_str();
    if command.list {
        return list(fleet, command.json, console).await;
    }
    let Some(id) = command.revoke else {
        let issued = FleetKey::issue(fleet).await?;
        if command.json {
            console.line(
                json!({ "id": issued.key.id, "fleet": fleet, "key": issued.plain_text })
                    .to_string(),
            );
        } else {
            console.info(format!(
                "Fleet key {} for {fleet}, shown this once: {}",
                issued.key.id, issued.plain_text
            ));
        }
        return Ok(());
    };
    let organization_id = current_organization("game-server:fleet-key --revoke")?;
    let key = unscoped(|| {
        FleetKey::query()
            .filter(
                FleetKey::id.eq(id)
                    & FleetKey::fleet.eq(fleet)
                    & FleetKey::organization_id.eq(organization_id),
            )
            .first()
    })
    .await?;
    let Some(mut key) = key else {
        return Err(laravel::Error::msg(format!(
            "No key of the fleet {fleet:?} has the id {id}: list them with `laravel game-server:fleet-key {fleet} --list`"
        )));
    };
    let before = key.revoked_at;
    let revoked = if command.now {
        key.revoke().now().await?
    } else {
        key.revoke().await?
    };
    if command.json {
        console.line(
            json!({
                "id": id,
                "fleet": fleet,
                "revoked_at": key.revoked_at,
                "shut_down": revoked.shut_down,
                "draining": revoked.draining,
                "abandoned": revoked.abandoned,
            })
            .to_string(),
        );
        return Ok(());
    }
    let abandoned = format!(
        "{} of their matches {} abandoned",
        revoked.abandoned,
        plural(revoked.abandoned, "was", "were")
    );
    console.info(match before {
        Some(at) if revoked.shut_down == 0 => format!(
            "Fleet key {id} for {fleet} was revoked already, at {at}: nothing changed, and {} of its servers drain.",
            revoked.draining
        ),
        Some(at) => format!(
            "Fleet key {id} for {fleet} was revoked already, at {at}: {} of its servers shut down now, and {abandoned}.",
            revoked.shut_down
        ),
        None if command.now => format!(
            "Fleet key {id} for {fleet} is revoked: {} of its servers shut down, and {abandoned}.",
            revoked.shut_down
        ),
        None => format!(
            "Fleet key {id} for {fleet} is revoked: {} of its servers shut down, and {} drain: they take no new match and shut down when their matches end.",
            revoked.shut_down, revoked.draining
        ),
    });
    Ok(())
}

/// Print the fleet's keys in the current organization, oldest first, with their live servers.
async fn list(fleet: &str, as_json: bool, console: &mut Console) -> laravel::Result<()> {
    let organization_id = current_organization("game-server:fleet-key --list")?;
    let keys = unscoped(|| {
        FleetKey::query()
            .filter(FleetKey::fleet.eq(fleet) & FleetKey::organization_id.eq(organization_id))
            .order_by(FleetKey::created_at.asc())
            .order_by(FleetKey::id.asc())
            .get()
    })
    .await?;
    let mut rows = Vec::with_capacity(keys.len());
    for key in &keys {
        let live = unscoped(|| {
            GameServer::query()
                .filter(
                    GameServer::fleet_key_id.eq(key.id)
                        & GameServer::state.is_in(ServerState::LIVE),
                )
                .count()
        })
        .await?;
        rows.push((key, live));
    }
    if as_json {
        let keys: Vec<_> = rows
            .iter()
            .map(|(key, live)| {
                json!({
                    "id": key.id,
                    "created_at": key.created_at,
                    "last_used_at": key.last_used_at,
                    "revoked_at": key.revoked_at,
                    "live_servers": live,
                })
            })
            .collect();
        console.line(serde_json::Value::Array(keys).to_string());
        return Ok(());
    }
    let when = |at: Option<Timestamp>| at.map_or_else(|| "never".to_owned(), |at| at.to_string());
    console.table(
        ["Id", "Created", "Last used", "Revoked", "Live servers"],
        rows.iter().map(|(key, live)| {
            [
                key.id.to_string(),
                key.created_at.to_string(),
                when(key.last_used_at),
                when(key.revoked_at),
                live.to_string(),
            ]
        }),
    );
    Ok(())
}

/// The command.
pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<FleetKeyCommand>();
}
