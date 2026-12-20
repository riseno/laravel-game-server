//! A server's registration and the start of its life: `registering`, then `ready`, kept alive by
//! heartbeats. Allocation, the sweeper and results move it on from there.

use std::collections::BTreeMap;

use laravel::db::{self, Json, col, values};
use laravel::model::create;
use laravel::time::{SignedDuration, Timestamp};
use laravel_game_server_client::protocol::{Assignment, Registered, ServerStatus};

use crate::integrations::organization::unscoped;
use crate::models::credentials;
use crate::models::fleet::{Fleet, Fleets, MOST_LABELS, check_labels};
use crate::{Error, FleetKey, GameMatch, GameServer, MatchState, ServerState};

/// How many times a write retries a deadlock or a lock timeout.
pub(crate) const ATTEMPTS: u32 = 5;

/// The most ports a server can have.
const MOST_PORTS: usize = 16;

/// What a server registers with, as its body has it.
#[derive(Clone, Debug)]
pub(crate) struct Registration {
    pub(crate) address: String,
    pub(crate) ports: BTreeMap<String, u16>,
    pub(crate) capacity: u32,
    pub(crate) labels: BTreeMap<String, String>,
}

impl Registration {
    /// The server's labels with its fleet's, or the error that says what to fix in the
    /// registration. A key any fleet sets is a fleet's word, so a server can't set it.
    fn check(&self, fleets: &Fleets, fleet: &Fleet) -> Result<BTreeMap<String, String>, Error> {
        let invalid = |message: String| {
            Error::invalid(
                "That registration isn't one the app can take.",
                format!("POST /servers {message}"),
            )
        };
        let address = &self.address;
        if address.is_empty()
            || address.len() > 253
            || address.contains(|c: char| c.is_whitespace() || c.is_control())
        {
            return Err(invalid(format!(
                "has the address {address:?}: give the host name or IP address players connect to, such as 203.0.113.7"
            )));
        }
        if self.ports.is_empty() || self.ports.len() > MOST_PORTS {
            return Err(invalid(format!(
                "has {} ports: give 1 to {MOST_PORTS}, such as {{\"game\": 7777}}",
                self.ports.len()
            )));
        }
        for (name, port) in &self.ports {
            let named = !name.is_empty()
                && name.len() <= 32
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
            if !named || *port == 0 {
                return Err(invalid(format!(
                    "has the port {name:?}: {port}: give a name of 1 to 32 of a-z, 0-9 and -, and a port of 1 to 65535"
                )));
            }
        }
        if !(1..=100).contains(&self.capacity) {
            return Err(invalid(format!(
                "has the capacity {}: give 1 to 100 matches at once",
                self.capacity
            )));
        }
        if let Some((key, setter)) = self
            .labels
            .keys()
            .find_map(|key| fleets.setting(key).map(|setter| (key, setter)))
        {
            return Err(invalid(format!(
                "sets the label {key:?}, which the fleet {:?} sets: leave it out, or give it another key",
                setter.name
            )));
        }
        let mut labels = fleet.labels.clone();
        labels.extend(self.labels.clone());
        check_labels(&labels).map_err(|message| {
            invalid(format!("{message} (up to {MOST_LABELS} with its fleet's)"))
        })?;
        Ok(labels)
    }
}

/// Register a server of `key`'s fleet, in `key`'s organization: `registering`, alive for its
/// fleet's threshold, with a new server token and signing secret, which only the answer holds.
pub(crate) async fn register(
    key: &FleetKey,
    registration: Registration,
) -> laravel::Result<Registered> {
    let fleets = Fleets::current().await?;
    let fleet = fleets.get(&key.fleet)?;
    let labels = registration.check(&fleets, &fleet)?;
    let (token, signing_secret) = (credentials::secret(), credentials::secret());
    let now = laravel::now().timestamp();
    let healthy_until = healthy_until(&fleet, now)?;
    // The request has no organization current: the key says whose it is.
    let server = unscoped(|| db::transaction_with_attempts(ATTEMPTS, async |_| {
        let server = create!(GameServer {
            organization_id: key.organization_id,
            fleet: fleet.name.as_str(),
            fleet_key_id: key.id,
            region: fleet.region_name(),
            address: registration.address.as_str(),
            ports: Json(registration.ports.clone()),
            labels: Json(labels.clone()),
            capacity: i32::try_from(registration.capacity).expect("checked: 1 to 100"),
            state: ServerState::Registering,
            last_heartbeat_at: now,
            healthy_until,
            token_hash: credentials::hash(&token),
            signing_secret: signing_secret.as_str(),
        })
        .await?;
        // Allocation matches labels by this table: one row a label, as SQL can't look into JSON
        // the same way on every database.
        let rows: Vec<_> = labels
            .iter()
            .map(|(label, value)| values! { server_id: server.id, key: label.as_str(), value: value.as_str() })
            .collect();
        if !rows.is_empty() {
            db::table("game_server_labels").insert(rows).await?;
        }
        FleetKey::query()
            .filter(FleetKey::id.eq(key.id))
            .update_values(values! { last_used_at: now })
            .await?;
        Ok(server)
    }))
    .await?;
    Ok(Registered {
        id: server.id.to_string(),
        token: credentials::plain_text(server.id, &token),
        signing_secret,
        fleet: server.fleet.clone(),
        region: server.region.clone(),
        labels,
        capacity: registration.capacity,
        state: server.state.into(),
        heartbeat_seconds: u32::try_from(fleet.heartbeat_every.as_secs()).expect("1 to 60"),
        unhealthy_after: fleet.unhealthy_after,
    })
}

/// Make `server` ready, if it's registering, and count it as a heartbeat: its state and matches.
/// A server that's ready or allocated already stays as it is.
pub(crate) async fn ready(server: &GameServer) -> laravel::Result<ServerStatus> {
    let now = laravel::now().timestamp();
    unscoped(|| {
        GameServer::query()
            .filter(GameServer::id.eq(server.id) & GameServer::state.eq(ServerState::Registering))
            .update_values(values! { state: ServerState::Ready, ready_at: now })
    })
    .await?;
    status(&beat(server).await?).await
}

/// Count a heartbeat of `server`: one conditional `UPDATE` of a live server, which the sweeper's
/// own conditional `UPDATE` can't cross. `heartbeats + 1` changes the row even on a clock that
/// stands still, so MySQL counts it. The server as it is now, or `ServerGone`.
pub(crate) async fn beat(server: &GameServer) -> laravel::Result<GameServer> {
    let fleet = Fleets::current().await?.get(&server.fleet)?;
    let now = laravel::now().timestamp();
    let healthy_until = healthy_until(&fleet, now)?;
    let beaten = unscoped(|| {
        GameServer::query()
            .filter(GameServer::id.eq(server.id) & GameServer::state.is_in(ServerState::LIVE))
            .update_values(values! {
                heartbeats: col("heartbeats") + 1,
                last_heartbeat_at: now,
                healthy_until: healthy_until,
            })
    })
    .await?;
    let found = unscoped(|| GameServer::find(server.id))
        .await?
        .ok_or_else(|| laravel::Error::msg("the server's row is gone"))?;
    if beaten == 0 {
        return Err(Error::ServerGone { state: found.state }.into());
    }
    Ok(found)
}

/// `server`'s state and every match it has now, as its `ready` and heartbeats answer.
pub(crate) async fn status(server: &GameServer) -> laravel::Result<ServerStatus> {
    Ok(ServerStatus {
        state: server.state.into(),
        matches: assignments(server).await?,
    })
}

/// Every match `server` has now, oldest first.
pub(crate) async fn assignments(server: &GameServer) -> laravel::Result<Vec<Assignment>> {
    let matches = unscoped(|| {
        GameMatch::query()
            .filter(GameMatch::server_id.eq(server.id) & GameMatch::state.eq(MatchState::Allocated))
            .order_by(GameMatch::allocated_at.asc())
            .order_by(GameMatch::id.asc())
            .get()
    })
    .await?;
    Ok(matches.iter().map(GameMatch::assignment).collect())
}

/// When a server of `fleet` that beat at `now` is unhealthy unless it beats again.
pub(crate) fn healthy_until(fleet: &Fleet, now: Timestamp) -> laravel::Result<Timestamp> {
    Ok(now + SignedDuration::try_from(fleet.threshold())?)
}
