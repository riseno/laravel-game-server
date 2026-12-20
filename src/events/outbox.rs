//! The outbox: each `MatchCompleted` and `MatchAbandoned` is a row written in the transaction that
//! ended its match, so it commits or rolls back with the change. The change publishes its rows
//! after the commit, and the `game-server:outbox` tick, every second on every app server, publishes
//! any that a crash or a failing listener left. Publishing claims a row for a lease, dispatches its
//! event as its match's organization, then marks it published: a crash before the mark publishes
//! it again once the lease runs out, so an event comes at least once, and its match's id, the same
//! on each delivery, lets a listener drop a repeat.

use laravel::container::Registrar;
use laravel::db::{self, Builder, Condition, col, values};
use laravel::str::Ulid;
use laravel::time::{SignedDuration, Timestamp, ToSpan};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::integrations::organization::central;
use crate::{GameMatch, MatchAbandoned, MatchCompleted};

const OUTBOX: &str = "game_server_outbox";

/// How long a publisher has a row before another may take it.
const LEASE: SignedDuration = SignedDuration::from_secs(60);

/// How many rows the tick reads at a time.
const AT_ONCE: u64 = 100;

/// An event the outbox carries: the end of one match.
pub(crate) trait Outgoing: Serialize {
    const NAME: &'static str;

    fn game_match(&self) -> &GameMatch;
}

impl Outgoing for MatchCompleted {
    const NAME: &'static str = "MatchCompleted";

    fn game_match(&self) -> &GameMatch {
        &self.game_match
    }
}

impl Outgoing for MatchAbandoned {
    const NAME: &'static str = "MatchAbandoned";

    fn game_match(&self) -> &GameMatch {
        &self.game_match
    }
}

/// Write `event` to the outbox, in the caller's transaction.
pub(crate) async fn record<E: Outgoing>(event: &E) -> laravel::Result<()> {
    db::table(OUTBOX)
        .insert(values! {
            match_id: event.game_match().id,
            name: E::NAME,
            payload: serde_json::to_string(event)?,
            created_at: laravel::now().timestamp(),
        })
        .await?;
    Ok(())
}

/// Publish the events of the matches `ids` now, after the commit that wrote them, unless another
/// publisher has them. A listener's failure is reported and kept on its row, which the tick
/// publishes again after the lease. The outbox is central whatever organization is current.
pub(crate) async fn publish_now(ids: &[Ulid]) -> laravel::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    central(|| async {
        let rows = waiting(laravel::now().timestamp())
            .filter(col("match_id").is_in(ids.to_vec()))
            .get()
            .await?;
        for row in rows {
            deliver(row).await?;
        }
        Ok(())
    })
    .await
}

/// Publish every event that's waiting, oldest first: how many were. Safe on every app server at
/// once, as each row is claimed by one conditional update.
pub(crate) async fn publish() -> laravel::Result<u64> {
    central(|| async {
        let mut published = 0;
        loop {
            let rows: Vec<Row> = waiting(laravel::now().timestamp())
                .limit(AT_ONCE)
                .get()
                .await?;
            if rows.is_empty() {
                return Ok(published);
            }
            let mut claimed_any = false;
            for row in rows {
                match deliver(row).await? {
                    Delivered::Taken => {}
                    Delivered::Published => (claimed_any, published) = (true, published + 1),
                    Delivered::Failed => claimed_any = true,
                }
            }
            if !claimed_any {
                return Ok(published);
            }
        }
    })
    .await
}

/// The tick that publishes what's left, every second in each of the app's long-lived processes.
pub(crate) fn register(app: &mut Registrar) {
    app.ticks()
        .every(1.second(), async || publish().await.map(drop))
        .name("game-server:outbox");
}

#[derive(db::FromRow)]
struct Row {
    id: i64,
    name: String,
    payload: String,
}

/// What became of a row.
enum Delivered {
    /// Another publisher had it.
    Taken,
    Published,
    /// A listener failed: it goes out again after the lease.
    Failed,
}

/// The rows not published yet that no publisher holds at `now`, oldest first.
fn waiting(now: Timestamp) -> Builder {
    db::table(OUTBOX)
        .select(["id", "name", "payload"])
        .filter(col("published_at").is_null() & free(now))
        .order_by("id")
}

/// A row no publisher holds at `now`.
fn free(now: Timestamp) -> Condition {
    col("locked_until").is_null() | col("locked_until").le(now)
}

/// Claim `row` for a lease, dispatch its event, and mark it published, or keep the listener's
/// error on it.
async fn deliver(row: Row) -> laravel::Result<Delivered> {
    let now = laravel::now().timestamp();
    let claimed = db::table(OUTBOX)
        .filter(col("id").eq(row.id) & col("published_at").is_null() & free(now))
        .update(values! { locked_until: now + LEASE, attempts: col("attempts") + 1 })
        .await?;
    if claimed == 0 {
        return Ok(Delivered::Taken);
    }
    let published = match row.name.as_str() {
        MatchCompleted::NAME => dispatch::<MatchCompleted>(&row.payload).await,
        MatchAbandoned::NAME => dispatch::<MatchAbandoned>(&row.payload).await,
        other => Err(laravel::Error::msg(format!(
            "the game server outbox has an event it doesn't know, {other:?}, which a newer version of laravel-game-server wrote: deploy that version on every app server"
        ))),
    };
    let row = db::table(OUTBOX).filter(col("id").eq(row.id));
    match published {
        Ok(()) => {
            row.update(
                values! { published_at: laravel::now().timestamp(), last_error: None::<String> },
            )
            .await?;
            Ok(Delivered::Published)
        }
        Err(error) => {
            row.update(values! { last_error: error.to_string() })
                .await?;
            laravel::report(error);
            Ok(Delivered::Failed)
        }
    }
}

/// Dispatch the event in `payload` as its match's organization.
async fn dispatch<E>(payload: &str) -> laravel::Result<()>
where
    E: Outgoing + DeserializeOwned + Send + Sync + 'static,
{
    let event: E = serde_json::from_str(payload)?;
    dispatch_as(event.game_match().organization_id, event).await
}

/// Dispatch `event` as the organization `organization_id`, as its listeners expect: current, with
/// the `organization` feature. One that's gone has none current, so a listener's scoped query is
/// refused rather than run in another's.
#[cfg(feature = "organization")]
async fn dispatch_as<E: Send + Sync + 'static>(
    organization_id: i64,
    event: E,
) -> laravel::Result<()> {
    if let Some(organization) = laravel_organization::Organization::find(organization_id).await? {
        return organization
            .execute(|| laravel::event::dispatch(event))
            .await;
    }
    laravel::event::dispatch(event).await
}

/// Dispatch `event`: without the `organization` feature every event is organization `0`'s.
#[cfg(not(feature = "organization"))]
async fn dispatch_as<E: Send + Sync + 'static>(_: i64, event: E) -> laravel::Result<()> {
    laravel::event::dispatch(event).await
}
