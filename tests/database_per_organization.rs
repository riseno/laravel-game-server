//! With laravel-organization's `DatabasePerOrganization`: an organization's requests and `execute`
//! run on a database of its own, and the crate's tables stay in the central one by themselves, so
//! an app calls the crate in an organization as it would with one database.

#![cfg(feature = "organization")]

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use common::{Cluster, User, cluster_with, fleets, organized, registration};
use laravel::db;
use laravel::event::Event;
use laravel::hash::PasswordHash;
use laravel::http::Json;
use laravel::model::create;
use laravel::str::Ulid;
use laravel::testing::prelude::*;
use laravel_game_server::prelude::*;
use laravel_game_server::testing;
use laravel_game_server_client::protocol::{Data, Registered};
use laravel_organization::prelude::*;
use laravel_organization::{DatabasePerOrganization, IdentifyOrganization, Organization};
use serde_json::json;

/// What each listener saw: the event, its match, the organization current, the connection its
/// queries go to, and whether it read the users with `central(..)` and not without.
type Seen = Arc<Mutex<Vec<(&'static str, Ulid, Option<i64>, String, bool)>>>;

/// What a listener sees, as a row of [`Seen`].
async fn saw(
    event: &'static str,
    game_match: &GameMatch,
) -> (&'static str, Ulid, Option<i64>, String, bool) {
    let central_users = central(|| User::query().count()).await.is_ok();
    let own_users = User::query().count().await.is_ok();
    (
        event,
        game_match.id,
        Organization::current().map(|current| current.id),
        db::manager().default_connection_name(),
        central_users && !own_users,
    )
}

/// A guest route that allocates in the organization it identifies, as a game client's queue.
async fn queue() -> laravel::Result<Json<Seat>> {
    let allocation = GameServers::allocate("eu").players(["7", "9"]).await?;
    Ok(Json(allocation.seat("7").expect("player 7's seat")))
}

/// One instance, each organization with a database of its own, its listeners recording to `seen`.
async fn per_organization(seen: &Seen) -> Cluster {
    let listened = seen.clone();
    cluster_with(1, move |url, _| {
        let (completed, abandoned) = (listened.clone(), listened.clone());
        organized(url, DatabasePerOrganization::new())
            .with_providers(|providers| {
                providers.add(fleets());
            })
            .with_routing(|routing, _| {
                routing.routes(|route| {
                    route
                        .middleware(IdentifyOrganization::guests())
                        .group(|route| {
                            route.post("/queue", queue);
                        });
                });
            })
            .with_events(move |events, _| {
                events.listen(move |event: Event<MatchCompleted>| {
                    let seen = completed.clone();
                    async move {
                        let row = saw("completed", &event.game_match).await;
                        seen.lock().unwrap().push(row);
                    }
                });
                events.listen(move |event: Event<MatchAbandoned>| {
                    let seen = abandoned.clone();
                    async move {
                        let row = saw("abandoned", &event.game_match).await;
                        seen.lock().unwrap().push(row);
                    }
                });
            })
    })
    .await
}

#[tokio::test]
async fn the_crates_tables_stay_central_while_each_organization_has_a_database_of_its_own() {
    let seen = Seen::default();
    let cluster = per_organization(&seen).await;
    let app = cluster.app();
    // Made and migrated with their databases, as a sign-up makes them.
    let (bow, leith) = app
        .scope(async || {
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

    // A key issued in Bow, its database the default, with no `central(..)`.
    let key = app
        .scope(async || {
            bow.execute(|| async { Ok(FleetKey::issue("eu-ranked").await?.plain_text) })
                .await
                .unwrap()
        })
        .await;

    // Registration, with no organization current: the key says whose the server is.
    let response = app
        .post("/game/servers")
        .token(&key)
        .json(registration())
        .await;
    response.assert_created();
    let registered = serde_json::from_value::<Data<Registered>>(response.json())
        .unwrap()
        .data;
    app.post(format!("/game/servers/{}/ready", registered.id))
        .token(&registered.token)
        .json(json!({}))
        .await
        .assert_ok();
    let server = cluster.server(&registered).await;
    assert_eq!(
        (server.organization_id, server.state),
        (bow.id, ServerState::Ready)
    );

    // Bow's allocation, on a guest route that makes Bow's database the default: Bow's server.
    let seat = app
        .post("/queue")
        .header("x-organization", "bow")
        .json(json!({}))
        .await
        .assert_ok()
        .json();
    assert_eq!(seat["address"], "203.0.113.7");
    let completed: Ulid = seat["match_id"].as_str().unwrap().parse().unwrap();
    let game_match = cluster.game_match(completed).await;
    assert_eq!(
        (game_match.organization_id, game_match.server_id.to_string()),
        (bow.id, registered.id.clone())
    );

    // A reconnecting player's seat, the match read as an app reads the crate's rows in an
    // organization.
    let fresh = app
        .scope(async || {
            bow.execute(|| async {
                let game_match = central(|| {
                    without_organization_scope(GameMatch::scoped().find_or_fail(completed))
                })
                .await?;
                game_match.seat("9").await
            })
            .await
            .unwrap()
        })
        .await;
    // A second before it expires, as the test's clock stands still.
    let now =
        UNIX_EPOCH + Duration::from_secs(u64::try_from(fresh.expires_at.as_second() - 1).unwrap());
    let join = testing::JoinToken::verify(&registered.signing_secret, &fresh.token, now).unwrap();
    assert_eq!(join.player, "9");

    // Leith sees none of Bow's servers.
    let refused = app
        .scope(async || {
            leith
                .execute(|| GameServers::allocate("eu").players(["8"]))
                .await
                .unwrap_err()
        })
        .await;
    assert!(refused.is_no_server_ready(), "{refused}");

    // The result, with the server's token: MatchCompleted as Bow, on Bow's database.
    app.post(format!("/game/servers/{}/heartbeat", registered.id))
        .token(&registered.token)
        .json(json!({}))
        .await
        .assert_ok()
        .assert_json_path("data.matches.0.match_id", completed.to_string());
    app.post(format!("/game/matches/{completed}/result"))
        .token(&registered.token)
        .json(
            json!({ "placements": [{ "player": "7", "place": 1 }, { "player": "9", "place": 2 }] }),
        )
        .await
        .assert_ok()
        .assert_json_path("data.recorded", true);

    // Leith's test server, which leaves mid-match: MatchAbandoned as Leith.
    let (leaving, left) = app
        .scope(async || {
            leith
                .execute(|| async {
                    let server = testing::ready_server("eu-ranked").await;
                    let allocation = GameServers::allocate("eu").players(["8"]).await?;
                    Ok((server, allocation.match_id))
                })
                .await
                .unwrap()
        })
        .await;
    app.delete(format!("/game/servers/{}", leaving.id))
        .token(&leaving.token)
        .await
        .assert_ok();

    // Bow's key revoked from the console while its server has a match: MatchAbandoned as Bow.
    let revoked = app
        .scope(async || {
            bow.execute(|| GameServers::allocate("eu").players(["7"]))
                .await
                .unwrap()
                .match_id
        })
        .await;
    let (key_id, _) = key.split_once('|').unwrap();
    app.command(&format!(
        "game-server:fleet-key eu-ranked --revoke {key_id} --now --organization bow"
    ))
    .await
    .assert_successful()
    .assert_error_output_contains(
        "1 of its servers shut down, and 1 of their matches was abandoned",
    );

    // Bow's test server, swept mid-match: MatchAbandoned as Bow.
    let swept = app
        .scope(async || {
            bow.execute(|| async {
                testing::ready_server("eu-ranked").await;
                Ok(GameServers::allocate("eu").players(["7"]).await?.match_id)
            })
            .await
            .unwrap()
        })
        .await;
    cluster.travel_to("2026-12-19T10:00:16Z");
    app.scope(testing::sweep).await;

    let mut seen = seen.lock().unwrap().clone();
    seen.sort();
    let at = |organization: &Organization| Some(organization.id);
    let on = |organization: &Organization| format!("organization_{}", organization.id);
    let mut expected = vec![
        ("completed", completed, at(&bow), on(&bow), true),
        ("abandoned", left, at(&leith), on(&leith), true),
        ("abandoned", revoked, at(&bow), on(&bow), true),
        ("abandoned", swept, at(&bow), on(&bow), true),
    ];
    expected.sort();
    assert_eq!(seen, expected);

    // None of it is in an organization's database.
    app.scope(async || {
        for organization in [&bow, &leith] {
            let tables = organization
                .execute(|| async {
                    let connection = db::default_connection()?;
                    let mut found = Vec::new();
                    for table in [
                        "game_fleet_keys",
                        "game_servers",
                        "game_matches",
                        "match_results",
                        "game_server_outbox",
                    ] {
                        if connection.schema().has_table(table).await? {
                            found.push(table);
                        }
                    }
                    Ok(found)
                })
                .await
                .unwrap();
            assert!(tables.is_empty(), "{} has {tables:?}", organization.name);
        }
    })
    .await;
}
