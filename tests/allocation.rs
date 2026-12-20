//! `GameServers::allocate` and `testing::ready_server`: a match on a ready server, its join
//! tokens, the allocation key, and every slot given once on several app servers at once.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{
    Cluster, ORGANIZATION, application, capacity, cluster, cluster_with, error, fleets,
    in_organization, unscoped,
};
use laravel::db::{self, col, values};
use laravel::str::Ulid;
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use laravel_game_server::prelude::*;
use laravel_game_server::{Team, testing};
use laravel_game_server_client::protocol::Registered;
use laravel_game_server_client::{Error as ClientError, Join, JoinToken};
use serde_json::json;

/// `request`, allocated on instance 0.
async fn allocate(cluster: &Cluster, request: AllocationRequest) -> laravel::Result<Allocation> {
    cluster.on(0, async move || request.await).await
}

/// The crate's error of a refused allocation of `request`.
async fn refused(cluster: &Cluster, request: AllocationRequest) -> Error {
    error(&allocate(cluster, request).await.unwrap_err())
}

fn id(registered: &Registered) -> Ulid {
    registered.id.parse().unwrap()
}

fn at(time: &str) -> Timestamp {
    time.parse().unwrap()
}

/// `time` on a match server's clock.
fn clock(time: Timestamp) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(u64::try_from(time.as_second()).unwrap())
}

async fn matches(cluster: &Cluster) -> u64 {
    cluster
        .on(0, async || db::table("game_matches").count().await.unwrap())
        .await
}

/// Set `match_id`'s state, as a result or the sweeper would.
async fn end(cluster: &Cluster, match_id: Ulid, state: MatchState) {
    cluster
        .on(0, async || {
            db::table("game_matches")
                .filter(col("id").eq(match_id))
                .update(values! { state: state })
                .await
                .unwrap();
        })
        .await;
}

#[tokio::test]
async fn a_match_goes_to_a_ready_server_with_each_players_join_token_signed_with_its_secret() {
    let cluster = cluster_with(1, |url, _| {
        application(url)
            .with_env("GAME_SERVER_JOIN_TOKEN_TTL_SECONDS", "60")
            .with_providers(|providers| {
                providers.add(fleets());
            })
    })
    .await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let registered = cluster.ready("eu-ranked").await;
    let other = cluster.register("eu-casual").await;

    let request = AllocationRequest::new("eu")
        .team("red", [7])
        .team("blue", [9])
        .players([7, 11])
        .session(json!({ "map": "dust" }));
    let allocation = allocate(&cluster, request).await.unwrap();
    let now = at("2026-12-19T10:00:00Z");
    assert_eq!(allocation.server_id, id(&registered));
    assert_eq!(
        (allocation.fleet.as_str(), allocation.region.as_str()),
        ("eu-ranked", "eu")
    );
    assert_eq!(allocation.address, "203.0.113.7");
    assert_eq!(
        allocation.ports,
        BTreeMap::from([("game".to_owned(), 7777)])
    );
    assert_eq!(
        allocation.join_tokens_expire_at,
        now + 60.seconds(),
        "GAME_SERVER_JOIN_TOKEN_TTL_SECONDS"
    );

    // One token a player, which the server checks with its own secret and no other.
    let players: Vec<&str> = allocation.join_tokens.keys().map(String::as_str).collect();
    assert_eq!(players, ["11", "7", "9"]);
    for (player, token) in &allocation.join_tokens {
        let join = JoinToken::verify(&registered.signing_secret, token, clock(now)).unwrap();
        assert_eq!(
            join,
            Join {
                match_id: allocation.match_id.to_string(),
                player: player.clone(),
                expires_at: u64::try_from((now + 60.seconds()).as_second()).unwrap(),
            }
        );
        assert!(matches!(
            JoinToken::verify(&other.signing_secret, token, clock(now)),
            Err(ClientError::InvalidJoinToken)
        ));
        assert!(matches!(
            JoinToken::verify(&registered.signing_secret, token, clock(now + 60.seconds())),
            Err(ClientError::JoinTokenExpired { .. })
        ));
    }
    let debug = format!("{allocation:?}");
    assert!(
        allocation
            .join_tokens
            .values()
            .all(|token| !debug.contains(token)),
        "Debug hides the tokens: {debug}"
    );

    let row = cluster.game_match(allocation.match_id).await;
    assert_eq!(row.state, MatchState::Allocated);
    assert_eq!(row.server_id, id(&registered));
    assert_eq!(
        (row.fleet.as_str(), row.region.as_str()),
        ("eu-ranked", "eu")
    );
    assert_eq!(row.players.0, ["7", "9", "11"], "in the order given");
    assert_eq!(
        row.teams.0,
        [
            Team {
                name: "red".into(),
                players: vec!["7".into()]
            },
            Team {
                name: "blue".into(),
                players: vec!["9".into()]
            },
        ]
    );
    assert_eq!(row.session, json!({ "map": "dust" }));
    assert_eq!(
        (row.organization_id, row.allocation_key, row.allocated_at),
        (ORGANIZATION, None, now)
    );
    let server = cluster.server(&registered).await;
    assert_eq!((server.state, server.matches), (ServerState::Allocated, 1));

    // The server gets it with its next answer.
    cluster
        .app()
        .post(format!("/game/servers/{}/ready", registered.id))
        .token(&registered.token)
        .json(json!({}))
        .await
        .assert_ok()
        .assert_exact_json(json!({ "data": { "state": "allocated", "matches": [{
            "match_id": allocation.match_id.to_string(),
            "players": ["7", "9", "11"],
            "teams": [{ "name": "red", "players": ["7"] }, { "name": "blue", "players": ["9"] }],
            "session": { "map": "dust" },
        }] } }));
}

#[tokio::test]
async fn each_player_gets_their_own_seat_and_a_live_match_signs_a_fresh_one() {
    let cluster = cluster_with(1, |url, _| {
        application(url)
            .with_env("GAME_SERVER_JOIN_TOKEN_TTL_SECONDS", "60")
            .with_providers(|providers| {
                providers.add(fleets());
            })
    })
    .await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let registered = cluster.ready("eu-ranked").await;
    let allocation = allocate(&cluster, GameServers::allocate("eu").players([7, 9]))
        .await
        .unwrap();

    // `Json(allocation)` gives a caller no one's join token.
    let json = serde_json::to_value(&allocation).unwrap();
    assert_eq!(json["match_id"], allocation.match_id.to_string());
    assert_eq!(json["address"], "203.0.113.7");
    assert!(json.get("join_tokens").is_none(), "{json}");

    let seat = allocation.seat(7).unwrap();
    assert_eq!(seat.token, allocation.join_tokens["7"]);
    assert_eq!(
        serde_json::to_value(&seat).unwrap(),
        json!({
            "match_id": allocation.match_id.to_string(),
            "player": "7",
            "address": "203.0.113.7",
            "ports": { "game": 7777 },
            "token": allocation.join_tokens["7"],
            "expires_at": "2026-12-19T10:01:00Z",
        })
    );
    assert!(allocation.seat("11").is_none(), "not in the match");
    let debug = format!("{seat:?} {allocation:?}");
    assert!(!debug.contains(&seat.token), "{debug}");
    assert!(
        debug.contains(&format!("match_id: {}", allocation.match_id)),
        "ULIDs as text: {debug}"
    );

    // Later, while the match goes on, a seat with a token signed then.
    cluster.travel_to("2026-12-19T10:05:00Z");
    let game_match = cluster.game_match(allocation.match_id).await;
    let fresh = cluster
        .on(0, async || game_match.seat("9").await.unwrap())
        .await;
    let now = at("2026-12-19T10:05:00Z");
    assert_eq!(
        (fresh.player.as_str(), fresh.expires_at),
        ("9", now + 60.seconds())
    );
    assert_eq!(fresh.ports["game"], 7777);
    let join = JoinToken::verify(&registered.signing_secret, &fresh.token, clock(now)).unwrap();
    assert_eq!(
        (join.match_id, join.player),
        (allocation.match_id.to_string(), "9".to_owned())
    );

    let stranger = cluster
        .on(0, async || game_match.seat(11).await.unwrap_err())
        .await;
    // A seat route that passes the signed-in user answers a stranger to the match with a 403.
    assert!(stranger.is_not_in_match(), "{stranger}");
    assert_eq!(stranger.status(), 403);
    assert_eq!(
        error(&stranger),
        Error::NotInMatch {
            match_id: allocation.match_id.to_string(),
            player: "11".into()
        }
    );
    assert_eq!(
        error(&stranger).message(),
        "You're not a player in that match."
    );
    assert!(
        stranger
            .to_string()
            .contains("give one of game_match.players"),
        "{stranger}"
    );
    end(&cluster, allocation.match_id, MatchState::Completed).await;
    let ended = cluster.game_match(allocation.match_id).await;
    let refused = cluster
        .on(0, async || ended.seat(7).await.unwrap_err())
        .await;
    assert!(refused.is_match_ended(), "{refused}");
}

#[tokio::test]
async fn a_player_given_twice_plays_once_and_on_one_team() {
    let cluster = cluster(1).await;
    cluster.ready("eu-ranked").await;
    let request = AllocationRequest::new("eu")
        .players([7, 9])
        .team("red", [9, 7, 9])
        .team("blue", [11])
        .players([11, 12, 7]);
    let allocation = allocate(&cluster, request).await.unwrap();
    let row = cluster.game_match(allocation.match_id).await;
    assert_eq!(row.players.0, ["7", "9", "11", "12"]);
    assert_eq!(row.teams.0[0].players, ["9", "7"]);
    assert_eq!(row.teams.0[1].players, ["11"]);
    assert_eq!(allocation.join_tokens.len(), 4);
}

#[tokio::test]
async fn the_fullest_server_gets_the_match_then_the_oldest() {
    let cluster = cluster(1).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let oldest = cluster.ready_with("eu-ranked", capacity(2)).await;
    cluster.travel_to("2026-12-19T10:00:01Z");
    let casual = cluster.ready_with("eu-casual", capacity(2)).await;
    cluster.travel_to("2026-12-19T10:00:02Z");
    let newest = cluster.ready_with("eu-ranked", capacity(1)).await;
    cluster.travel_to("2026-12-19T10:00:03Z");

    let first = allocate(
        &cluster,
        AllocationRequest::new("eu").fleet("eu-casual").players([1]),
    )
    .await
    .unwrap();
    assert_eq!(first.server_id, id(&casual));
    let mut got = Vec::new();
    for player in 2..=5 {
        let allocation = allocate(&cluster, AllocationRequest::new("eu").players([player]))
            .await
            .unwrap();
        got.push(allocation.server_id);
    }
    assert_eq!(
        got,
        [id(&casual), id(&oldest), id(&oldest), id(&newest)],
        "the one with a match first, though it's newer; then the oldest of the empty ones"
    );
    for (registered, capacity) in [(&oldest, 2), (&casual, 2), (&newest, 1)] {
        let server = cluster.server(registered).await;
        assert_eq!(
            (server.state, server.matches),
            (ServerState::Allocated, capacity)
        );
    }
    assert_eq!(
        refused(&cluster, AllocationRequest::new("eu").players([6])).await,
        Error::NoServerReady {
            region: "eu".into(),
            fleet: None,
            labels: BTreeMap::new()
        }
    );
}

#[tokio::test]
async fn only_a_server_of_the_region_fleet_and_labels_asked_for_gets_the_match() {
    let cluster = cluster(1).await;
    let ranked = cluster.ready_with("eu-ranked", capacity(10)).await;
    let casual = cluster.ready_with(
        "eu-casual",
        json!({ "address": "203.0.113.8", "ports": { "game": 7777 }, "capacity": 10, "labels": { "version": "1.4.2" } }),
    )
    .await;
    let quick = cluster.ready_with("us-quick", capacity(10)).await;
    let server_of = async |request: AllocationRequest| {
        allocate(&cluster, request.players([7]))
            .await
            .map(|a| a.server_id)
    };

    let eu = || AllocationRequest::new("eu");
    assert_eq!(
        server_of(eu().label("mode", "casual")).await.unwrap(),
        id(&casual),
        "the fleet's label"
    );
    assert_eq!(
        server_of(eu().label("version", "1.4.2")).await.unwrap(),
        id(&casual),
        "the server's own"
    );
    assert_eq!(
        server_of(eu().label("mode", "casual").label("version", "1.4.2"))
            .await
            .unwrap(),
        id(&casual),
        "both"
    );
    assert_eq!(
        server_of(eu().fleet("eu-ranked")).await.unwrap(),
        id(&ranked)
    );
    assert_eq!(
        server_of(eu().label("mode", "ranked")).await.unwrap(),
        id(&ranked)
    );
    assert_eq!(
        server_of(AllocationRequest::new("us-east")).await.unwrap(),
        id(&quick)
    );
    for request in [
        eu().label("mode", "ranked").label("version", "1.4.2"),
        eu().label("version", "1.4.3"),
        eu().fleet("eu-ranked").label("mode", "casual"),
        AllocationRequest::new("us-east").label("mode", "ranked"),
        AllocationRequest::new("ap"),
    ] {
        let unready = server_of(request.clone()).await.unwrap_err();
        assert!(unready.is_no_server_ready(), "{request:?}: {unready}");
    }
    let none = refused(
        &cluster,
        eu().fleet("eu-ranked").label("mode", "casual").players([7]),
    )
    .await;
    assert_eq!(
        none,
        Error::NoServerReady {
            region: "eu".into(),
            fleet: Some("eu-ranked".into()),
            labels: BTreeMap::from([("mode".to_owned(), "casual".to_owned())]),
        }
    );
}

#[tokio::test]
async fn a_server_that_cant_take_a_match_is_skipped_and_nothing_is_written() {
    let cluster = cluster(1).await;
    let ranked = || AllocationRequest::new("eu").players([7]);
    let unready = async || {
        let before = matches(&cluster).await;
        let refused = allocate(&cluster, ranked()).await.unwrap_err();
        assert!(refused.is_no_server_ready(), "{refused}");
        assert_eq!(matches(&cluster).await, before, "nothing written");
    };

    cluster.travel_to("2026-12-19T10:00:00Z");
    cluster.register("eu-ranked").await;
    unready().await;

    // Healthy until 10:00:15, its last heartbeat and 5 s × 3, and not at 10:00:15.
    let quiet = cluster.ready("eu-ranked").await;
    cluster.travel_to("2026-12-19T10:00:15Z");
    unready().await;

    let full = cluster.ready("eu-ranked").await;
    cluster.assign(&full, &["1"]).await;
    for state in [ServerState::Shutdown, ServerState::Unhealthy] {
        let gone = cluster.ready("eu-ranked").await;
        cluster
            .on(0, async || {
                db::table("game_servers")
                    .filter(col("id").eq(id(&gone)))
                    .update(values! { state: state })
                    .await
                    .unwrap();
            })
            .await;
    }
    unready().await;
    assert_eq!(cluster.server(&full).await.matches, 1);

    cluster.travel_to("2026-12-19T10:00:14Z");
    let allocation = allocate(&cluster, ranked()).await.unwrap();
    assert_eq!(allocation.server_id, id(&quiet), "healthy a second before");
}

#[tokio::test]
async fn a_retry_with_the_allocation_key_gets_the_same_match_with_fresh_tokens() {
    let cluster = cluster(1).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let first_server = cluster.ready("eu-ranked").await;
    cluster.travel_to("2026-12-19T10:00:01Z");
    let second_server = cluster.ready("eu-ranked").await;
    let keyed = |players: &[u64]| {
        AllocationRequest::new("eu")
            .allocation_key("ticket-81")
            .players(players)
    };

    let first = allocate(&cluster, keyed(&[7, 9])).await.unwrap();
    cluster.travel_to("2026-12-19T10:00:10Z");
    let again = allocate(&cluster, keyed(&[9, 7])).await.unwrap();
    assert_eq!(
        (again.match_id, again.server_id),
        (first.match_id, first.server_id)
    );
    assert_eq!(
        again.join_tokens.keys().collect::<Vec<_>>(),
        ["7", "9"],
        "the match's players, given in any order"
    );
    assert_eq!(
        again.join_tokens_expire_at,
        at("2026-12-19T10:00:10Z") + 300.seconds()
    );
    assert_ne!(again.join_tokens["7"], first.join_tokens["7"], "fresh");
    let join = JoinToken::verify(
        &first_server.signing_secret,
        &again.join_tokens["7"],
        clock(at("2026-12-19T10:00:10Z")),
    )
    .unwrap();
    assert_eq!(join.match_id, first.match_id.to_string());
    assert_eq!(matches(&cluster).await, 1);
    assert_eq!(cluster.server(&first_server).await.matches, 1, "one slot");
    assert_eq!(cluster.server(&second_server).await.matches, 0);
    assert_eq!(
        cluster
            .game_match(first.match_id)
            .await
            .allocation_key
            .as_deref(),
        Some("ticket-81")
    );

    // Another key is another match.
    let other = allocate(
        &cluster,
        AllocationRequest::new("eu")
            .allocation_key("ticket-82")
            .players([1]),
    )
    .await
    .unwrap();
    assert_eq!(other.server_id, id(&second_server));

    // Once the match ended, the key is spent.
    for state in [MatchState::Completed, MatchState::Abandoned] {
        end(&cluster, first.match_id, state).await;
        let spent = refused(&cluster, keyed(&[7, 9])).await;
        assert_eq!(
            spent,
            Error::AllocationKeyUsed {
                allocation_key: "ticket-81".into(),
                match_id: first.match_id.to_string(),
                state,
            }
        );
        assert_eq!(spent.code(), "allocation_key_used");
    }
    assert_eq!(matches(&cluster).await, 2);
}

// MySQL's default collation ignores case: the columns of names and keys are binary there.
#[tokio::test]
async fn keys_and_labels_that_differ_in_case_are_different() {
    let cluster = cluster(1).await;
    cluster.ready("eu-ranked").await;
    cluster.ready("eu-ranked").await;
    let keyed = |key: &str| {
        AllocationRequest::new("eu")
            .allocation_key(key)
            .players([7])
    };

    let lower = allocate(&cluster, keyed("bob")).await.unwrap();
    let upper = allocate(&cluster, keyed("Bob")).await.unwrap();
    assert_ne!(lower.match_id, upper.match_id);
    assert_eq!(matches(&cluster).await, 2);
    assert_eq!(
        allocate(&cluster, keyed("bob")).await.unwrap().match_id,
        lower.match_id,
        "the same key still finds its match"
    );

    for label in ["Ranked", "RANKED"] {
        let unready = refused(
            &cluster,
            AllocationRequest::new("eu")
                .label("mode", label)
                .players([9]),
        )
        .await;
        assert!(
            matches!(unready, Error::NoServerReady { .. }),
            "{label}: {unready}"
        );
    }
}

#[tokio::test]
async fn a_full_fleet_is_an_expected_answer_that_isnt_reported() {
    async fn play() -> laravel::Result<Json<Allocation>> {
        let request = AllocationRequest::new("eu").players(["7"]);
        let allocation = in_organization(async || request.await).await?;
        Ok(Json(allocation))
    }
    async fn misconfigured() -> laravel::Result<()> {
        Err(Error::Config {
            setting: "GAME_SERVER_PATH".into(),
            message: "is wrong".into(),
        }
        .into())
    }
    let cluster = cluster_with(1, |url, _| {
        application(url)
            .with_providers(|providers| {
                providers.add(fleets());
            })
            .with_routing(|routing, _| {
                routing.routes(|route| {
                    route.get("/play", play);
                    route.get("/misconfigured", misconfigured);
                });
            })
    })
    .await;

    // A handler that answers it with `?`, as an app's would: a 503 to come back in a second,
    // with nothing in the error log or the reporters.
    cluster
        .app()
        .get("/play")
        .header("accept", "application/json")
        .await
        .assert_status(503)
        .assert_header("retry-after", "1")
        .assert_exact_json(json!({
            "message": "No game server is free right now: try again in a moment.",
            "error": "no_server_ready",
            "region": "eu",
            "fleet": null,
            "labels": {},
        }))
        .assert_nothing_reported();
    let error = allocate(&cluster, AllocationRequest::new("eu").players(["7"]))
        .await
        .unwrap_err();
    assert!(error.is_no_server_ready());
    assert!(matches!(
        Error::from_laravel(&error),
        Some(Error::NoServerReady { .. })
    ));

    // A setting that's wrong is still a failure.
    cluster
        .app()
        .get("/misconfigured")
        .await
        .assert_status(500)
        .assert_reported::<Error>();
}

#[tokio::test]
async fn a_key_whose_allocation_found_no_server_is_free_for_the_next() {
    let cluster = cluster(1).await;
    let keyed = || {
        AllocationRequest::new("eu")
            .allocation_key("ticket-81")
            .players([7])
    };
    assert_eq!(refused(&cluster, keyed()).await.code(), "no_server_ready");
    assert_eq!(matches(&cluster).await, 0, "rolled back");
    let registered = cluster.ready("eu-ranked").await;
    let allocation = allocate(&cluster, keyed()).await.unwrap();
    assert_eq!(allocation.server_id, id(&registered));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_allocations_at_once_with_one_key_make_one_match() {
    let cluster = cluster(3).await;
    let servers = [
        cluster.ready("eu-ranked").await,
        cluster.ready("eu-ranked").await,
    ];
    let allocations = cluster
        .race(6, |_| {
            Box::pin(async move {
                let request = AllocationRequest::new("eu")
                    .allocation_key("ticket-81")
                    .players([7, 9]);
                request.await.unwrap()
            })
        })
        .await;
    let ids: BTreeSet<Ulid> = allocations.iter().map(|a| a.match_id).collect();
    assert_eq!(ids.len(), 1, "{allocations:?}");
    assert_eq!(matches(&cluster).await, 1);
    let mut taken = 0;
    for server in &servers {
        taken += cluster.server(server).await.matches;
    }
    assert_eq!(taken, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_allocations_at_once_on_several_app_servers_give_each_slot_once() {
    let cluster = cluster(4).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let mut servers = Vec::new();
    for slots in [2, 1, 2, 1, 1] {
        servers.push((
            cluster.ready_with("eu-ranked", capacity(slots)).await,
            slots,
        ));
    }
    let results = cluster
        .race(24, |i| {
            Box::pin(async move {
                match GameServers::allocate("eu").players([i]).await {
                    Ok(allocation) => Some(allocation),
                    Err(error) if error.is_no_server_ready() => None,
                    Err(error) => panic!("{error}"),
                }
            })
        })
        .await;
    let allocated: Vec<&Allocation> = results.iter().flatten().collect();
    assert_eq!(allocated.len(), 7, "every slot");
    assert_eq!(
        results.len() - allocated.len(),
        17,
        "a NoServerReady each for the rest"
    );
    for (registered, slots) in &servers {
        let on_it = allocated
            .iter()
            .filter(|a| a.server_id == id(registered))
            .count();
        assert_eq!(on_it, *slots as usize, "each slot once");
        let server = cluster.server(registered).await;
        assert_eq!(server.matches, i32::try_from(*slots).unwrap());
    }
    assert_eq!(matches(&cluster).await, 7);
}

/// Whether the tests run on a server with row locks: PostgreSQL or MySQL.
fn row_locks() -> bool {
    std::env::var("TEST_DATABASE_URL").is_ok()
}

/// Hold `server`'s row on instance 0 in a transaction for `held`, as an allocation that claims it
/// would; the task ends when the transaction does.
fn hold(cluster: &Cluster, server: Ulid, held: Duration) -> tokio::task::JoinHandle<()> {
    let app = cluster.app().clone();
    tokio::spawn(async move {
        app.scope(async || {
            unscoped(db::transaction(async |_| {
                GameServer::query()
                    .filter(GameServer::id.eq(server))
                    .lock_for_update()
                    .first()
                    .await?;
                tokio::time::sleep(held).await;
                Ok(())
            }))
            .await
            .unwrap();
        })
        .await;
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_allocation_skips_a_server_another_holds_rather_than_wait() {
    if !row_locks() {
        return; // SQLite has no row locks: one transaction writes at a time.
    }
    let cluster = cluster(2).await;
    let fullest = cluster.ready_with("eu-ranked", capacity(2)).await;
    cluster.assign(&fullest, &["1"]).await;
    let next = cluster.ready("eu-ranked").await;

    let holder = hold(&cluster, id(&fullest), Duration::from_secs(2));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = std::time::Instant::now();
    let allocation = cluster
        .on(1, async || GameServers::allocate("eu").players([7]).await)
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(1), "it didn't wait");
    assert_eq!(allocation.server_id, id(&next));
    holder.await.unwrap();
    assert_eq!(cluster.server(&fullest).await.matches, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_allocation_waits_for_a_held_server_when_no_other_is_left() {
    let cluster = cluster(2).await;
    let only = cluster.ready_with("eu-ranked", capacity(2)).await;
    cluster.assign(&only, &["1"]).await;

    let holder = hold(&cluster, id(&only), Duration::from_millis(800));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let allocation = cluster
        .on(1, async || GameServers::allocate("eu").players([7]).await)
        .await
        .unwrap();
    assert_eq!(allocation.server_id, id(&only), "its second slot");
    holder.await.unwrap();
    assert_eq!(cluster.server(&only).await.matches, 2);
}

#[tokio::test]
async fn a_request_that_cant_be_a_match_is_refused_before_anything_is_written() {
    let cluster = cluster(1).await;
    let eu = || AllocationRequest::new("eu").players([7]);
    let long = |n: usize| "x".repeat(n);
    let many_labels = (0..33).fold(eu(), |request, i| request.label(format!("k{i}"), "v"));
    let big_session = json!({ "map": long(16 * 1_024) });
    for (request, reason, names) in [
        (
            AllocationRequest::new("Europe West").players([7]),
            "That region isn't valid.",
            "GameServers::allocate(\"Europe West\")",
        ),
        (
            AllocationRequest::new("").players([7]),
            "That region isn't valid.",
            "GameServers::allocate(\"\")",
        ),
        (
            eu().fleet("EU Ranked"),
            "That fleet isn't valid.",
            ".fleet(\"EU Ranked\")",
        ),
        (
            eu().fleet("us-quick"),
            "That fleet isn't in that region.",
            "a fleet of region \"us-east\"",
        ),
        (
            eu().label("Mode", "ranked"),
            "Those labels aren't valid.",
            "the label \"Mode\"",
        ),
        (
            eu().label("mode", long(64)),
            "Those labels aren't valid.",
            "over 63 characters",
        ),
        (many_labels, "Those labels aren't valid.", "33 labels"),
        (
            AllocationRequest::new("eu"),
            "A match needs at least one player.",
            "0 players",
        ),
        (
            AllocationRequest::new("eu").players(0..=1_000),
            "That's too many players.",
            "1001 players",
        ),
        (
            eu().players([""]),
            "That player's id isn't valid.",
            "the player \"\"",
        ),
        (
            eu().players([long(65)]),
            "That player's id isn't valid.",
            "1 to 64 characters",
        ),
        (
            eu().players(["a\nb"]),
            "That player's id isn't valid.",
            "the player \"a\\nb\"",
        ),
        (
            eu().allocation_key(""),
            "That allocation key isn't valid.",
            ".allocation_key(\"\")",
        ),
        (
            eu().allocation_key(long(129)),
            "That allocation key isn't valid.",
            "1 to 128 characters",
        ),
        (
            eu().allocation_key("a\tb"),
            "That allocation key isn't valid.",
            "no control character",
        ),
        (
            eu().session(big_session),
            "That match's session is too big.",
            "16 KB at most",
        ),
        (
            eu().team("", [9]),
            "That team's name isn't valid.",
            ".team(\"\", ..)",
        ),
        (
            eu().team(long(65), [9]),
            "That team's name isn't valid.",
            "1 to 64 characters",
        ),
        (
            eu().team("red", [9]).team("red", [11]),
            "Two teams have the same name.",
            ".team(\"red\", ..) names a team twice",
        ),
        (
            eu().team("red", [7, 9]).team("blue", [9]),
            "A player can be on one team only.",
            ".team(\"blue\", ..) has the player \"9\", who is on .team(\"red\", ..) too",
        ),
    ] {
        let refused = refused(&cluster, request.clone()).await;
        assert_eq!(refused.code(), "invalid_game_server_input", "{request:?}");
        assert_eq!(refused.message(), reason, "{request:?}");
        assert!(refused.to_string().contains(names), "{refused}");
    }
    assert_eq!(
        refused(&cluster, eu().fleet("nowhere")).await,
        Error::UnknownFleet {
            fleet: "nowhere".into()
        }
    );

    // At each limit, the request is a match: no server is ready for it, that's all.
    let session = json!({ "map": long(16 * 1_024 - 10) });
    assert_eq!(session.to_string().len(), 16 * 1_024);
    for request in [
        AllocationRequest::new(long(64)).players([7]),
        AllocationRequest::new("eu").players(1..=1_000),
        eu().players([long(64)]),
        eu().allocation_key(long(128)),
        eu().session(session),
        eu().team(long(64), [9]),
        eu().fleet("eu-ranked").label("mode", long(63)),
    ] {
        let refused = refused(&cluster, request.clone()).await;
        assert_eq!(refused.code(), "no_server_ready", "{request:?}: {refused}");
    }
    assert_eq!(matches(&cluster).await, 0);
}

#[tokio::test]
async fn ready_server_gives_a_test_a_ready_server_that_allocation_finds() {
    let cluster = cluster(1).await;
    let test_server = cluster
        .on(0, async || testing::ready_server("eu-ranked").await)
        .await;
    let debug = format!("{test_server:?}");
    assert!(!debug.contains(&test_server.token) && !debug.contains(&test_server.signing_secret));

    let server = cluster
        .on(0, async || {
            unscoped(
                GameServer::query()
                    .filter(GameServer::id.eq(test_server.id))
                    .first(),
            )
            .await
            .unwrap()
            .unwrap()
        })
        .await;
    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.address, "127.0.0.1");
    assert_eq!(server.ports.0, BTreeMap::from([("game".to_owned(), 7777)]));
    assert_eq!((server.capacity, server.heartbeats), (1, 1));
    assert_eq!(server.labels.0["mode"], "ranked");

    let allocation = allocate(&cluster, AllocationRequest::new("eu").players([7]))
        .await
        .unwrap();
    assert_eq!(allocation.server_id, test_server.id);
    // An app's test checks a seat with the crate's re-export, without the client crate.
    let join = testing::JoinToken::verify(
        &test_server.signing_secret,
        &allocation.join_tokens["7"],
        SystemTime::now(),
    )
    .unwrap();
    assert_eq!(join.player, "7");
    // Its token is its routes' bearer token.
    cluster
        .app()
        .post(format!("/game/servers/{}/ready", test_server.id))
        .token(&test_server.token)
        .json(json!({}))
        .await
        .assert_ok()
        .assert_json_path("data.state", "allocated");

    // A server of a test's own: two matches at once, its own label and ports.
    let packed = cluster
        .on(0, async || {
            testing::ready_server("eu-ranked")
                .address("10.0.0.7")
                .port("voice", 7778)
                .label("version", "1.4.2")
                .capacity(2)
                .await
        })
        .await;
    let row = cluster.row(&packed.id.to_string()).await;
    assert_eq!(
        (row.address.as_str(), row.capacity, row.state),
        ("10.0.0.7", 2, ServerState::Ready)
    );
    assert_eq!(
        row.ports.0,
        BTreeMap::from([("game".to_owned(), 7777), ("voice".to_owned(), 7778)])
    );
    assert_eq!(
        row.labels.0,
        BTreeMap::from([
            ("mode".to_owned(), "ranked".to_owned()),
            ("version".to_owned(), "1.4.2".to_owned())
        ])
    );
    for player in [8, 9] {
        let allocation = allocate(
            &cluster,
            GameServers::allocate("eu")
                .label("version", "1.4.2")
                .players([player]),
        )
        .await
        .unwrap();
        assert_eq!(allocation.server_id, packed.id);
    }

    let app = cluster.app().clone();
    let panicked = tokio::spawn(async move {
        app.scope(async || in_organization(async || testing::ready_server("nowhere").await).await)
            .await
    })
    .await
    .unwrap_err();
    let message = *panicked.into_panic().downcast::<String>().unwrap();
    assert!(
        message.starts_with("testing::ready_server(\"nowhere\") couldn't register a server: No fleet is named \"nowhere\": define it with"),
        "{message}"
    );
}

#[cfg(feature = "organization")]
mod organizations {
    //! With laravel-organization's guard on: an allocation sees only the current organization's
    //! servers, and with none current it's refused.

    use laravel_game_server_client::protocol::Data;

    use super::*;
    use crate::common::organization;

    #[tokio::test]
    async fn an_allocation_takes_only_the_current_organizations_servers() {
        let (bow, leith) = (organization(1, "Bow"), organization(2, "Leith"));
        let cluster = cluster(1).await;
        // A server of `organization`'s, registered and ready over HTTP, as a match server would.
        let ready_in = async |organization: &laravel_organization::Organization| {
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
                .json(common::registration())
                .await;
            response.assert_created();
            let registered = serde_json::from_value::<Data<Registered>>(response.json())
                .unwrap()
                .data;
            cluster
                .app()
                .post(format!("/game/servers/{}/ready", registered.id))
                .token(&registered.token)
                .json(json!({}))
                .await
                .assert_ok();
            id(&registered)
        };
        let bows = ready_in(&bow).await;
        let leiths = ready_in(&leith).await;
        cluster.ready("eu-ranked").await;
        let keyed = || {
            AllocationRequest::new("eu")
                .allocation_key("ticket-1")
                .players([7])
        };
        let in_organization = async |organization: &laravel_organization::Organization,
                                     request: AllocationRequest| {
            cluster
                .on(0, async || {
                    organization.execute(|| request.into_future()).await
                })
                .await
        };

        let bow_match = in_organization(&bow, keyed()).await.unwrap();
        assert_eq!(bow_match.server_id, bows);
        let refused = in_organization(&bow, AllocationRequest::new("eu").players([8]))
            .await
            .unwrap_err();
        assert!(
            refused.is_no_server_ready(),
            "the others' free servers aren't Bow's: {refused}"
        );
        let leith_match = in_organization(&leith, keyed()).await.unwrap();
        assert_eq!(leith_match.server_id, leiths, "one key per organization");
        let outside = cluster
            .app()
            .scope(async || keyed().await)
            .await
            .unwrap_err();
        assert_eq!(error(&outside).code(), "game_server_misconfigured");
        assert!(
            outside
                .to_string()
                .starts_with("GameServers::allocate(..) ran with no organization current"),
            "{outside}"
        );
        for (allocation, organization_id) in [(bow_match, 1), (leith_match, 2)] {
            assert_eq!(
                cluster
                    .game_match(allocation.match_id)
                    .await
                    .organization_id,
                organization_id
            );
        }

        // A test's own server is the current organization's.
        let test_server = cluster
            .on(0, async || {
                bow.execute(|| async { Ok(testing::ready_server("eu-ranked").await) })
                    .await
                    .unwrap()
            })
            .await;
        let allocation = in_organization(&bow, AllocationRequest::new("eu").players([9]))
            .await
            .unwrap();
        assert_eq!(allocation.server_id, test_server.id);
    }
}
