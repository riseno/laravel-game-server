//! Several app servers at once: allocations against a report with `then_shutdown`, and many
//! allocations against a small fleet that beats, reports and is swept meanwhile.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{Cluster, capacity, cluster, dispatched, unscoped};
use laravel::db;
use laravel::str::Ulid;
use laravel::testing::prelude::*;
use laravel_game_server::prelude::*;
use laravel_game_server::testing;
use serde_json::{Value, json};

/// A match of `players`, allocated as soon as a slot is free.
async fn allocate_when_free(players: [String; 2]) -> Allocation {
    let started = Instant::now();
    loop {
        match GameServers::allocate(AllocationRequest::new("eu").players(players.clone())).await {
            Ok(allocation) => return allocation,
            Err(error) if error.is_no_server_ready() => {
                assert!(
                    started.elapsed() < Duration::from_secs(60),
                    "no slot came free"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => panic!("{error}"),
        }
    }
}

/// A result placing `players` in order.
fn result(players: &[String], then_shutdown: bool) -> Value {
    let placements: Vec<Value> = (1..)
        .zip(players)
        .map(|(place, player)| json!({ "player": player, "place": place }))
        .collect();
    json!({ "placements": placements, "then_shutdown": then_shutdown })
}

/// The matches the database has.
async fn matches(cluster: &Cluster) -> Vec<GameMatch> {
    cluster
        .on(0, async || {
            unscoped(GameMatch::query().get()).await.unwrap()
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_match_lands_on_a_server_after_its_then_shutdown_report_on_any_app_server() {
    let cluster = cluster(4).await;
    let fakes = cluster.fakes().await;
    let mut handed_back = 0;
    for round in 0..6 {
        let server = cluster.ready_with("eu-ranked", capacity(4)).await;
        let first = cluster
            .on(0, async || {
                GameServers::allocate(AllocationRequest::new("eu").players(["7", "9"]))
                    .await
                    .unwrap()
                    .match_id
            })
            .await;
        let report = result(&["7".into(), "9".into()], true);

        // The report, a little later each round, against 15 allocations on four app servers.
        let allocated = cluster
            .race(16, |i| {
                let app = cluster.apps[i % 4].clone();
                let (server, report) = (server.clone(), report.clone());
                Box::pin(async move {
                    if i == 0 {
                        tokio::time::sleep(Duration::from_millis(round * 10)).await;
                        app.post(format!("/game/matches/{first}/result"))
                            .token(&server.token)
                            .json(report)
                            .await
                            .assert_ok();
                        return None;
                    }
                    let request = AllocationRequest::new("eu").players([format!("{i}")]);
                    match GameServers::allocate(request).await {
                        Ok(allocation) => Some(allocation.match_id),
                        Err(error) if error.is_no_server_ready() => None,
                        Err(error) => panic!("{error}"),
                    }
                })
            })
            .await;
        let allocated: BTreeSet<Ulid> = allocated.into_iter().flatten().collect();
        assert!(
            allocated.len() <= 3,
            "the server's free slots: {allocated:?}"
        );

        let shut = cluster.server(&server).await;
        assert_eq!((shut.state, shut.matches), (ServerState::Shutdown, 0));
        let server_id = shut.id;
        let on_it: Vec<GameMatch> = matches(&cluster)
            .await
            .into_iter()
            .filter(|game_match| game_match.server_id == server_id)
            .collect();
        assert_eq!(on_it.len(), allocated.len() + 1);
        for game_match in on_it {
            if game_match.id == first {
                assert_eq!(game_match.state, MatchState::Completed);
            } else {
                assert!(allocated.contains(&game_match.id));
                assert_eq!(
                    game_match.state,
                    MatchState::Abandoned,
                    "handed back with the shutdown"
                );
            }
        }
        let abandoned: Vec<Ulid> = dispatched::<MatchAbandoned>(&fakes)
            .into_iter()
            .filter(|event| event.game_match.server_id == server_id)
            .map(|event| {
                assert_eq!(event.reason, AbandonReason::ServerShutdown);
                event.game_match.id
            })
            .collect();
        assert_eq!(abandoned.len(), allocated.len(), "each once");
        assert_eq!(abandoned.into_iter().collect::<BTreeSet<_>>(), allocated);
        handed_back += allocated.len();
    }
    assert_eq!(dispatched::<MatchCompleted>(&fakes).len(), 6);
    assert!(handed_back > 0, "an allocation committed before a report");
}

/// What one of the race's requests did.
enum Job {
    Swept,
    Beat(u16),
    Played(Ulid),
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_app_servers_allocating_at_once_share_a_small_fleet_each_slot_once() {
    let cluster = cluster(4).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    // A server with a match that stops beating at 10:00:00.
    let stale = cluster.ready("eu-ranked").await;
    let lost = cluster
        .on(0, async || {
            GameServers::allocate(AllocationRequest::new("eu").players(["1"]))
                .await
                .unwrap()
                .match_id
        })
        .await;
    let mut fleet = Vec::new();
    for slots in [2, 1, 1] {
        fleet.push((
            cluster.ready_with("eu-ranked", capacity(slots)).await,
            slots,
        ));
    }
    cluster.travel_to("2026-12-19T10:00:10Z");
    for (server, _) in &fleet {
        cluster.heartbeat(0, server).await.assert_ok();
    }
    let fakes = cluster.fakes().await;
    // Past the stale server's threshold (10:00:15), and before the others' (10:00:25).
    cluster.travel_to("2026-12-19T10:00:16Z");

    // 32 matches against 4 slots, each played and reported on the app server that allocated it,
    // with 8 sweeps and 8 heartbeats among them, on four app servers.
    let fleet = Arc::new(fleet);
    let in_use: Arc<Vec<AtomicUsize>> =
        Arc::new((0..fleet.len()).map(|_| AtomicUsize::new(0)).collect());
    let jobs = cluster
        .race(48, |i| {
            let app = cluster.apps[i % 4].clone();
            let (fleet, in_use) = (Arc::clone(&fleet), Arc::clone(&in_use));
            Box::pin(async move {
                if i % 6 == 0 {
                    testing::sweep().await;
                    return Job::Swept;
                }
                if i % 6 == 1 {
                    let (server, _) = &fleet[i % 3];
                    let response = app
                        .post(format!("/game/servers/{}/heartbeat", server.id))
                        .token(&server.token)
                        .json(json!({}))
                        .await;
                    return Job::Beat(response.status().as_u16());
                }
                let players = [format!("{i}a"), format!("{i}b")];
                let allocation = allocate_when_free(players.clone()).await;
                let row = unscoped(GameServer::find(allocation.server_id))
                    .await
                    .unwrap()
                    .unwrap();
                assert!(
                    row.matches <= row.capacity,
                    "{} matches past its capacity",
                    row.matches
                );
                let n = fleet
                    .iter()
                    .position(|(server, _)| server.id == allocation.server_id.to_string())
                    .expect("a server of the fleet, never the stale one");
                let (server, slots) = &fleet[n];
                assert!(
                    in_use[n].fetch_add(1, Ordering::SeqCst) < *slots as usize,
                    "a slot given to two matches"
                );
                tokio::time::sleep(Duration::from_millis(2)).await;
                in_use[n].fetch_sub(1, Ordering::SeqCst);
                app.post(format!("/game/matches/{}/result", allocation.match_id))
                    .token(&server.token)
                    .json(result(&players, false))
                    .await
                    .assert_ok();
                Job::Played(allocation.match_id)
            })
        })
        .await;

    let mut played = BTreeSet::new();
    for job in jobs {
        match job {
            Job::Swept => {}
            Job::Beat(status) => assert_eq!(status, 200, "a server of the fleet stays"),
            Job::Played(match_id) => assert!(played.insert(match_id), "each match once"),
        }
    }
    assert_eq!(played.len(), 32);
    let completed: Vec<Ulid> = dispatched::<MatchCompleted>(&fakes)
        .into_iter()
        .map(|event| event.game_match.id)
        .collect();
    assert_eq!(completed.len(), 32, "one MatchCompleted a result");
    assert_eq!(completed.into_iter().collect::<BTreeSet<_>>(), played);
    let abandoned: Vec<(Ulid, AbandonReason)> = dispatched::<MatchAbandoned>(&fakes)
        .into_iter()
        .map(|event| (event.game_match.id, event.reason))
        .collect();
    assert_eq!(
        abandoned,
        [(lost, AbandonReason::ServerUnhealthy)],
        "swept once"
    );

    for game_match in matches(&cluster).await {
        let expected = if game_match.id == lost {
            MatchState::Abandoned
        } else {
            MatchState::Completed
        };
        assert_eq!(game_match.state, expected);
    }
    let results = cluster
        .on(0, async || {
            db::table("match_results").count().await.unwrap()
        })
        .await;
    assert_eq!(results, 32);
    assert_eq!(cluster.server(&stale).await.state, ServerState::Unhealthy);
    for (server, _) in fleet.iter() {
        let server = cluster.server(server).await;
        assert_eq!((server.state, server.matches), (ServerState::Ready, 0));
    }
}
