use std::fmt;

use laravel::model::{create, model, update};
use laravel::str::Ulid;
use laravel::time::Timestamp;

use crate::Error;
use crate::integrations::organization::unscoped;
use crate::models::credentials;
use crate::models::fleet::Fleets;

/// A key a fleet's servers register with: a long secret, kept as its SHA-256, shown once when
/// it's issued. A fleet can have several at once, so one can be rotated; a revoked key registers
/// no more servers, and the servers it registered keep their own tokens.
///
/// ```no_run
/// use laravel_game_server::FleetKey;
///
/// # async fn example() -> laravel::Result<()> {
/// let issued = FleetKey::issue("eu-ranked").await?;
/// println!("GAME_FLEET_KEY={}", issued.plain_text);     // give it to the fleet's servers
/// # Ok(()) }
/// ```
///
/// `laravel game-server:fleet-key eu-ranked` does the same from the console. With the
/// `organization` feature, a key belongs to the organization current when it's issued, and so do
/// the servers it registers.
#[cfg_attr(
    feature = "organization",
    laravel_organization::belongs_to_organization
)]
#[model(table = "game_fleet_keys", hooks)]
#[non_exhaustive]
pub struct FleetKey {
    pub id: Ulid,
    /// The organization it belongs to, `0` without the `organization` feature.
    #[default]
    pub organization_id: i64,
    pub fleet: String,
    #[serde(skip)]
    pub(crate) key_hash: String,
    /// When a server last registered with it.
    pub last_used_at: Option<Timestamp>,
    /// When it was revoked; `None` while it registers servers.
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A key just issued, with its plain text: the one place the key's secret is. `Debug` hides it.
#[non_exhaustive]
pub struct NewFleetKey {
    pub key: FleetKey,
    /// `{id}|{secret}`: the bearer token the fleet's servers register with.
    pub plain_text: String,
}

impl fmt::Debug for NewFleetKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NewFleetKey")
            .field("key", &self.key)
            .field("plain_text", &"[hidden]")
            .finish()
    }
}

impl FleetKey {
    /// Issue a new key for `fleet`, in the current organization (`0` outside one).
    ///
    /// # Errors
    ///
    /// [`Error::UnknownFleet`] for a fleet that isn't defined, and the database's.
    pub async fn issue(fleet: &str) -> laravel::Result<NewFleetKey> {
        Fleets::current().await?.get(fleet)?;
        let secret = credentials::secret();
        let key = create!(FleetKey {
            fleet,
            key_hash: credentials::hash(&secret),
        })
        .await?;
        let plain_text = credentials::plain_text(key.id, &secret);
        Ok(NewFleetKey { key, plain_text })
    }

    /// Revoke the key: it registers no more servers.
    ///
    /// ```no_run
    /// # async fn example(mut key: laravel_game_server::FleetKey) -> laravel::Result<()> {
    /// key.revoke().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn revoke(&mut self) -> laravel::Result<()> {
        if self.revoked_at.is_none() {
            let now = laravel::now().timestamp();
            update!(self {
                revoked_at: Some(now)
            })
            .await?;
        }
        Ok(())
    }

    /// The key whose plain text is `token`, unless it's revoked: `UnknownFleetKey` for anything
    /// else, the same whatever was wrong.
    pub(crate) async fn authenticate(token: Option<&str>) -> laravel::Result<Self> {
        let (id, secret) = token
            .and_then(credentials::split)
            .ok_or(Error::UnknownFleetKey)?;
        // The request has no organization current: the key says whose it is.
        let key = unscoped(Self::query().filter(Self::id.eq(id)).first()).await?;
        key.filter(|key| key.revoked_at.is_none() && credentials::matches(secret, &key.key_hash))
            .ok_or_else(|| Error::UnknownFleetKey.into())
    }
}
