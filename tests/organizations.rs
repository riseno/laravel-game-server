//! With laravel-organization's guard on, as an app with its `OrganizationServiceProvider` has it:
//! a fleet key belongs to the organization it was issued in, and a server registered with it acts
//! only in that organization, whatever its body says. No key is issued outside an organization.

#![cfg(feature = "organization")]

mod common;

use common::{User, application, cluster, cluster_with, fleets, organization, registration};
use laravel::hash::PasswordHash;
use laravel::http::Json;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_game_server::prelude::*;
use laravel_game_server_client::protocol::{Data, Registered};
use laravel_organization::prelude::*;
use laravel_organization::{IdentifyOrganization, Organization};
use serde_json::json;

#[tokio::test]
async fn a_server_belongs_to_its_keys_organization_whatever_it_sends() {
    let (bow, leith) = (organization(1, "Bow"), organization(2, "Leith"));
    let cluster = cluster(1).await;
    let key = cluster
        .on(0, async || {
            bow.execute(|| async { Ok(FleetKey::issue("eu-ranked").await?.plain_text) })
                .await
                .unwrap()
        })
        .await;

    // A body that names another organization changes nothing: the key says whose it is.
    let mut body = registration();
    body["organization_id"] = json!(2);
    let response = cluster
        .app()
        .post("/game/servers")
        .token(&key)
        .header("x-organization", "leith")
        .json(body)
        .await;
    response.assert_created();
    let registered = serde_json::from_value::<Data<Registered>>(response.json())
        .unwrap()
        .data;
    let server = cluster.server(&registered).await;
    assert_eq!(server.organization_id, 1);

    // Its routes work with no organization current, as its own.
    cluster
        .app()
        .post(format!("/game/servers/{}/ready", registered.id))
        .token(&registered.token)
        .json(json!({}))
        .await
        .assert_ok();

    // As an app's own code reads them, with the guard.
    cluster
        .app()
        .scope(async || {
            let bows = bow.execute(|| GameServer::scoped().get()).await.unwrap();
            assert_eq!(bows.len(), 1);
            assert_eq!(bows[0].state, ServerState::Ready);
            let leiths = leith.execute(|| GameServer::scoped().get()).await.unwrap();
            assert!(
                leiths.is_empty(),
                "another organization's server isn't here"
            );
            let keys = leith.execute(|| FleetKey::scoped().get()).await.unwrap();
            assert!(keys.is_empty());

            // The guard refuses an app's own read without the scope.
            let refused = bow.execute(|| GameServer::query().get()).await.unwrap_err();
            assert!(refused.to_string().contains("organization"), "{refused}");
        })
        .await;
}

#[tokio::test]
async fn a_key_is_the_organization_the_command_names_and_none_is_issued_outside_one() {
    let cluster = cluster(1).await;
    // The command needs --organization, and code needs an organization current.
    cluster
        .app()
        .command("game-server:fleet-key eu-ranked")
        .await
        .assert_failed()
        .assert_error_output_contains("--organization");
    let outside = cluster
        .app()
        .scope(async || FleetKey::issue("eu-ranked").await.unwrap_err())
        .await;
    assert_eq!(common::error(&outside).code(), "game_server_misconfigured");
    assert_eq!(
        outside.to_string(),
        "FleetKey::issue(..) ran with no organization current: run it inside organization.execute(..), or on a route behind laravel-organization's IdentifyOrganization"
    );

    let organization_id = cluster
        .on(0, async || {
            let owner = create!(User {
                name: "Owner",
                email: "owner@example.com",
                password: PasswordHash::from("not a real hash"),
            })
            .await
            .unwrap();
            let owner_id = i64::try_from(owner.id).unwrap();
            create!(Organization {
                name: "Bow",
                owner_id
            })
            .await
            .unwrap()
            .id
        })
        .await;
    let output = cluster
        .app()
        .command(&format!(
            "game-server:fleet-key eu-ranked --organization {organization_id}"
        ))
        .await;
    output.assert_successful();
    let plain_text = output
        .error_output()
        .split("shown this once: ")
        .nth(1)
        .unwrap()
        .trim()
        .to_owned();
    let response = cluster
        .app()
        .post("/game/servers")
        .token(&plain_text)
        .json(registration())
        .await;
    response.assert_created();
    let registered = serde_json::from_value::<Data<Registered>>(response.json())
        .unwrap()
        .data;
    assert_eq!(
        cluster.server(&registered).await.organization_id,
        organization_id
    );

    // Another organization can't revoke it.
    let (key_id, _) = plain_text.split_once('|').unwrap();
    cluster
        .app()
        .command(&format!(
            "game-server:fleet-key eu-ranked --revoke {key_id} --organization {}",
            common::ORGANIZATION
        ))
        .await
        .assert_failed()
        .assert_error_output_contains("No key of the fleet");
    assert_eq!(
        cluster.server(&registered).await.state,
        ServerState::Registering
    );

    // By its slug too, as laravel-organization names organizations.
    cluster
        .app()
        .command(&format!(
            "game-server:fleet-key eu-ranked --revoke {key_id} --organization bow"
        ))
        .await
        .assert_successful()
        .assert_error_output_contains(&format!("Fleet key {key_id} for eu-ranked is revoked"));
    cluster
        .app()
        .command("game-server:fleet-key eu-ranked --list --organization bow")
        .await
        .assert_successful()
        .assert_output_contains(key_id);

    for unknown in ["999", "nowhere"] {
        cluster
            .app()
            .command(&format!(
                "game-server:fleet-key eu-ranked --organization {unknown}"
            ))
            .await
            .assert_failed()
            .assert_error_output_contains(&format!(
                "No organization has the slug or id \"{unknown}\""
            ));
    }
}

#[tokio::test]
async fn a_guest_route_allocates_in_the_organization_it_identifies() {
    async fn queue() -> laravel::Result<Json<Seat>> {
        let allocation = GameServers::allocate("eu").players(["7"]).await?;
        Ok(Json(allocation.seat("7").expect("player 7's seat")))
    }
    let cluster = cluster_with(1, |url, _| {
        application(url)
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
    })
    .await;
    let server = cluster.ready("eu-ranked").await;

    // No user signed in: the header names the organization, whose server takes the match.
    let seat = cluster
        .app()
        .post("/queue")
        .header("x-organization", "tests")
        .json(json!({}))
        .await
        .assert_ok()
        .json();
    assert_eq!(seat["address"], "203.0.113.7");
    let game_match = cluster
        .game_match(seat["match_id"].as_str().unwrap().parse().unwrap())
        .await;
    assert_eq!(
        (game_match.organization_id, game_match.server_id.to_string()),
        (common::ORGANIZATION, server.id)
    );

    // A request that names no organization allocates in none.
    cluster
        .app()
        .post("/queue")
        .header("accept", "application/json")
        .json(json!({}))
        .await
        .assert_not_found();
    let matches = cluster
        .on(0, async || {
            common::unscoped(GameMatch::without_organization_scope().count())
                .await
                .unwrap()
        })
        .await;
    assert_eq!(matches, 1);
}
