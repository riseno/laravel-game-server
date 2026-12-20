//! Fleets, fleet keys, registration, `ready` and the guard: what a match server's life starts
//! with, over HTTP as a server in any language would speak it, on several app servers at once.

mod common;

use std::collections::BTreeMap;

use common::{
    Cluster, ORGANIZATION, application, cluster, cluster_with, error, fleets, in_organization,
    organization_flag, registration, unscoped,
};
use laravel::auth::{Authenticate, Authenticated};
use laravel::db::{self, col, values};
use laravel::str::Ulid;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use laravel_game_server::ServerTokens;
use laravel_game_server::prelude::*;
use laravel_game_server_client::protocol::{
    Data, RegisterRequest, Registered, ServerState as Wire, ServerStatus,
};
use serde_json::{Value, json};

/// The SHA-256 of `text`, in hex.
fn sha256(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `POST /game/servers` on instance 0 with `key` and `body`.
async fn register(cluster: &Cluster, key: &str, body: Value) -> TestResponse {
    cluster
        .app()
        .post("/game/servers")
        .token(key)
        .json(body)
        .await
}

/// `POST /game/servers/{id}/ready` on instance `i` with `token`.
async fn ready(cluster: &Cluster, i: usize, id: &str, token: &str) -> TestResponse {
    cluster.apps[i]
        .post(format!("/game/servers/{id}/ready"))
        .token(token)
        .json(json!({}))
        .await
}

/// The labels table's rows of `server`, by key.
async fn labels(cluster: &Cluster, server: &str) -> BTreeMap<String, String> {
    let id: Ulid = server.parse().unwrap();
    let rows: Vec<(String, String)> = cluster
        .on(0, async || {
            db::table("game_server_labels")
                .filter(col("server_id").eq(id))
                .select(("key", "value"))
                .get()
                .await
                .unwrap()
        })
        .await;
    rows.into_iter().collect()
}

#[tokio::test]
async fn a_server_registers_with_a_fleet_key_and_gets_its_credentials_once() {
    let cluster = cluster(1).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let issued = cluster
        .on(0, async || FleetKey::issue("eu-ranked").await.unwrap())
        .await;
    let (id, secret) = issued.plain_text.split_once('|').unwrap();
    assert_eq!(id, issued.key.id.to_string());
    assert_eq!(secret.len(), 48);
    assert!(!format!("{issued:?}").contains(secret), "Debug hides it");
    assert_eq!(issued.key.fleet, "eu-ranked");
    assert_eq!(issued.key.organization_id, ORGANIZATION);
    let stored: String = cluster
        .on(0, async || {
            db::table("game_fleet_keys")
                .filter(col("id").eq(issued.key.id))
                .value("key_hash")
                .await
                .unwrap()
                .unwrap()
        })
        .await;
    assert_eq!(stored, sha256(secret), "the key only as its SHA-256");

    let body = json!({
        "address": "203.0.113.7",
        "ports": { "game": 7777, "voice": 7778 },
        "capacity": 2,
        "labels": { "version": "1.4.2" },
    });
    let response = register(&cluster, &issued.plain_text, body).await;
    response
        .assert_created()
        .assert_json_path("data.state", "registering")
        .assert_json_path("data.fleet", "eu-ranked")
        .assert_json_path("data.region", "eu")
        .assert_json_path("data.capacity", 2)
        .assert_json_path("data.heartbeat_seconds", 5)
        .assert_json_path("data.unhealthy_after", 3);
    let registered: Registered = serde_json::from_value::<Data<Registered>>(response.json())
        .unwrap()
        .data;
    assert_eq!(
        registered.labels,
        BTreeMap::from([
            ("mode".to_owned(), "ranked".to_owned()),
            ("version".to_owned(), "1.4.2".to_owned())
        ]),
        "its fleet's labels and its own"
    );
    assert_eq!(registered.state, Wire::Registering);
    let (token_id, token_secret) = registered.token.split_once('|').unwrap();
    assert_eq!(token_id, registered.id);
    assert_eq!(registered.signing_secret.len(), 48);
    assert!(
        !format!("{registered:?}").contains(token_secret),
        "Debug hides the token"
    );
    assert!(!format!("{registered:?}").contains(&registered.signing_secret));

    let server = cluster.server(&registered).await;
    assert_eq!(server.state, ServerState::Registering);
    assert_eq!(server.address, "203.0.113.7");
    assert_eq!(
        server.ports.0,
        BTreeMap::from([("game".to_owned(), 7777), ("voice".to_owned(), 7778)])
    );
    assert_eq!(server.labels.0, registered.labels);
    assert_eq!(
        (server.capacity, server.matches, server.heartbeats),
        (2, 0, 0)
    );
    let at: Timestamp = "2026-12-19T10:00:00Z".parse().unwrap();
    assert_eq!(server.last_heartbeat_at, at);
    assert_eq!(server.healthy_until, at + 15.seconds(), "5 s × 3 from now");
    assert_eq!(server.ready_at, None);
    assert_eq!(labels(&cluster, &registered.id).await, registered.labels);

    // Never serialized; the secret is stored encrypted, the token as its SHA-256.
    let json = serde_json::to_string(&server).unwrap();
    assert!(!json.contains(token_secret) && !json.contains(&registered.signing_secret));
    assert!(!json.contains("token_hash") && !json.contains("signing_secret"));
    let (token_hash, signing_secret): (String, String) = cluster
        .on(0, async || {
            let row: (String, String) = db::table("game_servers")
                .filter(col("id").eq(server.id))
                .select(("token_hash", "signing_secret"))
                .first()
                .await
                .unwrap()
                .unwrap();
            row
        })
        .await;
    assert_eq!(token_hash, sha256(token_secret));
    assert!(
        !signing_secret.contains(&registered.signing_secret),
        "encrypted"
    );

    let key = cluster
        .on(0, async || {
            FleetKey::find(issued.key.id).await.unwrap().unwrap()
        })
        .await;
    assert_eq!(key.last_used_at, Some(at));
}

#[tokio::test]
async fn the_client_crates_bodies_are_the_apps() {
    let cluster = cluster(1).await;
    let key = cluster.fleet_key("us-quick").await;
    let body = RegisterRequest {
        address: "play.example.com".into(),
        ports: [("game".to_owned(), 7777)].into(),
        capacity: 1,
        labels: BTreeMap::new(),
    };
    let response = register(&cluster, &key, serde_json::to_value(&body).unwrap()).await;
    let registered = serde_json::from_value::<Data<Registered>>(response.json())
        .expect("the client reads the answer")
        .data;
    assert_eq!(
        (registered.heartbeat_seconds, registered.unhealthy_after),
        (2, 2)
    );
    assert!(registered.labels.is_empty());

    let response = ready(&cluster, 0, &registered.id, &registered.token).await;
    let status = serde_json::from_value::<Data<ServerStatus>>(response.json())
        .expect("the client reads the answer")
        .data;
    assert_eq!(status.state, Wire::Ready);
    assert!(status.matches.is_empty());
}

#[tokio::test]
async fn a_registration_without_a_key_of_the_fleet_is_refused_and_told_nothing_more() {
    let cluster = cluster(1).await;
    let key = cluster
        .on(0, async || FleetKey::issue("eu-ranked").await.unwrap())
        .await;
    let (id, secret) = key.plain_text.split_once('|').unwrap();
    let mut revoked = cluster
        .on(0, async || FleetKey::issue("eu-ranked").await.unwrap())
        .await;
    cluster
        .on(0, async || revoked.key.revoke().await.unwrap())
        .await;

    let refused = json!({ "message": "That fleet key isn't valid.", "error": "unknown_fleet_key" });
    let wrong = [
        format!("{id}|{}", &secret[1..]),
        format!("{id}|{secret}x"),
        format!("{id}|"),
        format!("{}|{secret}", laravel::str::ulid()),
        secret.to_owned(),
        id.to_owned(),
        "not a key".to_owned(),
        revoked.plain_text.clone(),
    ];
    for token in &wrong {
        register(&cluster, token, registration())
            .await
            .assert_unauthorized()
            .assert_exact_json(refused.clone());
    }
    // No Authorization header at all, and another scheme.
    cluster
        .app()
        .post("/game/servers")
        .json(registration())
        .await
        .assert_unauthorized()
        .assert_exact_json(refused.clone());
    cluster
        .app()
        .post("/game/servers")
        .header("authorization", format!("Basic {}", key.plain_text))
        .json(registration())
        .await
        .assert_unauthorized()
        .assert_exact_json(refused);
    cluster
        .on(0, async || {
            assert_eq!(GameServer::query().count().await.unwrap(), 0)
        })
        .await;

    // The key still works, and a revoked one stays revoked.
    register(&cluster, &key.plain_text, registration())
        .await
        .assert_created();
}

#[tokio::test]
async fn a_registration_the_app_cant_take_is_a_422_in_json_whatever_it_accepts() {
    let cluster = cluster(1).await;
    let key = cluster.fleet_key("eu-ranked").await;
    let refused = |body: Value| {
        let key = key.clone();
        let app = cluster.app().clone();
        async move {
            // A server that sends no Accept header still gets JSON.
            app.post("/game/servers")
                .token(&key)
                .header("accept", "text/html")
                .json(body)
                .await
                .assert_unprocessable()
                .json()
        }
    };
    for body in [
        json!({ "address": "a b", "ports": { "game": 7777 } }),
        json!({ "address": "203.0.113.7", "ports": {} }),
        json!({ "address": "203.0.113.7", "ports": { "game": 0 } }),
        json!({ "address": "203.0.113.7", "ports": { "Game": 7777 } }),
        json!({ "address": "203.0.113.7", "ports": { "game": 7777 }, "capacity": 0 }),
        json!({ "address": "203.0.113.7", "ports": { "game": 7777 }, "capacity": 101 }),
        json!({ "address": "203.0.113.7", "ports": { "game": 7777 }, "labels": { "mode": "casual" } }),
        json!({ "address": "203.0.113.7", "ports": { "game": 7777 }, "labels": { "Bad Key": "x" } }),
    ] {
        let answer = refused(body.clone()).await;
        assert_eq!(answer["error"], "invalid_game_server_input", "{body}");
        assert_eq!(
            answer["message"], "That registration isn't one the app can take.",
            "{body}"
        );
    }
    let too_many: BTreeMap<String, String> =
        (0..32).map(|i| (format!("k{i}"), "v".to_owned())).collect();
    let answer =
        refused(json!({ "address": "203.0.113.7", "ports": { "game": 7777 }, "labels": too_many }))
            .await;
    assert_eq!(
        answer["error"], "invalid_game_server_input",
        "33 with the fleet's"
    );
    // A body of the wrong shape is laravel-rust's own 422, naming the field, in JSON too.
    let answer = refused(json!({ "address": "203.0.113.7", "ports": { "game": "seven" } })).await;
    assert!(answer["errors"]["ports.game"].is_array(), "{answer}");
    // An empty string is no value, as laravel-rust's middleware makes it.
    for body in [
        json!({ "ports": { "game": 7777 } }),
        json!({ "address": "", "ports": { "game": 7777 } }),
    ] {
        let answer = refused(body).await;
        assert!(answer["errors"]["address"].is_array(), "{answer}");
    }
    cluster
        .on(0, async || {
            assert_eq!(GameServer::query().count().await.unwrap(), 0)
        })
        .await;
}

#[tokio::test]
async fn registrations_are_limited_per_fleet_key_across_app_servers() {
    let cluster = cluster_with(2, |url, _| {
        application(url)
            .with_env("GAME_SERVER_REGISTRATIONS_PER_MINUTE", "3")
            .with_providers(|providers| {
                providers.add(fleets());
            })
    })
    .await;
    let key = cluster.fleet_key("eu-ranked").await;
    for i in 0..3 {
        cluster.apps[i % 2]
            .post("/game/servers")
            .token(&key)
            .json(registration())
            .await
            .assert_created();
    }
    let refused = cluster.apps[1]
        .post("/game/servers")
        .token(&key)
        .json(registration())
        .await;
    refused.assert_too_many_requests();
    assert!(refused.json()["message"].is_string(), "JSON");
    // Counted once the key is checked: a wrong key spends no one's minute, and another key has
    // its own.
    for _ in 0..4 {
        cluster.apps[0]
            .post("/game/servers")
            .token("wrong")
            .json(registration())
            .await
            .assert_unauthorized();
    }
    let other = cluster.fleet_key("eu-ranked").await;
    cluster.apps[0]
        .post("/game/servers")
        .token(&other)
        .json(registration())
        .await
        .assert_created();
}

#[tokio::test]
async fn ready_takes_a_registering_server_to_ready_and_counts_as_a_heartbeat() {
    let cluster = cluster(2).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let registered = cluster.register("eu-ranked").await;

    cluster.travel_to("2026-12-19T10:00:04Z");
    ready(&cluster, 1, &registered.id, &registered.token)
        .await
        .assert_ok()
        .assert_exact_json(json!({ "data": { "state": "ready", "matches": [] } }));
    let server = cluster.server(&registered).await;
    let at: Timestamp = "2026-12-19T10:00:04Z".parse().unwrap();
    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.ready_at, Some(at));
    assert_eq!(server.heartbeats, 1);
    assert_eq!(server.last_heartbeat_at, at);
    assert_eq!(server.healthy_until, at + 15.seconds());

    // Again, on a clock that stands still: still ready, and counted (MySQL counts a row that
    // changed, and `heartbeats + 1` always changes it).
    ready(&cluster, 0, &registered.id, &registered.token)
        .await
        .assert_ok()
        .assert_json_path("data.state", "ready");
    let again = cluster.server(&registered).await;
    assert_eq!(
        (again.heartbeats, again.ready_at),
        (2, Some(at)),
        "first ready stays"
    );

    // An allocated server stays allocated, and its matches come with the answer.
    let match_id = cluster.assign(&registered, &["7", "9"]).await;
    ready(&cluster, 1, &registered.id, &registered.token)
        .await
        .assert_ok()
        .assert_exact_json(json!({ "data": { "state": "allocated", "matches": [
            { "match_id": match_id.to_string(), "players": ["7", "9"], "teams": [], "session": {} },
        ] } }));
}

#[tokio::test]
async fn a_server_that_isnt_live_is_told_to_register_again() {
    let cluster = cluster(1).await;
    for state in [ServerState::Unhealthy, ServerState::Shutdown] {
        let registered = cluster.register("eu-ranked").await;
        let id: Ulid = registered.id.parse().unwrap();
        cluster
            .on(0, async || {
                db::table("game_servers")
                    .filter(col("id").eq(id))
                    .update(values! { state: state })
                    .await
                    .unwrap();
            })
            .await;
        ready(&cluster, 0, &registered.id, &registered.token)
            .await
            .assert_status(410)
            .assert_exact_json(json!({
                "message": "This server is no longer registered: register it again.",
                "error": "server_gone",
                "state": state.to_string(),
            }));
        assert_eq!(cluster.server(&registered).await.state, state, "final");
    }
}

#[tokio::test]
async fn a_servers_routes_take_its_own_token_and_no_other() {
    let cluster = cluster(1).await;
    let first = cluster.register("eu-ranked").await;
    let second = cluster.register("eu-ranked").await;
    let refused =
        json!({ "message": "That server token isn't valid.", "error": "unknown_server_token" });
    let (_, secret) = first.token.split_once('|').unwrap();
    for (id, token) in [
        (&first.id, second.token.clone()),
        (&first.id, format!("{}|{secret}", second.id)),
        (&first.id, format!("{}|{}", first.id, &secret[1..])),
        (&first.id, first.signing_secret.clone()),
        (&first.id, cluster.fleet_key("eu-ranked").await),
        // A token for another server's path.
        (&second.id, first.token.clone()),
        (&first.id, String::new()),
    ] {
        ready(&cluster, 0, id, &token)
            .await
            .assert_unauthorized()
            .assert_exact_json(refused.clone());
    }
    cluster
        .app()
        .post(format!("/game/servers/{}/ready", first.id))
        .json(json!({}))
        .await
        .assert_unauthorized()
        .assert_exact_json(refused);
    assert_eq!(cluster.server(&first).await.state, ServerState::Registering);
    ready(&cluster, 0, &first.id, &first.token)
        .await
        .assert_ok();
}

#[tokio::test]
async fn an_apps_own_routes_sign_servers_in_through_the_guard() {
    async fn whoami(Authenticated(server): Authenticated<GameServer>) -> String {
        format!("{} of {}", server.id, server.fleet)
    }
    let cluster = cluster_with(1, |url, _| {
        application(url)
            .with_providers(|providers| {
                providers.add(fleets());
            })
            .with_routing(|routing, _| {
                routing.routes(|route| {
                    route
                        .middleware(Authenticate::via::<ServerTokens>())
                        .group(|route| {
                            route.get("/whoami", whoami);
                        });
                });
            })
    })
    .await;
    let registered = cluster.register("eu-casual").await;
    cluster
        .app()
        .get("/whoami")
        .token(&registered.token)
        .await
        .assert_ok()
        .assert_see(&format!("{} of eu-casual", registered.id));
    cluster
        .app()
        .get("/whoami")
        .header("accept", "application/json")
        .token("wrong")
        .await
        .assert_unauthorized()
        .assert_json_path("error", "unknown_server_token");
}

#[tokio::test]
async fn requests_are_limited_per_server() {
    let cluster = cluster_with(2, |url, _| {
        application(url)
            .with_env("GAME_SERVER_REQUESTS_PER_MINUTE", "2")
            .with_providers(|providers| {
                providers.add(fleets());
            })
    })
    .await;
    let first = cluster.register("eu-ranked").await;
    let second = cluster.register("eu-ranked").await;
    ready(&cluster, 0, &first.id, &first.token)
        .await
        .assert_ok();
    ready(&cluster, 1, &first.id, &first.token)
        .await
        .assert_ok();
    ready(&cluster, 0, &first.id, &first.token)
        .await
        .assert_too_many_requests();
    ready(&cluster, 1, &second.id, &second.token)
        .await
        .assert_ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_servers_register_and_beat_at_once_on_several_app_servers() {
    let cluster = cluster(4).await;
    cluster.travel_to("2026-12-19T10:00:00Z");
    let key = cluster.fleet_key("eu-ranked").await;
    let answers = cluster
        .race(24, |i| {
            let (app, key) = (cluster.apps[i % 4].clone(), key.clone());
            Box::pin(async move {
                let response = app
                    .post("/game/servers")
                    .token(&key)
                    .json(json!({
                        "address": format!("10.0.0.{i}"),
                        "ports": { "game": 7000 + i },
                        "labels": { "slot": i.to_string() },
                    }))
                    .await;
                response.assert_created();
                serde_json::from_value::<Data<Registered>>(response.json())
                    .unwrap()
                    .data
            })
        })
        .await;
    let ids: std::collections::BTreeSet<&str> = answers.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids.len(), 24, "one server each");
    for (i, registered) in answers.iter().enumerate() {
        assert_eq!(
            labels(&cluster, &registered.id).await["slot"],
            i.to_string()
        );
    }

    // Each server's ready and heartbeats, 6 a server across the four app servers at once: each
    // counted, none lost.
    let statuses = cluster
        .race(24 * 6, |i| {
            let (app, registered) = (cluster.apps[i % 4].clone(), answers[i % 24].clone());
            Box::pin(async move {
                app.post(format!("/game/servers/{}/ready", registered.id))
                    .token(&registered.token)
                    .json(json!({}))
                    .await
                    .status()
            })
        })
        .await;
    assert!(statuses.iter().all(|status| *status == 200), "{statuses:?}");
    for registered in &answers {
        let server = cluster.server(registered).await;
        assert_eq!((server.state, server.heartbeats), (ServerState::Ready, 6));
    }
}

#[tokio::test]
async fn the_fleet_key_command_shows_a_key_once_and_revokes_one() {
    let cluster = cluster(1).await;
    let flag = organization_flag();
    let output = cluster
        .app()
        .command(&format!("game-server:fleet-key eu-ranked{flag}"))
        .await;
    output.assert_successful();
    let printed = output.error_output();
    let plain_text = printed
        .split("shown this once: ")
        .nth(1)
        .expect("the key")
        .trim()
        .to_owned();
    register(&cluster, &plain_text, registration())
        .await
        .assert_created();

    let (id, _) = plain_text.split_once('|').unwrap();
    cluster
        .app()
        .command(&format!("game-server:fleet-key eu-ranked --revoke {id}{flag}"))
        .await
        .assert_successful()
        .assert_error_output_contains(&format!("Fleet key {id} for eu-ranked is revoked: 1 of its servers shut down, and 0 drain: they take no new match and shut down when their matches end."));
    register(&cluster, &plain_text, registration())
        .await
        .assert_unauthorized();
    let revoked_at = cluster
        .on(0, async || {
            unscoped(FleetKey::find(id.parse::<Ulid>().unwrap()))
                .await
                .unwrap()
                .unwrap()
                .revoked_at
                .unwrap()
        })
        .await;
    cluster
        .app()
        .command(&format!("game-server:fleet-key eu-ranked --revoke {id}{flag}"))
        .await
        .assert_successful()
        .assert_error_output_contains(&format!("Fleet key {id} for eu-ranked was revoked already, at {revoked_at}: nothing changed, and 0 of its servers drain."));
    cluster
        .app()
        .command(&format!(
            "game-server:fleet-key eu-casual --revoke {id}{flag}"
        ))
        .await
        .assert_failed()
        .assert_error_output_contains(&format!("No key of the fleet \"eu-casual\" has the id {id}: list them with `laravel game-server:fleet-key eu-casual --list`"));

    // For scripts: the key alone as JSON, and the fleet's keys with their live servers.
    let issued = cluster
        .app()
        .command(&format!("game-server:fleet-key eu-ranked --json{flag}"))
        .await;
    issued.assert_successful();
    let issued: Value = serde_json::from_str(issued.output().trim()).unwrap();
    assert_eq!(issued["fleet"], "eu-ranked");
    let key = issued["key"].as_str().unwrap();
    assert!(key.starts_with(&format!("{}|", issued["id"].as_str().unwrap())));
    register(&cluster, key, registration())
        .await
        .assert_created();
    let listed = cluster
        .app()
        .command(&format!(
            "game-server:fleet-key eu-ranked --list --json{flag}"
        ))
        .await;
    listed.assert_successful();
    let listed: Value = serde_json::from_str(listed.output().trim()).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert_eq!(
        (&listed[0]["id"], &listed[0]["live_servers"]),
        (&json!(id), &json!(0))
    );
    assert!(listed[0]["revoked_at"].is_string() && listed[0]["last_used_at"].is_string());
    assert_eq!(
        (&listed[1]["id"], &listed[1]["live_servers"]),
        (&issued["id"], &json!(1))
    );
    assert!(listed[1]["revoked_at"].is_null());
    cluster
        .app()
        .command(&format!("game-server:fleet-key eu-ranked --list{flag}"))
        .await
        .assert_successful()
        .assert_output_contains(id)
        .assert_output_contains("Live servers");
    cluster
        .app()
        .command(&format!(
            "game-server:fleet-key eu-ranked --list --revoke {id}{flag}"
        ))
        .await
        .assert_failed();
    cluster
        .app()
        .command("game-server:fleet-key eu-ranked --now")
        .await
        .assert_failed();
    cluster
        .app()
        .command(&format!("game-server:fleet-key nowhere{flag}"))
        .await
        .assert_failed()
        .assert_error_output_contains("No fleet is named \"nowhere\"");
}

#[tokio::test]
async fn a_key_of_a_fleet_no_longer_defined_registers_nothing() {
    let cluster = cluster(1).await;
    let key = cluster.fleet_key("eu-ranked").await;
    let app = application(&cluster.url)
        .with_providers(|providers| {
            providers.add(
                GameServerServiceProvider::new().fleet(Fleet::define("eu-casual").region("eu")),
            );
        })
        .create();
    app.post("/game/servers")
        .token(&key)
        .json(registration())
        .await
        .assert_not_found()
        .assert_exact_json(json!({ "message": "We can't find that fleet.", "error": "unknown_fleet", "fleet": "eu-ranked" }));
    let unknown = app
        .scope(async || {
            in_organization(async || FleetKey::issue("eu-ranked").await.unwrap_err()).await
        })
        .await;
    assert!(
        error(&unknown)
            == Error::UnknownFleet {
                fleet: "eu-ranked".into()
            }
    );
}
