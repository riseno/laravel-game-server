//! Heartbeats and deregistering: a server stays healthy while it beats, gets every match it has on
//! each beat, and leaves with its matches handed back.

mod common;

use common::{Cluster, cluster};
use laravel::event::{self, EventFake};
use laravel::str::Ulid;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use laravel_game_server::prelude::*;
use laravel_game_server_client::protocol::Registered;
use serde_json::json;

/// `POST /game/servers/{id}/heartbeat` on instance `i` with the server's token.
async fn heartbeat(cluster: &Cluster, i: usize, server: &Registered) -> TestResponse {
    cluster.apps[i]
        .post(format!("/game/servers/{}/heartbeat", server.id))
        .token(&server.token)
        .json(json!({}))
        .await
}

/// `DELETE /game/servers/{id}` on instance `i` with the server's token.
async fn deregister(cluster: &Cluster, i: usize, server: &Registered) -> TestResponse {
    cluster.apps[i]
        .delete(format!("/game/servers/{}", server.id))
        .token(&server.token)
        .await
}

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

/// A fake of every event on instance `i`.
async fn fake(cluster: &Cluster, i: usize) -> EventFake {
    cluster.on(i, async || event::fake()).await
}

#[tokio::test]
async fn a_heartbeat_keeps_a_server_healthy_and_brings_every_match_it_has_each_time() {
    let cluster = cluster(2).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let server = cluster.ready("eu-ranked").await;

    cluster.travel_to("2026-12-19T10:00:07Z");
    heartbeat(&cluster, 1, &server)
        .await
        .assert_ok()
        .assert_exact_json(json!({ "data": { "state": "ready", "matches": [] } }));
    let beaten = cluster.server(&server).await;
    let at: Timestamp = "2026-12-19T10:00:07Z".parse().unwrap();
    assert_eq!(beaten.last_heartbeat_at, at);
    assert_eq!(beaten.healthy_until, at + 15.seconds(), "5 s × 3 from now");
    assert_eq!(beaten.heartbeats, 2, "ready counted once");

    // Every match it has, oldest first, on every heartbeat, not only the new ones: a lost answer
    // loses nothing.
    let first = cluster.assign(&server, &["7", "9"]).await;
    cluster.travel_to("2026-12-19T10:00:08Z");
    let second = cluster.assign(&server, &["12"]).await;
    let both = json!({ "data": { "state": "allocated", "matches": [
        { "match_id": first.to_string(), "players": ["7", "9"], "teams": [], "session": {} },
        { "match_id": second.to_string(), "players": ["12"], "teams": [], "session": {} },
    ] } });
    for i in [0, 1, 0] {
        heartbeat(&cluster, i, &server)
            .await
            .assert_ok()
            .assert_exact_json(both.clone());
    }
    // Counted on a clock that stands still too, as MySQL counts only a row that changed.
    assert_eq!(cluster.server(&server).await.heartbeats, 5);

    // The us-quick fleet beats every 2 s and may miss 2.
    let quick = cluster.ready("us-quick").await;
    heartbeat(&cluster, 0, &quick).await.assert_ok();
    let at: Timestamp = "2026-12-19T10:00:08Z".parse().unwrap();
    assert_eq!(cluster.server(&quick).await.healthy_until, at + 4.seconds());
}

#[tokio::test]
async fn a_server_that_isnt_live_is_told_to_register_again_on_its_heartbeat() {
    let cluster = cluster(1).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let swept = cluster.ready("eu-ranked").await;
    let shut_down = cluster.ready("eu-ranked").await;
    deregister(&cluster, 0, &shut_down).await.assert_ok();
    cluster.travel_to("2026-12-19T10:00:16Z");
    cluster
        .on(0, async || laravel_game_server::testing::sweep().await)
        .await;

    for (server, state) in [(&swept, "unhealthy"), (&shut_down, "shutdown")] {
        heartbeat(&cluster, 0, server)
            .await
            .assert_status(410)
            .assert_exact_json(json!({
                "message": "This server is no longer registered: register it again.",
                "error": "server_gone",
                "state": state,
            }));
        assert_eq!(cluster.server(server).await.state.to_string(), state);
    }
}

#[tokio::test]
async fn a_servers_heartbeat_and_deregistration_take_its_own_token_and_no_other() {
    let cluster = cluster(1).await;
    let first = cluster.ready("eu-ranked").await;
    let second = cluster.ready("eu-ranked").await;
    let refused =
        json!({ "message": "That server token isn't valid.", "error": "unknown_server_token" });
    let path = format!("/game/servers/{}", first.id);
    cluster
        .app()
        .post(format!("{path}/heartbeat"))
        .token(&second.token)
        .json(json!({}))
        .await
        .assert_unauthorized()
        .assert_exact_json(refused.clone());
    cluster
        .app()
        .delete(&path)
        .token(&second.token)
        .await
        .assert_unauthorized()
        .assert_exact_json(refused.clone());
    cluster
        .app()
        .delete(&path)
        .await
        .assert_unauthorized()
        .assert_exact_json(refused);
    let untouched = cluster.server(&first).await;
    assert_eq!(
        (untouched.state, untouched.heartbeats),
        (ServerState::Ready, 1)
    );
}

#[tokio::test]
async fn deregistering_shuts_a_server_down_and_hands_its_matches_back() {
    let cluster = cluster(2).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let server = ready_with_capacity(&cluster, 3).await;
    let other = cluster.ready("eu-ranked").await;
    let first = cluster.assign(&server, &["7", "9"]).await;
    // A second on, so "oldest first" doesn't fall to the order of two ULIDs of one millisecond.
    cluster.travel_to("2026-12-19T10:00:01Z");
    let second = cluster.assign(&server, &["12"]).await;
    let stays = cluster.assign(&other, &["21"]).await;
    let events = fake(&cluster, 1).await;

    cluster.travel_to("2026-12-19T10:00:05Z");
    deregister(&cluster, 1, &server)
        .await
        .assert_ok()
        .assert_exact_json(json!({ "data": { "state": "shutdown", "matches": [] } }));
    let at: Timestamp = "2026-12-19T10:00:05Z".parse().unwrap();
    let gone = cluster.server(&server).await;
    assert_eq!(
        (gone.state, gone.matches, gone.ended_at),
        (ServerState::Shutdown, 0, Some(at))
    );
    for id in [first, second] {
        let abandoned = game_match(&cluster, id).await;
        assert_eq!(
            (abandoned.state, abandoned.ended_at),
            (MatchState::Abandoned, Some(at))
        );
    }
    assert_eq!(
        game_match(&cluster, stays).await.state,
        MatchState::Allocated,
        "another server's match stays"
    );
    let handed_back = events.dispatched::<MatchAbandoned>();
    let handed_back: Vec<(Ulid, AbandonReason, MatchState)> = handed_back
        .iter()
        .map(|event| (event.game_match.id, event.reason, event.game_match.state))
        .collect();
    assert_eq!(
        handed_back,
        [
            (first, AbandonReason::ServerShutdown, MatchState::Abandoned),
            (second, AbandonReason::ServerShutdown, MatchState::Abandoned)
        ],
        "one each, oldest first, after the commit"
    );
    assert_eq!(
        events.dispatched::<MatchAbandoned>()[0]
            .game_match
            .players
            .0,
        ["7", "9"]
    );

    // Final: once more, and its heartbeat, are a 410, and nothing more is handed back.
    deregister(&cluster, 1, &server)
        .await
        .assert_status(410)
        .assert_json_path("state", "shutdown");
    heartbeat(&cluster, 1, &server).await.assert_status(410);
    events.assert_dispatched_times::<MatchAbandoned>(2);
}
