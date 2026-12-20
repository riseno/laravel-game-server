//! The sweeper and the prune: a server that stops beating is taken out once, its matches handed
//! back, however many app servers sweep and beat at once; servers that ended long ago are deleted.

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use common::{Cluster, application, cluster, cluster_with, fleets};
use laravel::db::{self, col, values};
use laravel::event::{Event, EventFake};
use laravel::str::Ulid;
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use laravel_game_server::prelude::*;
use laravel_game_server::testing;
use laravel_game_server_client::protocol::Registered;
use serde_json::{Value, json};

/// The sweeper, now, on instance `i`.
async fn sweep(cluster: &Cluster, i: usize) {
    cluster.on(i, async || testing::sweep().await).await;
}

/// The matches handed back on any instance, in the order each instance dispatched them.
fn handed_back(fakes: &[EventFake]) -> Vec<(Ulid, AbandonReason)> {
    fakes
        .iter()
        .flat_map(|fake| fake.dispatched::<MatchAbandoned>())
        .map(|event| (event.game_match.id, event.reason))
        .collect()
}

/// A ready server of `fleet` with a match of the player 7: the server and the match.
async fn busy(cluster: &Cluster, fleet: &str) -> (Registered, Ulid) {
    let server = cluster.ready(fleet).await;
    let match_id = cluster.assign(&server, &["7"]).await;
    (server, match_id)
}

#[tokio::test]
async fn the_sweeper_takes_out_servers_that_missed_their_heartbeats_and_hands_their_matches_back() {
    let cluster = cluster(2).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let missed = cluster.ready("eu-ranked").await;
    let first = cluster.assign(&missed, &["7", "9"]).await;
    let registering = cluster.register("eu-casual").await;
    let (beat, beat_match) = busy(&cluster, "eu-ranked").await;
    let (on_the_line, _) = busy(&cluster, "eu-ranked").await;
    let shut_down = cluster.ready("eu-ranked").await;
    cluster
        .app()
        .delete(format!("/game/servers/{}", shut_down.id))
        .token(&shut_down.token)
        .await
        .assert_ok();
    cluster.travel_to("2026-12-19T10:00:05Z");
    let second = cluster.assign(&missed, &["12"]).await;
    cluster.heartbeat(0, &on_the_line).await.assert_ok();
    cluster.travel_to("2026-12-19T10:00:06Z");
    cluster.heartbeat(1, &beat).await.assert_ok();
    let fakes = cluster.fakes().await;

    cluster.travel_to("2026-12-19T10:00:20Z");
    let output = cluster.apps[1].command("game-server:sweep").await;
    output.assert_successful();
    output.assert_error_output_contains(
        "2 servers missed their heartbeats and are unhealthy; 2 of their matches were abandoned.",
    );

    let at: Timestamp = "2026-12-19T10:00:20Z".parse().unwrap();
    for registered in [&missed, &registering] {
        let swept = cluster.server(registered).await;
        assert_eq!(
            (swept.state, swept.matches, swept.ended_at),
            (ServerState::Unhealthy, 0, Some(at))
        );
    }
    for id in [first, second] {
        let abandoned = cluster.game_match(id).await;
        assert_eq!(
            (abandoned.state, abandoned.ended_at),
            (MatchState::Abandoned, Some(at))
        );
    }
    assert_eq!(
        handed_back(&fakes),
        [
            (first, AbandonReason::ServerUnhealthy),
            (second, AbandonReason::ServerUnhealthy)
        ]
    );
    let events = fakes[1].dispatched::<MatchAbandoned>();
    assert_eq!(events[0].game_match.players.0, ["7", "9"]);
    assert_eq!(events[0].game_match.state, MatchState::Abandoned);

    // Healthy until 10:00:21, and until 10:00:20, which isn't before now: both stay. The one that
    // shut down stays as it ended.
    assert_eq!(cluster.server(&beat).await.state, ServerState::Allocated);
    assert_eq!(
        cluster.game_match(beat_match).await.state,
        MatchState::Allocated
    );
    assert_eq!(
        cluster.server(&on_the_line).await.state,
        ServerState::Allocated
    );
    let ended = cluster.server(&shut_down).await;
    assert_eq!(ended.state, ServerState::Shutdown);
    assert_ne!(ended.ended_at, Some(at));

    // Final: its heartbeat is told to register again, and another sweep finds nothing more.
    cluster
        .heartbeat(0, &missed)
        .await
        .assert_status(410)
        .assert_json_path("state", "unhealthy");
    sweep(&cluster, 0).await;
    assert_eq!(handed_back(&fakes).len(), 2);

    // A fleet's own threshold: us-quick beats every 2 s and may miss 2.
    let quick = cluster.ready("us-quick").await;
    cluster.travel_to("2026-12-19T10:00:24Z");
    sweep(&cluster, 0).await;
    assert_eq!(cluster.server(&quick).await.state, ServerState::Ready);
    cluster.travel_to("2026-12-19T10:00:25Z");
    cluster
        .app()
        .command("game-server:sweep")
        .await
        .assert_successful()
        .assert_error_output_contains(
            "1 server missed its heartbeats and is unhealthy; 0 of its matches were abandoned.",
        );
    assert_eq!(cluster.server(&quick).await.state, ServerState::Unhealthy);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_beat_is_never_swept_by_sweeps_on_several_app_servers_at_once() {
    let cluster = cluster(4).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let mut servers = Vec::new();
    for _ in 0..12 {
        servers.push(busy(&cluster, "eu-ranked").await);
    }
    // The first four beat at 10:00:10, so they're healthy until 10:00:25.
    cluster.travel_to("2026-12-19T10:00:10Z");
    for (server, _) in &servers[..4] {
        cluster.heartbeat(0, server).await.assert_ok();
    }
    let fakes = cluster.fakes().await;

    // At 10:00:16 the others are a second past their threshold: the first eight beat four times
    // each while the app servers sweep, all at once. Of the last four, none beats.
    cluster.travel_to("2026-12-19T10:00:16Z");
    let beats = cluster
        .race(40, |i| {
            let app = cluster.apps[i % 4].clone();
            let server = servers[(i - i / 5) % 8].0.clone();
            Box::pin(async move {
                if i % 5 == 0 {
                    testing::sweep().await;
                    return None;
                }
                let response = app
                    .post(format!("/game/servers/{}/heartbeat", server.id))
                    .token(&server.token)
                    .json(json!({}))
                    .await;
                Some((server.id, response.status().as_u16()))
            })
        })
        .await;

    let returned = handed_back(&fakes);
    let unique: BTreeSet<Ulid> = returned.iter().map(|(id, _)| *id).collect();
    assert_eq!(unique.len(), returned.len(), "each once: {returned:?}");
    for (n, (server, match_id)) in servers.iter().enumerate() {
        let statuses: BTreeSet<u16> = beats
            .iter()
            .flatten()
            .filter(|(id, _)| *id == server.id)
            .map(|(_, status)| *status)
            .collect();
        let state = cluster.server(server).await.state;
        let abandoned = returned.contains(&(*match_id, AbandonReason::ServerUnhealthy));
        match n {
            0..4 => assert_eq!(statuses, BTreeSet::from([200]), "it beat in time"),
            4..8 => assert!(
                statuses == BTreeSet::from([200]) || statuses == BTreeSet::from([410]),
                "the sweep or the heartbeat first, never both: {statuses:?}"
            ),
            _ => assert!(statuses.is_empty()),
        }
        if statuses.contains(&200) {
            assert_eq!(state, ServerState::Allocated, "a server that beat stays");
            assert!(!abandoned);
        } else {
            assert_eq!(state, ServerState::Unhealthy);
            assert!(abandoned, "its match handed back");
        }
    }
    // Those that beat are healthy until 10:00:31.
    sweep(&cluster, 3).await;
    assert_eq!(handed_back(&fakes).len(), returned.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sweeps_on_several_app_servers_at_once_take_each_server_out_once() {
    let cluster = cluster(4).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let mut matches = Vec::new();
    for _ in 0..10 {
        let (server, first) = busy(&cluster, "eu-casual").await;
        let second = cluster.assign(&server, &["9"]).await;
        matches.extend([first, second]);
    }
    let fakes = cluster.fakes().await;
    cluster.travel_to("2026-12-19T10:00:16Z");
    cluster
        .race(8, |_| Box::pin(async { testing::sweep().await }))
        .await;

    let mut handed_back: Vec<Ulid> = handed_back(&fakes).iter().map(|(id, _)| *id).collect();
    handed_back.sort();
    matches.sort();
    assert_eq!(handed_back, matches, "each match once");
    let unhealthy: u64 = cluster
        .on(0, async || {
            db::table("game_servers")
                .filter(col("state").eq(ServerState::Unhealthy))
                .count()
                .await
                .unwrap()
        })
        .await;
    assert_eq!(unhealthy, 10);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_result_and_a_sweep_at_once_end_a_match_once() {
    let cluster = cluster(4).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let mut servers = Vec::new();
    for _ in 0..12 {
        servers.push(busy(&cluster, "eu-ranked").await);
    }
    let fakes = cluster.fakes().await;
    cluster.travel_to("2026-12-19T10:00:16Z");
    let reports = cluster
        .race(18, |i| {
            let app = cluster.apps[i % 4].clone();
            let (server, match_id) = servers[(i - i / 3) % 12].clone();
            Box::pin(async move {
                if i % 3 == 0 {
                    testing::sweep().await;
                    return None;
                }
                let response = app
                    .post(format!("/game/matches/{match_id}/result"))
                    .token(&server.token)
                    .json(json!({ "placements": [{ "player": "7", "place": 1 }] }))
                    .await;
                Some((match_id, response.status().as_u16()))
            })
        })
        .await;

    let completed: Vec<Ulid> = fakes
        .iter()
        .flat_map(|fake| fake.dispatched::<MatchCompleted>())
        .map(|event| event.game_match.id)
        .collect();
    let handed_back = handed_back(&fakes);
    for (match_id, status) in reports.into_iter().flatten() {
        let state = cluster.game_match(match_id).await.state;
        let ended = (
            completed.iter().filter(|id| **id == match_id).count(),
            handed_back.iter().filter(|(id, _)| *id == match_id).count(),
        );
        match status {
            200 => assert_eq!((state, ended), (MatchState::Completed, (1, 0))),
            409 => assert_eq!((state, ended), (MatchState::Abandoned, (0, 1))),
            status => panic!("{status}"),
        }
    }
    sweep(&cluster, 0).await;
    let left: u64 = cluster
        .on(0, async || {
            db::table("game_servers")
                .filter(col("state").ne(ServerState::Unhealthy) | col("matches").ne(0))
                .count()
                .await
                .unwrap()
        })
        .await;
    assert_eq!(left, 0, "every server out, and none with a slot taken");
}

#[tokio::test]
async fn a_listener_that_fails_hears_its_event_again_and_doesnt_keep_the_others_from_theirs() {
    let seen: Arc<Mutex<Vec<Ulid>>> = Arc::default();
    let listened = seen.clone();
    let cluster = cluster_with(2, move |url, _| {
        let seen = listened.clone();
        application(url)
            .with_providers(|providers| {
                providers.add(fleets());
            })
            .with_events(move |events, _| {
                events.listen(move |event: Event<MatchAbandoned>| {
                    let seen = seen.clone();
                    async move {
                        let mut seen = seen.lock().unwrap();
                        seen.push(event.game_match.id);
                        if seen.len() == 1 {
                            return Err(laravel::Error::msg("the matchmaking queue is down"));
                        }
                        Ok(())
                    }
                });
            })
    })
    .await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let (first, first_match) = busy(&cluster, "eu-casual").await;
    let second_match = cluster.assign(&first, &["9"]).await;
    cluster.travel_to("2026-12-19T10:00:01Z");
    let (second, third_match) = busy(&cluster, "eu-casual").await;

    // The sweep is done when it commits: the failure is the listener's, kept on its event.
    cluster.travel_to("2026-12-19T10:00:20Z");
    cluster
        .app()
        .command("game-server:sweep")
        .await
        .assert_successful();
    let heard = seen.lock().unwrap().clone();
    let mut every = vec![first_match, second_match, third_match];
    every.sort();
    let mut once = heard.clone();
    once.sort();
    assert_eq!(once, every, "each handed back once, the failure among them");
    for server in [&first, &second] {
        assert_eq!(cluster.server(server).await.state, ServerState::Unhealthy);
    }
    let failed = heard[0];
    let error: Option<String> = cluster
        .on(0, async || {
            db::table("game_server_outbox")
                .filter(col("match_id").eq(failed))
                .value("last_error")
                .await
                .unwrap()
        })
        .await;
    assert_eq!(error.as_deref(), Some("the matchmaking queue is down"));

    // Another app server's tick sends it again once the lease runs out, and only it.
    cluster.apps[1].tick("game-server:outbox").await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 3, "the lease holds it a minute");
    for app in &cluster.apps {
        app.travel(61.seconds());
    }
    cluster.apps[1].tick("game-server:outbox").await.unwrap();
    cluster.apps[0].tick("game-server:outbox").await.unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [heard.clone(), vec![failed]].concat()
    );
}

/// `n` servers of eu-ranked written straight to the table, each with a label, in `state`,
/// healthy until `healthy_until` and ended at `ended_at`: more than registering one by one would
/// take. Their signing secrets aren't encrypted, so read them with `db::table`.
async fn insert_servers(
    cluster: &Cluster,
    n: usize,
    state: ServerState,
    healthy_until: &str,
    ended_at: Option<&str>,
) -> Vec<Ulid> {
    let healthy_until: Timestamp = healthy_until.parse().unwrap();
    let ended_at: Option<Timestamp> = ended_at.map(|at| at.parse().unwrap());
    let ids: Vec<Ulid> = (0..n).map(|_| laravel::str::ulid()).collect();
    cluster
        .on(0, async || {
            for few in ids.chunks(100) {
                let servers: Vec<_> = few
                    .iter()
                    .map(|id| values! {
                        id: *id, fleet: "eu-ranked", fleet_key_id: *id, region: "eu", address: "203.0.113.7",
                        ports: json!({ "game": 7777 }), labels: json!({ "mode": "ranked" }),
                        capacity: 1, state: state, token_hash: "", signing_secret: "",
                        last_heartbeat_at: healthy_until, healthy_until: healthy_until,
                        ended_at: ended_at, created_at: healthy_until, updated_at: healthy_until,
                    })
                    .collect();
                db::table("game_servers").insert(servers).await.unwrap();
                let labels: Vec<_> = few
                    .iter()
                    .map(|id| values! { server_id: *id, key: "mode", value: "ranked" })
                    .collect();
                db::table("game_server_labels")
                    .insert(labels)
                    .await
                    .unwrap();
            }
        })
        .await;
    ids
}

/// How many of the servers `ids` the table has in `state`.
async fn count_in(cluster: &Cluster, ids: &[Ulid], state: ServerState) -> u64 {
    let ids = ids.to_vec();
    cluster
        .on(0, async || {
            db::table("game_servers")
                .filter(col("id").is_in(ids) & col("state").eq(state))
                .count()
                .await
                .unwrap()
        })
        .await
}

#[tokio::test]
async fn a_sweep_takes_out_a_few_hundred_servers_at_a_time() {
    let cluster = cluster(1).await;
    let ids = insert_servers(
        &cluster,
        501,
        ServerState::Ready,
        "2026-12-19T10:00:00Z",
        None,
    )
    .await;
    cluster.travel_to("2026-12-19T10:00:01Z");
    cluster
        .app()
        .command("game-server:sweep")
        .await
        .assert_successful()
        .assert_error_output_contains("500 servers missed their heartbeats");
    assert_eq!(count_in(&cluster, &ids, ServerState::Unhealthy).await, 500);
    sweep(&cluster, 0).await;
    assert_eq!(count_in(&cluster, &ids, ServerState::Unhealthy).await, 501);
}

#[tokio::test]
async fn the_sweep_runs_every_five_seconds_and_the_prune_daily_each_on_one_server() {
    let cluster = cluster(1).await;
    let output = cluster.app().command("schedule:list --json").await;
    output.assert_successful();
    let tasks: Vec<Value> = serde_json::from_str(output.output()).unwrap();
    let task = |command: &str| {
        tasks
            .iter()
            .find(|task| task["command"].as_str().unwrap().ends_with(command))
            .unwrap_or_else(|| panic!("{command} isn't scheduled: {tasks:?}"))
    };
    let sweep = task("game-server:sweep");
    assert_eq!(
        (
            &sweep["expression"],
            &sweep["repeat_seconds"],
            &sweep["on_one_server"]
        ),
        (&json!("* * * * *"), &json!(5), &json!(true))
    );
    let prune = task("game-server:prune");
    assert_eq!(
        (&prune["expression"], &prune["on_one_server"]),
        (&json!("0 0 * * *"), &json!(true))
    );
}

/// How many rows of `table` have `column` among `ids`.
async fn rows(cluster: &Cluster, table: &'static str, column: &'static str, ids: &[Ulid]) -> u64 {
    let ids = ids.to_vec();
    cluster
        .on(0, async || {
            db::table(table)
                .filter(col(column).is_in(ids))
                .count()
                .await
                .unwrap()
        })
        .await
}

#[tokio::test]
async fn the_prune_deletes_servers_that_ended_long_ago_and_their_labels_and_keeps_their_matches() {
    let cluster = cluster(1).await;
    // Seven days before 2026-12-19T10:00:00Z is 2026-12-12T10:00:00Z.
    let old = insert_servers(
        &cluster,
        1_001,
        ServerState::Shutdown,
        "2026-12-01T00:00:00Z",
        Some("2026-12-12T09:59:59Z"),
    )
    .await;
    let unhealthy = insert_servers(
        &cluster,
        1,
        ServerState::Unhealthy,
        "2026-12-01T00:00:00Z",
        Some("2026-12-01T00:00:00Z"),
    )
    .await;
    let recent = insert_servers(
        &cluster,
        1,
        ServerState::Shutdown,
        "2026-12-01T00:00:00Z",
        Some("2026-12-12T10:00:00Z"),
    )
    .await;
    cluster.travel_to("2026-12-01T00:00:00Z");
    let live = cluster.ready("eu-ranked").await;
    let (reported, match_id) = busy(&cluster, "eu-ranked").await;
    cluster
        .app()
        .post(format!("/game/matches/{match_id}/result"))
        .token(&reported.token)
        .json(json!({ "placements": [{ "player": "7", "place": 1 }], "then_shutdown": true }))
        .await
        .assert_ok();

    cluster.travel_to("2026-12-19T10:00:00Z");
    cluster
        .app()
        .command("game-server:prune")
        .await
        .assert_successful()
        .assert_error_output_contains(
            "Pruned 1003 servers that ended and 1 event published more than 7 days ago.",
        );

    let gone = [old, unhealthy, vec![reported.id.parse().unwrap()]].concat();
    assert_eq!(rows(&cluster, "game_servers", "id", &gone).await, 0);
    assert_eq!(
        rows(&cluster, "game_server_labels", "server_id", &gone).await,
        0
    );
    assert_eq!(
        rows(&cluster, "game_servers", "id", &recent).await,
        1,
        "exactly 7 days ago"
    );
    assert_eq!(
        rows(&cluster, "game_server_labels", "server_id", &recent).await,
        1
    );
    assert_eq!(cluster.server(&live).await.state, ServerState::Ready);
    assert_eq!(
        cluster.game_match(match_id).await.state,
        MatchState::Completed,
        "matches stay"
    );
    assert_eq!(
        rows(&cluster, "match_results", "match_id", &[match_id]).await,
        1,
        "and results"
    );

    cluster
        .app()
        .command("game-server:prune")
        .await
        .assert_error_output_contains("Pruned 0 servers");
}

#[cfg(feature = "organization")]
mod organizations {
    use std::sync::{Arc, Mutex};

    use laravel::event::Event;
    use laravel::hash::PasswordHash;
    use laravel::model::create;
    use laravel_game_server_client::protocol::Data;
    use laravel_organization::Organization;

    use super::*;
    use crate::common::{ORGANIZATION, User, application, cluster_with, fleets, registration};

    /// What each listener saw: the event, its match's organization, the current one, and whether
    /// the guard refused its read without the scope.
    type Seen = Arc<Mutex<Vec<(&'static str, Ulid, i64, Option<i64>, bool)>>>;

    /// A ready server registered with a key issued in `organization`.
    async fn server_of(cluster: &Cluster, organization: &Organization) -> Registered {
        let key = cluster
            .on(0, async || {
                organization
                    .execute(|| async { Ok(FleetKey::issue("eu-ranked").await?.plain_text) })
                    .await
                    .unwrap()
            })
            .await;
        let response = cluster
            .app()
            .post("/game/servers")
            .token(&key)
            .json(registration())
            .await;
        response.assert_created();
        let server = serde_json::from_value::<Data<Registered>>(response.json())
            .unwrap()
            .data;
        cluster
            .app()
            .post(format!("/game/servers/{}/ready", server.id))
            .token(&server.token)
            .json(json!({}))
            .await
            .assert_ok();
        server
    }

    #[tokio::test]
    async fn the_events_run_as_their_matchs_organization() {
        let seen: Seen = Arc::default();
        let listened = seen.clone();
        let cluster = cluster_with(1, move |url, _| {
            let (completed, abandoned) = (listened.clone(), listened.clone());
            application(url)
                .with_providers(|providers| {
                    providers.add(fleets());
                })
                .with_events(move |events, _| {
                    events.listen(move |event: Event<MatchCompleted>| {
                        let seen = completed.clone();
                        async move {
                            let current = Organization::current().map(|current| current.id);
                            let guarded = GameMatch::query().count().await.is_err();
                            let game_match = &event.game_match;
                            let row = (
                                "completed",
                                game_match.id,
                                game_match.organization_id,
                                current,
                                guarded,
                            );
                            seen.lock().unwrap().push(row);
                        }
                    });
                    events.listen(move |event: Event<MatchAbandoned>| {
                        let seen = abandoned.clone();
                        async move {
                            let current = Organization::current().map(|current| current.id);
                            let guarded = GameMatch::query().count().await.is_err();
                            let game_match = &event.game_match;
                            let row = (
                                "abandoned",
                                game_match.id,
                                game_match.organization_id,
                                current,
                                guarded,
                            );
                            seen.lock().unwrap().push(row);
                        }
                    });
                })
        })
        .await;
        let (bow, leith) = cluster
            .on(0, async || {
                let owner = create!(User {
                    name: "Owner",
                    email: "owner@example.com",
                    password: PasswordHash::from("not a real hash"),
                })
                .await
                .unwrap();
                let owner_id = i64::try_from(owner.id).unwrap();
                let bow = create!(Organization {
                    name: "Bow",
                    owner_id
                })
                .await
                .unwrap();
                let leith = create!(Organization {
                    name: "Leith",
                    owner_id
                })
                .await
                .unwrap();
                (bow, leith)
            })
            .await;
        cluster.travel_to("2026-12-19T10:00:00Z");
        let (reports, leaves, misses) = (
            server_of(&cluster, &bow).await,
            server_of(&cluster, &leith).await,
            server_of(&cluster, &bow).await,
        );
        let tests = cluster.ready("eu-ranked").await;
        let mut matches = Vec::new();
        for server in [&reports, &leaves, &misses, &tests] {
            matches.push(cluster.assign(server, &["7"]).await);
        }

        cluster
            .app()
            .post(format!("/game/matches/{}/result", matches[0]))
            .token(&reports.token)
            .json(json!({ "placements": [{ "player": "7", "place": 1 }] }))
            .await
            .assert_ok();
        cluster
            .app()
            .delete(format!("/game/servers/{}", leaves.id))
            .token(&leaves.token)
            .await
            .assert_ok();
        cluster.travel_to("2026-12-19T10:00:16Z");
        cluster
            .app()
            .command("game-server:sweep")
            .await
            .assert_successful();

        let mut seen = seen.lock().unwrap().clone();
        seen.sort();
        let mut expected = vec![
            ("completed", matches[0], bow.id, Some(bow.id), true),
            ("abandoned", matches[1], leith.id, Some(leith.id), true),
            ("abandoned", matches[2], bow.id, Some(bow.id), true),
            (
                "abandoned",
                matches[3],
                ORGANIZATION,
                Some(ORGANIZATION),
                true,
            ),
        ];
        expected.sort();
        assert_eq!(seen, expected);
    }
}
