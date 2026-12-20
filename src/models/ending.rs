//! How a match ends, and a server with it: a result completes a match and frees its slot; a
//! server that shuts down or stops beating abandons its matches. Each end is a conditional
//! `UPDATE` in a transaction that locks the server's row first, as allocation's claim does, so it
//! happens once on any number of app servers; its events fire after the commit, as the match's
//! organization.

use std::collections::BTreeSet;

use laravel::db::{self, Condition, Json, col, values};
use laravel::str::Ulid;
use laravel::time::Timestamp;
use laravel_game_server_client::protocol::{Placement, ReportRequest, Reported, ServerStatus};

use crate::integrations::organization::unscoped;
use crate::models::lifecycle::ATTEMPTS;
use crate::{
    AbandonReason, Error, GameMatch, GameServer, MatchAbandoned, MatchCompleted, MatchResult,
    MatchState, ServerState,
};

/// The most servers one sweep takes out: the next sweep, five seconds on, takes the rest.
const SWEEP_AT_MOST: u64 = 500;

/// The most bytes of JSON a result's stats can be.
const LARGEST_STATS: usize = 16 * 1_024;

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
    let game_match = unscoped(GameMatch::find(id))
        .await?
        .filter(|game_match| game_match.server_id == server.id)
        .ok_or_else(unknown)?;
    check(&game_match, &report)?;
    let now = laravel::now().timestamp();
    // Boxed: the transaction holds its body inline on the stack in debug builds.
    let recorded = unscoped(db::transaction_with_attempts(ATTEMPTS, async |_| {
        Box::pin(record(server, &game_match, &report, now)).await
    }))
    .await?;
    let reported = Reported {
        match_id: id.to_string(),
        recorded: recorded.is_some(),
    };
    if let Some((completed, abandoned)) = recorded {
        dispatch(Some(completed), abandoned, AbandonReason::ServerShutdown).await?;
    }
    Ok(reported)
}

/// The error that says what to fix in `report`, a result of `game_match`, if there's one.
fn check(game_match: &GameMatch, report: &ReportRequest) -> Result<(), Error> {
    let invalid = |reason: &str, message: String| {
        Error::invalid(
            reason,
            format!("POST /matches/{}/result {message}", game_match.id),
        )
    };
    let players: BTreeSet<&str> = game_match.players.iter().map(String::as_str).collect();
    let mut placed = BTreeSet::new();
    for Placement { player, place } in &report.placements {
        if !players.contains(player.as_str()) {
            return Err(invalid(
                "A placement names a player who isn't in that match.",
                format!(
                    "places {player:?}, who isn't one of the match's players: place each of them once"
                ),
            ));
        }
        if !placed.insert(player.as_str()) {
            return Err(invalid(
                "A player is placed twice.",
                format!("places {player:?} twice: place each of the match's players once"),
            ));
        }
        if *place == 0 {
            return Err(invalid(
                "Places start at 1.",
                format!(
                    "places {player:?} at 0: give 1 for the winner, and players who tie the same place"
                ),
            ));
        }
    }
    if let Some(player) = players.difference(&placed).next() {
        return Err(invalid(
            "Every player of the match needs a placement.",
            format!(
                "doesn't place {player:?}: place each of the match's players once, players who tie, such as no-shows, at the same place"
            ),
        ));
    }
    if let Some(player) = report
        .scores
        .keys()
        .find(|player| !players.contains(player.as_str()))
    {
        return Err(invalid(
            "A score names a player who isn't in that match.",
            format!("scores {player:?}, who isn't one of the match's players: score only them"),
        ));
    }
    let size = report.stats.to_string().len();
    if size > LARGEST_STATS {
        return Err(invalid(
            "Those stats are too large.",
            format!("has stats of {size} bytes as JSON: send up to {LARGEST_STATS}"),
        ));
    }
    Ok(())
}

/// The transaction of a report: the completed match and the matches abandoned with the server, or
/// `None` when the match's result was in already.
async fn record(
    server: &GameServer,
    game_match: &GameMatch,
    report: &ReportRequest,
    now: Timestamp,
) -> laravel::Result<Option<(MatchCompleted, Vec<GameMatch>)>> {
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
    let row = GameServer::query().filter(GameServer::id.eq(server.id));
    row.update_values(values! { matches: col("matches") - 1 })
        .await?;
    row.filter(GameServer::state.eq(ServerState::Allocated) & GameServer::matches.eq(0))
        .update_values(values! { state: ServerState::Ready })
        .await?;
    let abandoned = if report.then_shutdown {
        end(server.id, ServerState::Shutdown, live(), now)
            .await?
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let game_match = GameMatch::find(game_match.id)
        .await?
        .ok_or_else(|| laravel::Error::msg("the match's row is gone"))?;
    let result = MatchResult::query()
        .filter(MatchResult::match_id.eq(game_match.id))
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg("the match's result is gone"))?;
    Ok(Some((MatchCompleted { game_match, result }, abandoned)))
}

/// Shut `server` down: `shutdown`, its matches abandoned with `MatchAbandoned`. What its
/// heartbeats would answer now, or `ServerGone` when it isn't live.
pub(crate) async fn deregister(server: &GameServer) -> laravel::Result<ServerStatus> {
    let now = laravel::now().timestamp();
    let ended = unscoped(db::transaction_with_attempts(ATTEMPTS, async |_| {
        Box::pin(end(server.id, ServerState::Shutdown, live(), now)).await
    }))
    .await?;
    let Some(abandoned) = ended else {
        let state = unscoped(GameServer::find(server.id))
            .await?
            .map_or(server.state, |server| server.state);
        return Err(Error::ServerGone { state }.into());
    };
    dispatch(None, abandoned, AbandonReason::ServerShutdown).await?;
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
/// `MatchAbandoned` once it commits. A listener's failure doesn't stop the others' events: the
/// first is returned once every event is out.
pub(crate) async fn sweep() -> laravel::Result<Swept> {
    let now = laravel::now().timestamp();
    let unhealthy = || live() & GameServer::healthy_until.lt(now);
    let ids: Vec<Ulid> = unscoped(
        GameServer::query()
            .filter(unhealthy())
            .order_by(GameServer::healthy_until.asc())
            .limit(SWEEP_AT_MOST)
            .pluck(GameServer::id),
    )
    .await?;
    let mut swept = Swept::default();
    let mut failed = None;
    for id in ids {
        let ended = unscoped(db::transaction_with_attempts(ATTEMPTS, async |_| {
            Box::pin(end(id, ServerState::Unhealthy, unhealthy(), now)).await
        }))
        .await?;
        // A heartbeat, or another sweep, came first.
        let Some(abandoned) = ended else { continue };
        swept.servers += 1;
        swept.matches += abandoned.len();
        keep_first(
            &mut failed,
            dispatch(None, abandoned, AbandonReason::ServerUnhealthy).await,
        );
    }
    failed.map_or(Ok(swept), Err)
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
/// and abandon its matches: the abandoned matches, oldest first, or `None` when the condition
/// didn't hold, as for a server that ended already. The conditional `UPDATE` comes first, so it's
/// the server's lock.
async fn end(
    id: Ulid,
    state: ServerState,
    condition: Condition,
    now: Timestamp,
) -> laravel::Result<Option<Vec<GameMatch>>> {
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
    Ok(Some(abandoned))
}

/// Dispatch `completed`, then `MatchAbandoned` with `reason` for each of `abandoned`, each as its
/// match's organization. Every event goes out even when a listener fails: the first failure is
/// returned at the end, and any other is reported.
async fn dispatch(
    completed: Option<MatchCompleted>,
    abandoned: Vec<GameMatch>,
    reason: AbandonReason,
) -> laravel::Result<()> {
    let mut failed = None;
    if let Some(completed) = completed {
        let organization_id = completed.game_match.organization_id;
        keep_first(&mut failed, dispatch_as(organization_id, completed).await);
    }
    for game_match in abandoned {
        let organization_id = game_match.organization_id;
        let event = MatchAbandoned { game_match, reason };
        keep_first(&mut failed, dispatch_as(organization_id, event).await);
    }
    failed.map_or(Ok(()), Err)
}

/// Keep `result`'s error in `failed` if it's the first, and report it if it isn't.
fn keep_first(failed: &mut Option<laravel::Error>, result: laravel::Result<()>) {
    if let Err(error) = result {
        match failed {
            None => *failed = Some(error),
            Some(_) => laravel::report(error),
        }
    }
}

/// Dispatch `event` as the organization `organization_id`, as its listeners expect: current,
/// with the `organization` feature. Organization `0`, or one that's gone, has none current, so a
/// listener's scoped query is refused rather than run in another's.
#[cfg(feature = "organization")]
async fn dispatch_as<E: Send + Sync + 'static>(
    organization_id: i64,
    event: E,
) -> laravel::Result<()> {
    if organization_id != 0
        && let Some(organization) =
            laravel_organization::Organization::find(organization_id).await?
    {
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
