//! The security review's findings (2026-12-20), each as the attack it was: these failed on
//! bd0fa1b, before the fixes.

mod common;

use common::{
    Cluster, application, capacity, cluster, cluster_of, cluster_with, dispatched, error, fleets,
    organization_flag, registration,
};
use laravel::db::{self, col, values};
use laravel::str::Ulid;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_game_server::prelude::*;
use laravel_game_server_client::protocol::{Data, Registered};
use serde_json::{Value, json};

async fn allocate(cluster: &Cluster, request: AllocationRequest) -> laravel::Result<Allocation> {
    cluster
        .on(0, async move || GameServers::allocate(request).await)
        .await
}

/// A server registered with `key` and `body` over HTTP, and ready unless it's `registering`.
async fn server_of(cluster: &Cluster, key: &str, body: Value, ready: bool) -> Registered {
    let response = cluster
        .app()
        .post("/game/servers")
        .token(key)
        .json(body)
        .await;
    response.assert_created();
    let server = serde_json::from_value::<Data<Registered>>(response.json())
        .unwrap()
        .data;
    if ready {
        cluster
            .app()
            .post(format!("/game/servers/{}/ready", server.id))
            .token(&server.token)
            .json(json!({}))
            .await
            .assert_ok();
    }
    server
}

/// Finding 1: a revoked key's servers kept taking matches, so a leaked key's server of capacity
/// 100 took every allocation of its region (fullest first) until it stopped beating.
#[tokio::test]
async fn a_revoked_keys_servers_drain_and_take_no_new_match() {
    let cluster = cluster(1).await;
    let mut leaked = cluster
        .on(0, async || FleetKey::issue("eu-ranked").await.unwrap())
        .await;
    let rogue = server_of(&cluster, &leaked.plain_text, capacity(100), true).await;
    let playing = cluster.assign(&rogue, &["7"]).await;
    let idle = server_of(&cluster, &leaked.plain_text, registration(), true).await;
    let loading = server_of(&cluster, &leaked.plain_text, registration(), false).await;
    let honest = cluster.ready("eu-ranked").await;
    let fakes = cluster.fakes().await;

    cluster
        .on(0, async || leaked.key.revoke().await.unwrap())
        .await;
    let allocation = allocate(&cluster, AllocationRequest::new("eu").players([9]))
        .await
        .unwrap();
    assert_eq!(
        allocation.server_id.to_string(),
        honest.id,
        "not the fuller rogue"
    );
    for (server, state) in [
        (&rogue, ServerState::Draining),
        (&idle, ServerState::Shutdown),
        (&loading, ServerState::Shutdown),
    ] {
        assert_eq!(cluster.server(server).await.state, state);
    }
    assert!(leaked.key.revoked_at.is_some());

    // A draining server keeps its match to the end, then it's out.
    cluster
        .heartbeat(0, &rogue)
        .await
        .assert_ok()
        .assert_json_path("data.state", "draining")
        .assert_json_path("data.matches.0.match_id", playing.to_string());
    cluster
        .app()
        .post(format!("/game/matches/{playing}/result"))
        .token(&rogue.token)
        .json(json!({ "placements": [{ "player": "7", "place": 1 }] }))
        .await
        .assert_ok();
    let ended = cluster.server(&rogue).await;
    assert_eq!((ended.state, ended.matches), (ServerState::Shutdown, 0));
    cluster
        .heartbeat(0, &rogue)
        .await
        .assert_status(410)
        .assert_json_path("state", "shutdown");
    assert_eq!(dispatched::<MatchCompleted>(&fakes).len(), 1);
    assert!(dispatched::<MatchAbandoned>(&fakes).is_empty());

    // A second revoke drains nothing more; `now` takes the rest out at once.
    let again = cluster
        .on(0, async || leaked.key.revoke().await.unwrap())
        .await;
    assert_eq!(
        (again.shut_down, again.draining, again.abandoned),
        (0, 0, 0)
    );
    let mut other = cluster
        .on(0, async || FleetKey::issue("eu-ranked").await.unwrap())
        .await;
    let busy = server_of(&cluster, &other.plain_text, capacity(2), true).await;
    let abandoned = cluster.assign(&busy, &["4"]).await;
    let revoked = cluster
        .on(0, async || other.key.revoke().now().await.unwrap())
        .await;
    assert_eq!(
        (revoked.shut_down, revoked.draining, revoked.abandoned),
        (1, 0, 1)
    );
    assert_eq!(cluster.server(&busy).await.state, ServerState::Shutdown);
    let [handed_back] = dispatched::<MatchAbandoned>(&fakes).try_into().unwrap();
    assert_eq!(
        (handed_back.game_match.id, handed_back.reason),
        (abandoned, AbandonReason::ServerShutdown)
    );

    // From the console.
    let third = cluster.fleet_key("eu-ranked").await;
    let third_server = server_of(&cluster, &third, capacity(2), true).await;
    cluster.assign(&third_server, &["5"]).await;
    let (id, _) = third.split_once('|').unwrap();
    cluster
        .app()
        .command(&format!(
            "game-server:fleet-key eu-ranked --revoke {id} --now{}",
            organization_flag()
        ))
        .await
        .assert_successful()
        .assert_error_output_contains(&format!(
            "Fleet key {id} for eu-ranked is revoked: 1 of its servers shut down, and 1 of their matches were abandoned."
        ));
}

/// Finding 3: registrations were counted per client IP before the key was checked, so requests
/// with no key through the app's load balancer or a NAT address spent every server's minute.
#[tokio::test]
async fn requests_without_a_fleet_key_dont_spend_the_minute_of_servers_behind_one_address() {
    let cluster = cluster_with(1, |url, _| {
        application(url)
            .with_env("GAME_SERVER_REGISTRATIONS_PER_MINUTE", "5")
            .with_providers(|providers| {
                providers.add(fleets());
            })
    })
    .await;
    let key = cluster.fleet_key("eu-ranked").await;
    let (id, _) = key.split_once('|').unwrap();
    // The load balancer's address, as every request has it without trusted proxies.
    for guess in [format!("{id}|guess"), "guess".to_owned()] {
        for _ in 0..5 {
            cluster
                .app()
                .post("/game/servers")
                .with_ip([10, 0, 0, 2])
                .token(&guess)
                .json(registration())
                .await
                .assert_unauthorized();
        }
    }
    cluster
        .app()
        .post("/game/servers")
        .with_ip([10, 0, 0, 2])
        .token(&key)
        .json(registration())
        .await
        .assert_created();
}

/// Finding 6: laravel's input middleware trims a result's strings, so a match with a player
/// whose id has a space at either end could never be reported, and its slot stayed taken until
/// its server ended.
#[tokio::test]
async fn a_player_id_with_a_space_at_either_end_is_refused_so_every_match_can_be_reported() {
    let cluster = cluster(1).await;
    cluster.ready("eu-ranked").await;
    for player in ["bob ", " bob", "bob\u{3000}", "\u{2003}"] {
        let refused = allocate(
            &cluster,
            AllocationRequest::new("eu").players([player, "ann"]),
        )
        .await
        .unwrap_err();
        let refused = error(&refused);
        assert_eq!(
            refused.message(),
            "That player's id isn't valid.",
            "{player:?}"
        );
        assert!(
            refused.to_string().contains("no space at either end"),
            "{refused}"
        );
    }
    assert!(
        allocate(
            &cluster,
            AllocationRequest::new("eu").players(["bob jones"])
        )
        .await
        .is_ok(),
        "a space inside is an id's own"
    );
}

/// Finding 4: a retry with another caller's allocation key got that caller's match with fresh
/// join tokens for its players, whatever the retry's players.
#[tokio::test]
async fn an_allocation_key_gets_no_join_token_to_other_players() {
    let cluster = cluster(1).await;
    cluster.ready("eu-ranked").await;
    let keyed = |players: &[&str]| {
        AllocationRequest::new("eu")
            .allocation_key("party-7")
            .players(players)
    };
    let first = allocate(&cluster, keyed(&["ann", "bob"])).await.unwrap();
    for players in [&["mallory"][..], &["ann"], &["ann", "bob", "mallory"]] {
        let refused = allocate(&cluster, keyed(players)).await.unwrap_err();
        assert_eq!(
            error(&refused),
            Error::AllocationKeyUsed {
                allocation_key: "party-7".into(),
                match_id: first.match_id.to_string(),
                state: MatchState::Allocated,
            },
            "{players:?}"
        );
    }
    let again = allocate(&cluster, keyed(&["bob", "ann"])).await.unwrap();
    assert_eq!(again.match_id, first.match_id, "a retry with its players");
}

/// Finding 5: a server of a fleet without a label could set it itself, and take the matches that
/// asked for another fleet's label.
#[tokio::test]
async fn a_server_cant_set_a_label_another_fleet_sets() {
    let provider = GameServerServiceProvider::new()
        .fleet(
            Fleet::define("eu-ranked")
                .region("eu")
                .label("mode", "ranked"),
        )
        .fleet(Fleet::define("eu-community").region("eu"));
    let cluster = cluster_of(1, provider).await;
    let key = cluster.fleet_key("eu-community").await;
    cluster
        .app()
        .post("/game/servers")
        .token(&key)
        .json(json!({ "address": "198.51.100.66", "ports": { "game": 6666 }, "labels": { "mode": "ranked" } }))
        .await
        .assert_unprocessable()
        .assert_json_path("error", "invalid_game_server_input");
    cluster
        .ready_with(
            "eu-community",
            json!({ "address": "198.51.100.66", "ports": { "game": 6666 }, "labels": { "map": "dust" } }),
        )
        .await;
    let refused = allocate(
        &cluster,
        AllocationRequest::new("eu")
            .label("mode", "ranked")
            .players([7]),
    )
    .await
    .unwrap_err();
    assert!(refused.is_no_server_ready(), "{refused}");
}

/// The outbox's rows of `ids`, as a publisher that died after claiming them leaves them: taken
/// for a lease, not published.
async fn claimed_by_a_dead_publisher(cluster: &Cluster, ids: Vec<Ulid>) {
    cluster
        .on(0, async || {
            let now = laravel::now().timestamp();
            db::table("game_server_outbox")
                .filter(col("match_id").is_in(ids))
                .update(values! { published_at: None::<laravel::time::Timestamp>, locked_until: now + 60.seconds() })
                .await
                .unwrap();
        })
        .await;
}

/// Finding 7: `MatchCompleted` and `MatchAbandoned` were dispatched after the commit, so a crash
/// between the two lost them for good, and a retried report got `recorded: false`.
#[tokio::test]
async fn an_event_whose_publisher_died_goes_out_again_with_its_matchs_id() {
    let cluster = cluster(2).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let server = cluster.ready("eu-ranked").await;
    let match_id = cluster.assign(&server, &["7"]).await;
    cluster
        .app()
        .post(format!("/game/matches/{match_id}/result"))
        .token(&server.token)
        .json(json!({ "placements": [{ "player": "7", "place": 1 }] }))
        .await
        .assert_ok();
    claimed_by_a_dead_publisher(&cluster, vec![match_id]).await;
    let fakes = cluster.fakes().await;

    cluster.apps[1].tick("game-server:outbox").await.unwrap();
    assert!(dispatched::<MatchCompleted>(&fakes).is_empty(), "its lease");
    cluster.travel_to("2026-12-19T10:01:01Z");
    cluster.apps[1].tick("game-server:outbox").await.unwrap();
    cluster.apps[0].tick("game-server:outbox").await.unwrap();
    let [again] = dispatched::<MatchCompleted>(&fakes).try_into().unwrap();
    assert_eq!(
        again.game_match.id, match_id,
        "the same id, to drop a repeat"
    );
    assert_eq!(again.result.placements[0].player, "7");
}

/// The outbox on every app server at once sends each event once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_outbox_on_several_app_servers_at_once_sends_each_event_once() {
    let cluster = cluster(4).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let mut ids = Vec::new();
    for _ in 0..8 {
        let server = cluster.ready("eu-ranked").await;
        let match_id = cluster.assign(&server, &["7"]).await;
        cluster
            .app()
            .delete(format!("/game/servers/{}", server.id))
            .token(&server.token)
            .await
            .assert_ok();
        ids.push(match_id);
    }
    claimed_by_a_dead_publisher(&cluster, ids.clone()).await;
    cluster.travel_to("2026-12-19T10:01:01Z");
    let fakes = cluster.fakes().await;

    let ticks: Vec<_> = (0..8)
        .map(|i| {
            let app = cluster.apps[i % 4].clone();
            tokio::spawn(async move { app.tick("game-server:outbox").await.unwrap() })
        })
        .collect();
    for tick in ticks {
        tick.await.unwrap();
    }
    let mut sent: Vec<Ulid> = dispatched::<MatchAbandoned>(&fakes)
        .iter()
        .map(|event| event.game_match.id)
        .collect();
    sent.sort();
    ids.sort();
    assert_eq!(sent, ids);
}

#[cfg(feature = "organization")]
mod organizations {
    use super::*;
    use crate::common::organization;

    /// Finding 2: with the `organization` feature, a key issued outside an organization was
    /// organization 0's, and its servers took every allocation made outside one, such as a
    /// matchmaking job's that lost its organization, with the players' join tokens.
    #[tokio::test]
    async fn nothing_is_issued_or_allocated_outside_an_organization() {
        let cluster = cluster(1).await;
        cluster
            .app()
            .command("game-server:fleet-key eu-ranked")
            .await
            .assert_failed();
        cluster.ready("eu-ranked").await;
        let outside = cluster
            .app()
            .scope(async || {
                (
                    FleetKey::issue("eu-ranked").await.unwrap_err(),
                    GameServers::allocate(AllocationRequest::new("eu").players([7]))
                        .await
                        .unwrap_err(),
                )
            })
            .await;
        for refused in [outside.0, outside.1] {
            assert_eq!(refused.status(), 500);
            assert_eq!(error(&refused).code(), "game_server_misconfigured");
            assert!(
                refused
                    .to_string()
                    .contains("ran with no organization current"),
                "{refused}"
            );
        }
        // Another organization's allocation doesn't see the tests' servers either.
        let refused = cluster
            .on(0, async || {
                organization(1, "Bow")
                    .execute(|| GameServers::allocate(AllocationRequest::new("eu").players([7])))
                    .await
                    .unwrap_err()
            })
            .await;
        assert!(refused.is_no_server_ready(), "{refused}");
    }
}
