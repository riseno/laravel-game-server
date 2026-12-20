use std::fmt;
use std::future::{Future, IntoFuture};
use std::pin::Pin;

use laravel::model::{create, model};
use laravel::str::Ulid;
use laravel::time::Timestamp;

use crate::Error;
use crate::integrations::organization::{current_organization, unscoped};
use crate::models::fleet::Fleets;
use crate::models::{credentials, ending};

/// A key a fleet's servers register with: a long secret, kept as its SHA-256, shown once when
/// it's issued. A fleet can have several at once, so one can be rotated; a revoked key registers
/// no more servers, and the servers it registered drain: they take no new match, and shut down
/// when their matches end.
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
/// the servers it registers; issuing one needs an organization current.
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
    /// Issue a new key for `fleet`, in the current organization (`0` without the `organization`
    /// feature).
    ///
    /// # Errors
    ///
    /// [`Error::UnknownFleet`] for a fleet that isn't defined; with the `organization` feature,
    /// [`Error::Config`] when no organization is current; and the database's.
    pub async fn issue(fleet: &str) -> laravel::Result<NewFleetKey> {
        let organization_id = current_organization("FleetKey::issue(..)")?;
        Fleets::current().await?.get(fleet)?;
        let secret = credentials::secret();
        // Its organization named, on the central database whatever the organization's is.
        let key = unscoped(|| {
            create!(FleetKey {
                organization_id,
                fleet,
                key_hash: credentials::hash(&secret),
            })
        })
        .await?;
        let plain_text = credentials::plain_text(key.id, &secret);
        Ok(NewFleetKey { key, plain_text })
    }

    /// Revoke the key: it registers no more servers, and the servers it registered drain. Each
    /// takes no new match from now on, may still report the matches it has, and shuts down when
    /// the last one ends; one with no match shuts down now. [`now`](PendingRevoke::now) shuts
    /// them all down at once, and abandons their matches.
    ///
    /// ```no_run
    /// # async fn example(mut key: laravel_game_server::FleetKey) -> laravel::Result<()> {
    /// let revoked = key.revoke().await?;
    /// println!("{} servers shut down, {} draining", revoked.shut_down, revoked.draining);
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The database's, once awaited.
    pub fn revoke(&mut self) -> PendingRevoke<'_> {
        PendingRevoke {
            key: self,
            at_once: false,
        }
    }

    /// The key whose plain text is `token`, unless it's revoked: `UnknownFleetKey` for anything
    /// else, the same whatever was wrong.
    pub(crate) async fn authenticate(token: Option<&str>) -> laravel::Result<Self> {
        let (id, secret) = token
            .and_then(credentials::split)
            .ok_or(Error::UnknownFleetKey)?;
        // The request has no organization current: the key says whose it is.
        let key = unscoped(|| Self::query().filter(Self::id.eq(id)).first()).await?;
        key.filter(|key| key.revoked_at.is_none() && credentials::matches(secret, &key.key_hash))
            .ok_or_else(|| Error::UnknownFleetKey.into())
    }
}

/// A revocation on its way: [`FleetKey::revoke`] starts it, and awaiting it revokes.
///
/// ```no_run
/// # async fn example(mut key: laravel_game_server::FleetKey) -> laravel::Result<()> {
/// key.revoke().now().await?;    // a leaked key: take its servers out now
/// # Ok(()) }
/// ```
#[derive(Debug)]
#[must_use = "a key is revoked when the revocation is awaited"]
pub struct PendingRevoke<'a> {
    key: &'a mut FleetKey,
    at_once: bool,
}

impl PendingRevoke<'_> {
    /// Shut the key's servers down now rather than drain them: their matches are abandoned, with
    /// `MatchAbandoned { reason: ServerShutdown }`, as for a key that leaked.
    ///
    /// ```no_run
    /// # async fn example(mut key: laravel_game_server::FleetKey) -> laravel::Result<()> {
    /// let revoked = key.revoke().now().await?;
    /// println!("{} servers shut down, {} matches abandoned", revoked.shut_down, revoked.abandoned);
    /// # Ok(()) }
    /// ```
    pub const fn now(mut self) -> Self {
        self.at_once = true;
        self
    }
}

impl<'a> IntoFuture for PendingRevoke<'a> {
    type Output = laravel::Result<Revoked>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let revoked = ending::revoke(self.key.id, self.at_once).await?;
            if let Some(key) = unscoped(|| FleetKey::find(self.key.id)).await? {
                *self.key = key;
            }
            Ok(revoked)
        })
    }
}

/// What revoking a key did to the servers it registered.
///
/// ```no_run
/// # async fn example(mut key: laravel_game_server::FleetKey) -> laravel::Result<()> {
/// let revoked = key.revoke().await?;
/// assert_eq!(revoked.abandoned, 0, "draining abandons no match");
/// # Ok(()) }
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Revoked {
    /// Servers that shut down now: every live one with [`now`](PendingRevoke::now), else those
    /// with no match.
    pub shut_down: usize,
    /// Servers draining: they take no new match, and shut down when their last match ends.
    pub draining: usize,
    /// Matches abandoned with their servers, with [`now`](PendingRevoke::now) only.
    pub abandoned: usize,
}
