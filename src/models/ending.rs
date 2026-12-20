//! How a match ends, and a server with it: a result completes a match and frees its slot; a
//! server that shuts down or stops beating abandons its matches. Each end is a conditional
//! `UPDATE` in a transaction that locks the server's row first, as allocation's claim does, so it
//! happens once on any number of app servers; its events go to the outbox in that transaction and
//! out after the commit.

use laravel::db::{self, Condition, Json, col, values};
use laravel::str::Ulid;
use laravel::time::Timestamp;
use laravel_game_server_client::protocol::{ReportRequest, Reported, ServerStatus};

use crate::events::outbox;
use crate::integrations::organization::unscoped;
use crate::models::lifecycle::ATTEMPTS;
use crate::{
    AbandonReason, Error, GameMatch, GameServer, MatchAbandoned, MatchCompleted, MatchResult,
    MatchState, Revoked, ServerState,
};

/// The most servers one sweep takes out: the next sweep, five seconds on, takes the rest.
const SWEEP_AT_MOST: u64 = 500;

/// Record `report` as the result of `server`'s match `match_id`, once: the match completes and
/// its slot is free, and with `then_shutdown` the server shuts down in the same transaction, its
/// other matches abandoned. A second report of the match changes nothing and answers
/// `recorded: false`.
pub(crate) async fn report(
    server: &GameServer,
    match_id: &str,
    report: ReportRequest,
) -> laravel::Result<Reported> {
    let unknown = || Error::UnknownMatch {
        match_id: match_id.to_owned(),
    };
    let id: Ulid = match_id.parse().map_err(|_| unknown())?;
    // A match's server never changes once its allocation committed, so it's read before the
    // transaction.
    let game_match = unscoped(|| GameMatch::find(id))
        .await?
        .filter(|game_match| game_match.server_id == server.id)
        .ok_or_else(unknown)?;
    check(&game_match, &report)?;
    let now = laravel::now().timestamp();
    // Boxed: the transaction holds its body inline on the stack in debug builds.
    let ended = unscoped(|| {
        db::transaction_with_attempts(ATTEMPTS, async |_| {
            Box::pin(record(server, &game_match, &report, now)).await
        })
    })
    .await?;
    let reported = Reported {
        match_id: id.to_string(),
        recorded: ended.is_some(),
    };
    outbox::publish_now(&ended.unwrap_or_default()).await?;
    Ok(reported)
}

/// The error that says what to fix in `report`, a result of `game_match`, if there's one: the
/// client crate's checks, so the app and a match server's report refuse the same ones.
fn check(game_match: &GameMatch, report: &ReportRequest) -> Result<(), Error> {
    report.check(&game_match.players).map_err(|invalid| {
        Error::invalid(
            invalid.reason,
            format!("POST /matches/{}/result {}", game_match.id, invalid.detail),
        )
    })
}

/// The transaction of a report: the matches it ended, the completed one first, or `None` when the
/// match's result was in already.
async fn record(
    server: &GameServer,
    game_match: &GameMatch,
    report: &ReportRequest,
    now: Timestamp,
) -> laravel::Result<Option<Vec<Ulid>>> {
    lock(server.id).await?;
    // Unique on the match: a second report finds the first's row, and changes nothing.
    let inserted = db::table("match_results")
        .insert_or_ignore(values! {
            organization_id: game_match.organization_id,
            match_id: game_match.id,
            server_id: server.id,
            placements: Json(&report.placements),
            scores: Json(&report.scores),
            stats: &report.stats,
            created_at: now,
            updated_at: now,
        })
        .await?;
    if inserted == 0 {
        return Ok(None);
    }
    let completed = GameMatch::query()
        .filter(GameMatch::id.eq(game_match.id) & GameMatch::state.eq(MatchState::Allocated))
        .update_values(values! { state: MatchState::Completed, ended_at: now })
        .await?;
    if completed == 0 {
        // Abandoned when its server ended: the error rolls the result back.
        let state = GameMatch::find(game_match.id)
            .await?
            .map_or(MatchState::Abandoned, |game_match| game_match.state);
        return Err(Error::MatchEnded {
            match_id: game_match.id.to_string(),
            state,
        }
        .into());
    }
    let game_match = GameMatch::find(game_match.id)
        .await?
        .ok_or_else(|| laravel::Error::msg("the match's row is gone"))?;
    let result = MatchResult::query()
        .filter(MatchResult::match_id.eq(game_match.id))
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg("the match's result is gone"))?;
    let mut ended = vec![game_match.id];
    outbox::record(&MatchCompleted { game_match, result }).await?;
    let row = GameServer::query().filter(GameServer::id.eq(server.id));
    row.update_values(values! { matches: col("matches") - 1 })
        .await?;
    row.filter(GameServer::state.eq(ServerState::Allocated) & GameServer::matches.eq(0))
        .update_values(values! { state: ServerState::Ready })
        .await?;
    // With `then_shutdown` the server ends now; a draining one ends with its last match.
    let shut_down = if report.then_shutdown {
        live()
    } else {
        GameServer::state.eq(ServerState::Draining) & GameServer::matches.eq(0)
    };
    if let Some(abandoned) = end(server.id, ServerState::Shutdown, shut_down, now).await? {
        ended.extend(abandoned);
    }
    Ok(Some(ended))
}

/// Shut `server` down: `shutdown`, its matches abandoned with `MatchAbandoned`. What its
/// heartbeats would answer now, or `ServerGone` when it isn't live.
pub(crate) async fn deregister(server: &GameServer) -> laravel::Result<ServerStatus> {
    let now = laravel::now().timestamp();
    let ended = unscoped(|| {
        db::transaction_with_attempts(ATTEMPTS, async |_| {
            Box::pin(end(server.id, ServerState::Shutdown, live(), now)).await
        })
    })
    .await?;
    let Some(abandoned) = ended else {
        let state = unscoped(|| GameServer::find(server.id))
            .await?
            .map_or(server.state, |server| server.state);
        return Err(Error::ServerGone { state }.into());
    };
    outbox::publish_now(&abandoned).await?;
    Ok(ServerStatus {
        state: ServerState::Shutdown.into(),
        matches: Vec::new(),
    })
}

/// What a sweep did.
#[derive(Default)]
pub(crate) struct Swept {
    /// The servers it found unhealthy.
    pub(crate) servers: usize,
    /// Their matches it abandoned.
    pub(crate) matches: usize,
}

/// Take out the live servers whose heartbeats stopped, across organizations, up to
/// [`SWEEP_AT_MOST`] a run: each `unhealthy` by one conditional `UPDATE` on the condition it was
/// found by, so a heartbeat that committed first wins, and its matches abandoned with
/// `MatchAbandoned`, published once it commits.
pub(crate) async fn sweep() -> laravel::Result<Swept> {
    let now = laravel::now().timestamp();
    let unhealthy = || live() & GameServer::healthy_until.lt(now);
    let ids: Vec<Ulid> = unscoped(|| {
        GameServer::query()
            .filter(unhealthy())
            .order_by(GameServer::healthy_until.asc())
            .limit(SWEEP_AT_MOST)
            .pluck(GameServer::id)
    })
    .await?;
    let mut swept = Swept::default();
    for id in ids {
        let ended = unscoped(|| {
            db::transaction_with_attempts(ATTEMPTS, async |_| {
                Box::pin(end(id, ServerState::Unhealthy, unhealthy(), now)).await
            })
        })
        .await?;
        // A heartbeat, or another sweep, came first.
        let Some(abandoned) = ended else { continue };
        swept.servers += 1;
        swept.matches += abandoned.len();
        outbox::publish_now(&abandoned).await?;
    }
    Ok(swept)
}

/// Revoke the fleet key `key_id`, and drain its servers in the same transaction: one that's
/// `ready` or `allocated` becomes `draining`, which takes no new match and shuts down when its
/// last match ends, and one with no match shuts down now. `at_once` shuts every one down now,
/// abandoning their matches.
pub(crate) async fn revoke(key_id: Ulid, at_once: bool) -> laravel::Result<Revoked> {
    let now = laravel::now().timestamp();
    let (revoked, abandoned) = unscoped(|| {
        db::transaction_with_attempts(ATTEMPTS, async |_| {
            Box::pin(drain(key_id, at_once, now)).await
        })
    })
    .await?;
    outbox::publish_now(&abandoned).await?;
    Ok(revoked)
}

/// The transaction of [`revoke`]: what it did, and the matches it abandoned.
async fn drain(
    key_id: Ulid,
    at_once: bool,
    now: Timestamp,
) -> laravel::Result<(Revoked, Vec<Ulid>)> {
    db::table("game_fleet_keys")
        .filter(col("id").eq(key_id) & col("revoked_at").is_null())
        .update(values! { revoked_at: now, updated_at: now })
        .await?;
    let servers = GameServer::query().filter(GameServer::fleet_key_id.eq(key_id) & live());
    // One statement locks them all, so an allocation skips them or finds them draining.
    servers
        .clone()
        .filter(GameServer::state.is_in([ServerState::Ready, ServerState::Allocated]))
        .update_values(values! { state: ServerState::Draining })
        .await?;
    let ids: Vec<Ulid> = servers.pluck(GameServer::id).await?;
    let mut revoked = Revoked::default();
    let mut abandoned = Vec::new();
    for id in ids {
        let idle = if at_once {
            live()
        } else {
            GameServer::state.is_in([ServerState::Registering, ServerState::Draining])
                & GameServer::matches.eq(0)
        };
        match end(id, ServerState::Shutdown, idle, now).await? {
            Some(matches) => {
                revoked.shut_down += 1;
                abandoned.extend(matches);
            }
            None => revoked.draining += 1,
        }
    }
    revoked.abandoned = abandoned.len();
    Ok((revoked, abandoned))
}

/// A live server.
fn live() -> Condition {
    GameServer::state.is_in(ServerState::LIVE)
}

/// Lock the server `id`'s row for the rest of the transaction with a write that changes nothing:
/// allocation's claim skips or waits for it, every end of a server's match takes it before the
/// match's, and SQLite's write lock is taken at the start (a read first would get `BUSY` at once).
async fn lock(id: Ulid) -> laravel::Result<()> {
    db::table("game_servers")
        .filter(col("id").eq(id))
        .update(values! { matches: col("matches") })
        .await?;
    Ok(())
}

/// End the server `id` as `state`, with `ended_at` and no matches, if `condition` holds of it,
/// and abandon its matches, each with its `MatchAbandoned` in the outbox: the abandoned matches'
/// ids, oldest first, or `None` when the condition didn't hold, as for a server that ended
/// already. The conditional `UPDATE` comes first, so it's the server's lock.
async fn end(
    id: Ulid,
    state: ServerState,
    condition: Condition,
    now: Timestamp,
) -> laravel::Result<Option<Vec<Ulid>>> {
    let ended = GameServer::query()
        .filter(GameServer::id.eq(id) & condition)
        .update_values(values! { state: state, matches: 0, ended_at: now })
        .await?;
    if ended == 0 {
        return Ok(None);
    }
    // A locking read sees the matches of an allocation that committed while this waited for the
    // server's row, on MySQL too.
    let ids: Vec<Ulid> = GameMatch::query()
        .filter(GameMatch::server_id.eq(id) & GameMatch::state.eq(MatchState::Allocated))
        .lock_for_update()
        .pluck(GameMatch::id)
        .await?;
    if ids.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let matches = GameMatch::query().filter(GameMatch::id.is_in(ids));
    matches
        .update_values(values! { state: MatchState::Abandoned, ended_at: now })
        .await?;
    let abandoned = matches
        .order_by(GameMatch::allocated_at.asc())
        .order_by(GameMatch::id.asc())
        .get()
        .await?;
    let reason = if state == ServerState::Unhealthy {
        AbandonReason::ServerUnhealthy
    } else {
        AbandonReason::ServerShutdown
    };
    let mut ids = Vec::with_capacity(abandoned.len());
    for game_match in abandoned {
        ids.push(game_match.id);
        outbox::record(&MatchAbandoned { game_match, reason }).await?;
    }
    Ok(Some(ids))
}
