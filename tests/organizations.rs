//! With laravel-organization's guard on, as an app with its `OrganizationServiceProvider` has it:
//! a fleet key belongs to the organization it was issued in, and a server registered with it acts
//! only in that organization, whatever its body says.

#![cfg(feature = "organization")]

mod common;

use common::{application, cluster_with, fleets, organization, registration};
use laravel::auth::{Authenticatable, RememberToken};
use laravel::hash::PasswordHash;
use laravel::model::{create, model};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_game_server::prelude::*;
use laravel_game_server_client::protocol::{Data, Registered};
use laravel_organization::prelude::*;
use laravel_organization::{Organization, OrganizationServiceProvider};
use serde_json::json;

#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: u64,
    pub name: String,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl HasOrganizations for User {}

async fn organizations() -> common::Cluster {
    cluster_with(1, |url, _| {
        application(url)
            .with_env("ORGANIZATION_PROJECTS", "false")
            .with_providers(|providers| {
                providers.add(OrganizationServiceProvider::<User>::new());
                providers.add(fleets());
            })
    })
    .await
}

#[tokio::test]
async fn a_server_belongs_to_its_keys_organization_whatever_it_sends() {
    let (bow, leith) = (organization(1, "Bow"), organization(2, "Leith"));
    let cluster = organizations().await;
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

    cluster
        .on(0, async || {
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
async fn a_key_issued_outside_an_organization_registers_servers_of_none() {
    let cluster = organizations().await;
    let outside = cluster.register("eu-ranked").await;
    assert_eq!(
        cluster.server(&outside).await.organization_id,
        0,
        "organization 0, as without the feature"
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

    cluster
        .app()
        .command("game-server:fleet-key eu-ranked --organization 999")
        .await
        .assert_failed()
        .assert_error_output_contains("No organization has the id 999");
}
