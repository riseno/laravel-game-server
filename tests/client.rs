//! The match server's crate against a real app served on a local port: registration, `ready`,
//! and the app's refusals as the client reads them.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::{Cluster, cluster, unscoped};
use laravel::db::values;
use laravel::str::Ulid;
use laravel_game_server::prelude::*;
use laravel_game_server_client::protocol::ServerState as Wire;
use laravel_game_server_client::{Error as ClientError, GameServer as MatchServer, Registration};

/// Serve the cluster's first app on a free local port: the API's URL.
async fn serve(cluster: &Cluster) -> String {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let app = cluster.app().clone();
    tokio::spawn(async move { app.serve(("127.0.0.1", port)).await });
    for _ in 0..250 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return format!("http://127.0.0.1:{port}/game");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the app didn't start serving on port {port}");
}

/// The app's row of the match server `id`.
async fn row(cluster: &Cluster, id: &str) -> GameServer {
    let id: Ulid = id.parse().unwrap();
    cluster
        .on(0, async || {
            unscoped(GameServer::query().filter(GameServer::id.eq(id)).first())
                .await
                .unwrap()
                .expect("the server's row")
        })
        .await
}

/// Set the app's row of `id` to `state`, as the sweeper or a deregistration would.
async fn end(cluster: &Cluster, id: &str, state: ServerState) {
    let id: Ulid = id.parse().unwrap();
    cluster
        .on(0, async || {
            unscoped(
                GameServer::query()
                    .filter(GameServer::id.eq(id))
                    .update_values(values! { state: state }),
            )
            .await
            .unwrap()
        })
        .await;
}

/// A registration of a server at 203.0.113.7:7777, with `key`, to `url`.
fn registration(url: &str, key: &str) -> Registration {
    Registration::new(url, key)
        .address("203.0.113.7")
        .port("game", 7777)
}

#[tokio::test]
async fn a_match_server_registers_and_gets_ready_against_a_real_app() {
    let cluster = cluster(1).await;
    let url = serve(&cluster).await;
    let key = cluster.fleet_key("eu-ranked").await;
    let server = MatchServer::register(
        registration(&url, &key)
            .port("voice", 7778)
            .label("version", "1.4.2")
            .capacity(2),
    )
    .await
    .unwrap();
    assert_eq!(server.state(), Wire::Registering);

    let stored = row(&cluster, server.id()).await;
    assert_eq!(stored.fleet, "eu-ranked");
    assert_eq!(stored.region, "eu");
    assert_eq!(stored.address, "203.0.113.7");
    assert_eq!(
        *stored.ports,
        BTreeMap::from([("game".to_owned(), 7777), ("voice".to_owned(), 7778)])
    );
    assert_eq!(
        *stored.labels,
        BTreeMap::from([
            ("mode".to_owned(), "ranked".to_owned()),
            ("version".to_owned(), "1.4.2".to_owned()),
        ])
    );
    assert_eq!(stored.capacity, 2);
    assert_eq!(stored.state, ServerState::Registering);
    let debug = format!("{server:?}");
    assert!(
        !debug.contains('|'),
        "no fleet key or server token: {debug}"
    );

    server.ready().await.unwrap();
    assert_eq!(server.state(), Wire::Ready);
    assert!(server.assignments().is_empty());
    let stored = row(&cluster, server.id()).await;
    assert_eq!(stored.state, ServerState::Ready);
    assert!(stored.ready_at.is_some());
    server.ready().await.unwrap();
    assert_eq!(server.state(), Wire::Ready);
}

#[tokio::test]
async fn the_apps_refusal_reaches_the_server_with_its_code_and_message() {
    let cluster = cluster(1).await;
    let url = serve(&cluster).await;
    let mut issued = cluster
        .on(0, async || FleetKey::issue("eu-ranked").await.unwrap())
        .await;
    let key = issued.plain_text.clone();

    match MatchServer::register(registration(&url, &key).label("mode", "casual")).await {
        Err(ClientError::Refused {
            status: 422,
            code,
            message,
        }) => {
            assert_eq!(code, "invalid_game_server_input");
            assert_eq!(message, "That registration isn't one the app can take.");
        }
        other => panic!("{other:?}"),
    }

    cluster
        .on(0, async || issued.key.revoke().await.unwrap())
        .await;
    let error = MatchServer::register(registration(&url, &key))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ClientError::Refused { status: 401, code, message } if code == "unknown_fleet_key" && message == "That fleet key isn't valid."),
        "{error:?}"
    );
    let (_, secret) = key.split_once('|').unwrap();
    assert!(!error.to_string().contains(secret), "{error}");
    assert!(!format!("{error:?}").contains(secret), "{error:?}");
}

#[tokio::test]
async fn a_server_the_app_took_out_is_gone_and_one_that_shut_down_stays_shut_down() {
    let cluster = cluster(1).await;
    let url = serve(&cluster).await;

    let key = cluster.fleet_key("eu-ranked").await;
    let server = MatchServer::register(registration(&url, &key))
        .await
        .unwrap();
    end(&cluster, server.id(), ServerState::Unhealthy).await;
    assert!(matches!(server.ready().await, Err(ClientError::Gone)));
    assert_eq!(server.state(), Wire::Unhealthy, "as the app's 410 says");
    assert!(matches!(
        server.next_assignment().await,
        Err(ClientError::Gone)
    ));
    assert!(matches!(server.shutdown().await, Err(ClientError::Gone)));

    // A server whose shutdown's answer was lost: the app's 410 says it's shut down, and so it is.
    let server = MatchServer::register(registration(&url, &key))
        .await
        .unwrap();
    end(&cluster, server.id(), ServerState::Shutdown).await;
    assert!(matches!(server.ready().await, Err(ClientError::ShutDown)));
    assert_eq!(server.state(), Wire::Shutdown);
    assert_eq!(server.next_assignment().await.unwrap(), None);
    server.shutdown().await.unwrap();
}
