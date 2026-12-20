//! Results: a match server reports a match once, however often it sends it and on however many
//! app servers, and can shut down in the same request.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::{Cluster, cluster};
use laravel::db::{self, Json, col, values};
use laravel::event::{self, EventFake};
use laravel::str::Ulid;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_game_server::prelude::*;
use laravel_game_server_client::protocol::Registered;
use serde_json::{Value, json};

/// A ready server of eu-ranked that takes `capacity` matches at once.
async fn ready_with_capacity(cluster: &Cluster, capacity: u32) -> Registered {
    let body = json!({ "address": "203.0.113.7", "ports": { "game": 7777 }, "capacity": capacity });
    let server = cluster.register_with(0, "eu-ranked", body).await;
    cluster
        .app()
        .post(format!("/game/servers/{}/ready", server.id))
        .token(&server.token)
        .json(json!({}))
        .await
        .assert_ok();
    server
}

/// `POST /game/matches/{id}/result` on instance `i` with the server's token and `body`.
async fn report(
    cluster: &Cluster,
    i: usize,
    server: &Registered,
    match_id: impl std::fmt::Display,
    body: Value,
) -> TestResponse {
    cluster.apps[i % cluster.apps.len()]
        .post(format!("/game/matches/{match_id}/result"))
        .token(&server.token)
        .json(body)
        .await
}

/// A result of a match of the players 7 and 9: 7 wins.
fn seven_wins() -> Value {
    json!({
        "placements": [{ "player": "7", "place": 1 }, { "player": "9", "place": 2 }],
        "scores": { "7": 30, "9": 12 },
        "stats": { "kills": { "7": 4 } },
    })
}

/// The match `id` as the database has it.
async fn game_match(cluster: &Cluster, id: Ulid) -> GameMatch {
    cluster
        .on(0, async || {
            common::unscoped(GameMatch::find(id))
                .await
                .unwrap()
                .unwrap()
        })
        .await
}

/// The results the database has.
async fn results(cluster: &Cluster) -> Vec<MatchResult> {
    cluster
        .on(0, async || {
            common::unscoped(MatchResult::query().get()).await.unwrap()
        })
        .await
}

/// A fake of every event on each instance.
async fn fakes(cluster: &Cluster) -> Vec<EventFake> {
    let mut fakes = Vec::new();
    for i in 0..cluster.apps.len() {
        fakes.push(cluster.on(i, async || event::fake()).await);
    }
    fakes
}

/// The `E`s dispatched on any instance.
fn dispatched<E: Clone + Send + Sync + 'static>(fakes: &[EventFake]) -> Vec<E> {
    fakes
        .iter()
        .flat_map(|fake| fake.dispatched::<E>())
        .map(|event| (*event).clone())
        .collect()
}

#[tokio::test]
async fn a_result_completes_its_match_frees_its_slot_and_fires_match_completed_once() {
    let cluster = cluster(2).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let server = cluster.ready("eu-ranked").await;
    let match_id = cluster.assign(&server, &["7", "9"]).await;
    let fakes = fakes(&cluster).await;

    cluster.travel_to("2026-12-19T10:05:00Z");
    report(&cluster, 1, &server, match_id, seven_wins())
        .await
        .assert_ok()
        .assert_exact_json(
            json!({ "data": { "match_id": match_id.to_string(), "recorded": true } }),
        );

    let at: Timestamp = "2026-12-19T10:05:00Z".parse().unwrap();
    let completed = game_match(&cluster, match_id).await;
    assert_eq!(
        (completed.state, completed.ended_at),
        (MatchState::Completed, Some(at))
    );
    let [result] = results(&cluster).await.try_into().unwrap();
    assert_eq!(
        (result.match_id, result.organization_id),
        (match_id, completed.organization_id)
    );
    assert_eq!(result.server_id.to_string(), server.id);
    assert_eq!(
        serde_json::to_value(&result.placements.0).unwrap(),
        seven_wins()["placements"]
    );
    assert_eq!(
        result.scores.0,
        BTreeMap::from([("7".to_owned(), 30), ("9".to_owned(), 12)])
    );
    assert_eq!(result.stats, json!({ "kills": { "7": 4 } }));
    let freed = cluster.server(&server).await;
    assert_eq!(
        (freed.state, freed.matches),
        (ServerState::Ready, 0),
        "ready again by itself"
    );

    let [event] = dispatched::<MatchCompleted>(&fakes).try_into().unwrap();
    assert_eq!(event.game_match, completed);
    assert_eq!(event.result, result);
    assert!(dispatched::<MatchAbandoned>(&fakes).is_empty());

    // Its heartbeats no longer bring it.
    cluster
        .app()
        .post(format!("/game/servers/{}/heartbeat", server.id))
        .token(&server.token)
        .json(json!({}))
        .await
        .assert_exact_json(json!({ "data": { "state": "ready", "matches": [] } }));

    // Scores and stats may be left out.
    let bare = cluster.assign(&server, &["7"]).await;
    let body = json!({ "placements": [{ "player": "7", "place": 1 }] });
    report(&cluster, 0, &server, bare, body).await.assert_ok();
    let bare = cluster
        .on(0, async || {
            common::unscoped(
                MatchResult::query()
                    .filter(MatchResult::match_id.eq(bare))
                    .first(),
            )
            .await
            .unwrap()
            .unwrap()
        })
        .await;
    assert!(bare.scores.0.is_empty());
    assert_eq!(bare.stats, json!({}));
}

#[tokio::test]
async fn a_server_with_room_for_two_stays_allocated_until_its_last_match_ends() {
    let cluster = cluster(1).await;
    let server = ready_with_capacity(&cluster, 2).await;
    let first = cluster.assign(&server, &["7", "9"]).await;
    let second = cluster.assign(&server, &["7", "9"]).await;

    report(&cluster, 0, &server, first, seven_wins())
        .await
        .assert_ok();
    let one_left = cluster.server(&server).await;
    assert_eq!(
        (one_left.state, one_left.matches),
        (ServerState::Allocated, 1)
    );

    report(&cluster, 0, &server, second, seven_wins())
        .await
        .assert_ok();
    let none_left = cluster.server(&server).await;
    assert_eq!(
        (none_left.state, none_left.matches),
        (ServerState::Ready, 0)
    );
}

#[tokio::test]
async fn a_result_reported_twice_is_applied_once() {
    let cluster = cluster(2).await;
    let server = ready_with_capacity(&cluster, 2).await;
    let match_id = cluster.assign(&server, &["7", "9"]).await;
    cluster.assign(&server, &["12"]).await;
    let fakes = fakes(&cluster).await;
    report(&cluster, 0, &server, match_id, seven_wins())
        .await
        .assert_ok();

    // Again, as a retry would, and with another body: nothing changes.
    let nine_wins =
        json!({ "placements": [{ "player": "9", "place": 1 }, { "player": "7", "place": 2 }] });
    for (i, body) in [(1, seven_wins()), (0, nine_wins)] {
        report(&cluster, i, &server, match_id, body)
            .await
            .assert_ok()
            .assert_exact_json(
                json!({ "data": { "match_id": match_id.to_string(), "recorded": false } }),
            );
    }
    let [result] = results(&cluster).await.try_into().unwrap();
    assert_eq!(result.placements.0[0].player, "7", "the first's result");
    let server = cluster.server(&server).await;
    assert_eq!(
        (server.state, server.matches),
        (ServerState::Allocated, 1),
        "the slot freed once"
    );
    assert_eq!(dispatched::<MatchCompleted>(&fakes).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_result_reported_on_several_app_servers_at_once_is_applied_once() {
    let cluster = cluster(4).await;
    let server = ready_with_capacity(&cluster, 3).await;
    let match_id = cluster.assign(&server, &["7", "9"]).await;
    cluster.assign(&server, &["12"]).await;
    cluster.assign(&server, &["21"]).await;
    let fakes = fakes(&cluster).await;

    let answers = cluster
        .race(12, |i| {
            let (app, server) = (cluster.apps[i % 4].clone(), server.clone());
            Box::pin(async move {
                let response = app
                    .post(format!("/game/matches/{match_id}/result"))
                    .token(&server.token)
                    .json(seven_wins())
                    .await;
                response.assert_ok();
                response.json()["data"]["recorded"].as_bool().unwrap()
            })
        })
        .await;
    assert_eq!(
        answers.iter().filter(|recorded| **recorded).count(),
        1,
        "{answers:?}"
    );
    assert_eq!(results(&cluster).await.len(), 1);
    let server = cluster.server(&server).await;
    assert_eq!(
        (server.state, server.matches),
        (ServerState::Allocated, 2),
        "one slot freed"
    );
    assert_eq!(dispatched::<MatchCompleted>(&fakes).len(), 1);
}

#[tokio::test]
async fn an_abandoned_matchs_result_is_refused_and_writes_nothing() {
    let cluster = cluster(1).await;
    let server = cluster.ready("eu-ranked").await;
    let match_id = cluster.assign(&server, &["7", "9"]).await;
    cluster
        .app()
        .delete(format!("/game/servers/{}", server.id))
        .token(&server.token)
        .await
        .assert_ok();

    let fakes = fakes(&cluster).await;
    report(&cluster, 0, &server, match_id, seven_wins())
        .await
        .assert_status(409)
        .assert_exact_json(json!({
            "message": "That match has ended.",
            "error": "match_ended",
            "match_id": match_id.to_string(),
            "state": "abandoned",
        }));
    assert!(results(&cluster).await.is_empty(), "the result rolled back");
    assert_eq!(
        game_match(&cluster, match_id).await.state,
        MatchState::Abandoned
    );
    assert!(dispatched::<MatchCompleted>(&fakes).is_empty());
}

#[tokio::test]
async fn a_match_that_isnt_the_servers_is_unknown_to_it() {
    let cluster = cluster(1).await;
    let server = cluster.ready("eu-ranked").await;
    let other = cluster.ready("eu-ranked").await;
    let others = cluster.assign(&other, &["7", "9"]).await;
    for match_id in [
        others.to_string(),
        Ulid::new().to_string(),
        "not-a-match".to_owned(),
    ] {
        report(&cluster, 0, &server, &match_id, seven_wins())
            .await
            .assert_status(404)
            .assert_exact_json(json!({
                "message": "That match isn't on this server.",
                "error": "unknown_match",
                "match_id": match_id,
            }));
    }
    // Nor is another server's token good for it.
    cluster
        .app()
        .post(format!("/game/matches/{others}/result"))
        .token("wrong")
        .json(seven_wins())
        .await
        .assert_unauthorized();
    assert!(results(&cluster).await.is_empty());
    assert_eq!(
        game_match(&cluster, others).await.state,
        MatchState::Allocated
    );
}

#[tokio::test]
async fn a_result_that_cant_be_the_matchs_is_refused_before_anything_is_written() {
    let cluster = cluster(1).await;
    let server = cluster.ready("eu-ranked").await;
    let match_id = cluster.assign(&server, &["7", "9"]).await;
    let place = |player: &str, place: u32| json!({ "player": player, "place": place });
    let stats = |bytes: usize| json!({ "log": "x".repeat(bytes - r#"{"log":""}"#.len()) });
    for (body, reason) in [
        (
            json!({ "placements": [place("7", 1), place("9", 2), place("12", 3)] }),
            "A placement names a player who isn't in that match.",
        ),
        (
            json!({ "placements": [place("7", 1), place("9", 2), place("7", 3)] }),
            "A player is placed twice.",
        ),
        (
            json!({ "placements": [place("7", 0), place("9", 1)] }),
            "Places start at 1.",
        ),
        (
            json!({ "placements": [place("7", 1)] }),
            "Every player of the match needs a placement.",
        ),
        (
            json!({ "placements": [], "scores": { "7": 1 } }),
            "Every player of the match needs a placement.",
        ),
        (
            json!({ "placements": [place("7", 1), place("9", 2)], "scores": { "12": 5 } }),
            "A score names a player who isn't in that match.",
        ),
        (
            json!({ "placements": [place("7", 1), place("9", 2)], "stats": stats(16_385) }),
            "Those stats are too large.",
        ),
    ] {
        report(&cluster, 0, &server, match_id, body.clone())
            .await
            .assert_unprocessable()
            .assert_exact_json(json!({ "message": reason, "error": "invalid_game_server_input" }));
    }
    // A body of the wrong shape is laravel-rust's own 422, naming the field.
    for (body, field) in [
        (json!({ "scores": {} }), "placements"),
        (
            json!({ "placements": [{ "player": "7", "place": "first" }] }),
            "placements.0.place",
        ),
        (
            json!({ "placements": [{ "player": "", "place": 1 }] }),
            "placements.0.player",
        ),
        (
            json!({ "placements": [place("7", 1)], "scores": { "7": "a lot" } }),
            "scores.7",
        ),
    ] {
        let answer = report(&cluster, 0, &server, match_id, body).await;
        answer.assert_unprocessable();
        assert!(
            answer.json()["errors"][field].is_array(),
            "{}",
            answer.json()
        );
    }
    assert!(results(&cluster).await.is_empty());
    assert_eq!(
        game_match(&cluster, match_id).await.state,
        MatchState::Allocated
    );

    // Each limit itself is allowed, and players who tie share a place.
    let body = json!({
        "placements": [place("7", 1), place("9", 1)],
        "scores": { "9": -3 },
        "stats": stats(16_384),
    });
    report(&cluster, 0, &server, match_id, body)
        .await
        .assert_ok()
        .assert_json_path("data.recorded", true);
}

#[tokio::test]
async fn then_shutdown_takes_the_server_out_with_its_report_and_hands_its_other_match_back() {
    let cluster = cluster(2).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let server = ready_with_capacity(&cluster, 2).await;
    let reported = cluster.assign(&server, &["7", "9"]).await;
    let other = cluster.assign(&server, &["12"]).await;
    let fakes = fakes(&cluster).await;

    cluster.travel_to("2026-12-19T10:05:00Z");
    let mut last = seven_wins();
    last["then_shutdown"] = json!(true);
    report(&cluster, 1, &server, reported, last.clone())
        .await
        .assert_ok()
        .assert_json_path("data.recorded", true);

    let at: Timestamp = "2026-12-19T10:05:00Z".parse().unwrap();
    let gone = cluster.server(&server).await;
    assert_eq!(
        (gone.state, gone.matches, gone.ended_at),
        (ServerState::Shutdown, 0, Some(at))
    );
    assert_eq!(
        game_match(&cluster, reported).await.state,
        MatchState::Completed
    );
    let abandoned = game_match(&cluster, other).await;
    assert_eq!(
        (abandoned.state, abandoned.ended_at),
        (MatchState::Abandoned, Some(at))
    );
    let [completed] = dispatched::<MatchCompleted>(&fakes).try_into().unwrap();
    assert_eq!(completed.game_match.id, reported);
    let [handed_back] = dispatched::<MatchAbandoned>(&fakes).try_into().unwrap();
    assert_eq!(
        (handed_back.game_match, handed_back.reason),
        (abandoned, AbandonReason::ServerShutdown)
    );

    // A retry of the last report is still a success; the server is gone for the rest.
    report(&cluster, 0, &server, reported, last)
        .await
        .assert_ok()
        .assert_json_path("data.recorded", false);
    let body = json!({ "placements": [{ "player": "12", "place": 1 }] });
    report(&cluster, 0, &server, other, body)
        .await
        .assert_status(409);
    cluster
        .app()
        .post(format!("/game/servers/{}/heartbeat", server.id))
        .token(&server.token)
        .json(json!({}))
        .await
        .assert_status(410);
    let rows: u64 = cluster
        .on(0, async || {
            db::table("match_results")
                .filter(col("server_id").eq(gone.id))
                .count()
                .await
                .unwrap()
        })
        .await;
    assert_eq!(rows, 1);
    assert_eq!(dispatched::<MatchCompleted>(&fakes).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_holds_its_servers_row_from_the_start_so_an_allocation_skips_the_server() {
    if std::env::var("TEST_DATABASE_URL").is_err() {
        return; // SQLite has no row locks: one transaction writes at a time.
    }
    let cluster = cluster(3).await;
    let server = cluster.ready("eu-ranked").await;
    let match_id = cluster.assign(&server, &["7"]).await;
    let server_id: Ulid = server.id.parse().unwrap();

    // Another transaction writes the match's result and holds it, so the report waits on the
    // unique index, after taking what it takes first.
    let app = cluster.app().clone();
    let holder = tokio::spawn(async move {
        app.scope(async || {
            let held = db::transaction(async |_| {
                db::table("match_results")
                    .insert(values! {
                        match_id: match_id, server_id: server_id, placements: Json(Vec::<String>::new()),
                        scores: json!({}), stats: json!({}),
                    })
                    .await?;
                tokio::time::sleep(Duration::from_secs(2)).await;
                Err::<(), _>(laravel::Error::msg("rolled back"))
            });
            assert!(held.await.is_err());
        })
        .await;
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let app = cluster.apps[1].clone();
    let token = server.token.clone();
    let report = tokio::spawn(async move {
        app.post(format!("/game/matches/{match_id}/result"))
            .token(&token)
            .json(json!({ "placements": [{ "player": "7", "place": 1 }], "then_shutdown": true }))
            .await
            .json()
    });
    tokio::time::sleep(Duration::from_millis(500)).await;

    // An allocation's lock of the server, meanwhile: the report holds the row.
    let skipped = cluster
        .on(2, async || {
            db::transaction(async |_| {
                GameServer::query()
                    .filter(GameServer::id.eq(server_id))
                    .skip_locked()
                    .value(GameServer::id)
                    .await
            })
            .await
            .unwrap()
        })
        .await;
    assert_eq!(skipped, None, "the report holds the server's row");
    holder.await.unwrap();
    assert_eq!(report.await.unwrap()["data"]["recorded"], true);
    assert_eq!(cluster.server(&server).await.state, ServerState::Shutdown);
}
