//! The `organization` feature: each laravel-organization `Organization` has fleet keys, servers,
//! matches and results of its own. Without the feature, everything is organization `0`.

use laravel::model::Hooks;
#[cfg(feature = "organization")]
use laravel::model::{Changes, Draft};

use crate::{Error, FleetKey, GameMatch, GameServer, MatchResult};

/// The current organization's id for `call`, or `Config` outside one: with the feature every key
/// and match is an organization's, so a call that lost its organization fails rather than act in
/// none.
#[cfg(feature = "organization")]
pub(crate) fn current_organization(call: &str) -> Result<i64, Error> {
    laravel_organization::Organization::current()
        .map(|organization| organization.id)
        .ok_or_else(|| {
            Error::config(
                call,
                "ran with no organization current: run it inside organization.execute(..), or on a route behind laravel-organization's IdentifyOrganization",
            )
        })
}

/// `0`: without the `organization` feature there's one set of everything.
#[cfg(not(feature = "organization"))]
pub(crate) fn current_organization(_: &str) -> Result<i64, Error> {
    Ok(0)
}

/// Runs `work`, which names its organization itself, on the central database and past
/// laravel-organization's guard: the match servers' routes and the sweeper have no organization
/// current, and act on a server's or a match's own. With `DatabasePerOrganization` the crate's
/// tables are central, while an organization's request and `execute` have its own database as
/// the default and the guard keeps a scoped model's table to it. `work` builds its queries inside,
/// as a query resolves its connection when it's built.
#[cfg(feature = "organization")]
pub(crate) async fn unscoped<F: IntoFuture>(work: impl FnOnce() -> F) -> F::Output {
    laravel_organization::central(|| laravel_organization::without_organization_scope(work())).await
}

/// Runs `work`: without the `organization` feature there's no guard, and one database.
#[cfg(not(feature = "organization"))]
pub(crate) async fn unscoped<F: IntoFuture>(work: impl FnOnce() -> F) -> F::Output {
    work().await
}

/// Runs `work` on the central database, with the guard on: the outbox, whose events dispatch as
/// their match's organization, which `execute` makes current with its own database.
#[cfg(feature = "organization")]
pub(crate) async fn central<F: IntoFuture>(work: impl FnOnce() -> F) -> F::Output {
    laravel_organization::central(work).await
}

/// Runs `work`: without the `organization` feature there's one database.
#[cfg(not(feature = "organization"))]
pub(crate) async fn central<F: IntoFuture>(work: impl FnOnce() -> F) -> F::Output {
    work().await
}

// With the feature, `#[belongs_to_organization]` makes the tables known to laravel-organization's
// guard, and its hooks check an app's own writes through the models. Without it, every row is
// organization 0, the column's default.
macro_rules! hooks {
    ($($model:ty),*) => {$(
        /// With the `organization` feature, a new one belongs to the current organization, unless
        /// the create names one, and a write to another organization's row is refused.
        impl Hooks for $model {
            #[cfg(feature = "organization")]
            async fn creating(draft: &mut Draft<Self>) -> laravel::Result<()> {
                laravel_organization::hooks::creating(draft)
            }

            #[cfg(feature = "organization")]
            async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
                laravel_organization::hooks::updating(self, changes).await
            }

            #[cfg(feature = "organization")]
            async fn deleting(&self) -> laravel::Result<()> {
                laravel_organization::hooks::deleting(self).await
            }
        }
    )*};
}

hooks!(FleetKey, GameServer, GameMatch, MatchResult);
