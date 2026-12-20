//! One real match server against one real app over HTTP: a match from its allocation to its
//! result, and a server whose heartbeats stop reaching the app.

mod common;

use std::time::Duration;

use common::{Cluster, cluster_of, dispatched};
use laravel::time::ToSpan;
use laravel_game_server::prelude::*;
use laravel_game_server::{Placement, Team, testing};
use laravel_game_server_client::protocol::{Assignment, ServerState as Wire};
use laravel_game_server_client::{Error as ClientError, GameServer as MatchServer, Registration};

/// eu-ranked beats every second, so a match reaches its server within one; eu-slow every
/// minute, so the app's clock can pass a server's threshold before its first heartbeat.
fn fleets() -> GameServerServiceProvider {
    GameServerServiceProvider::new()
        .fleet(
            Fleet::define("eu-ranked")
                .region("eu")
                .heartbeat_every(1.seconds()),
        )
        .fleet(
            Fleet::define("eu-slow")
                .region("eu")
                .heartbeat_every(60.seconds())
                .unhealthy_after(1),
        )
}

/// A match server of `fleet` at 203.0.113.7:7777, registered with the app at `url` and ready.
async fn ready(cluster: &Cluster, url: &str, fleet: &str) -> MatchServer {
    let key = cluster.fleet_key(fleet).await;
    let server = MatchServer::register(
        Registration::new(url, key)
            .address("203.0.113.7")
            .port("game", 7777),
    )
    .await
    .unwrap();
    server.ready().await.unwrap();
    server
}

/// A match of 7 (red) and 9 (blue), allocated by the app.
async fn allocate(cluster: &Cluster) -> laravel::Result<Allocation> {
    let request = AllocationRequest::new("eu")
        .team("red", ["7"])
        .team("blue", ["9"]);
    cluster
        .on(0, async move || GameServers::allocate(request).await)
        .await
}

#[tokio::test]
async fn a_match_goes_from_its_allocation_to_its_result_between_a_real_server_and_app() {
    let cluster = cluster_of(1, fleets()).await;
    let url = cluster.serve().await;
    let fakes = cluster.fakes().await;
    let server = ready(&cluster, &url, "eu-ranked").await;
    assert_eq!(server.state(), Wire::Ready);

    let allocation = allocate(&cluster).await.unwrap();
    assert_eq!(allocation.server_id.to_string(), server.id());
    assert_eq!(allocation.address, "203.0.113.7");
    assert_eq!(allocation.ports["game"], 7777);

    // The next heartbeat brings the match, once.
    let assignment = tokio::time::timeout(Duration::from_secs(5), server.next_assignment())
        .await
        .expect("a heartbeat a second")
        .unwrap()
        .unwrap();
    assert_eq!(assignment.match_id, allocation.match_id.to_string());
    assert_eq!(assignment.players, ["7", "9"]);
    assert_eq!(
        assignment.teams,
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
    assert_eq!(server.state(), Wire::Allocated);
    assert_eq!(server.assignments(), std::slice::from_ref(&assignment));

    // Each player's own token lets them in, checked on the server alone.
    for player in ["7", "9"] {
        let join = server
            .verify_join(&allocation.join_tokens[player])
            .await
            .unwrap();
        assert_eq!(
            (join.match_id.as_str(), join.player.as_str()),
            (assignment.match_id.as_str(), player)
        );
    }

    server
        .report(&assignment)
        .place_team("red", 1)
        .place_team("blue", 2)
        .score("7", 30)
        .then_shutdown()
        .await
        .unwrap();
    assert_eq!(server.next_assignment().await.unwrap(), None);
    assert_eq!(server.state(), Wire::Shutdown);

    let [completed] = dispatched::<MatchCompleted>(&fakes).try_into().unwrap();
    assert_eq!(completed.game_match.id, allocation.match_id);
    assert_eq!(completed.game_match.state, MatchState::Completed);
    assert_eq!(
        *completed.result.placements,
        [
            Placement {
                player: "7".into(),
                place: 1
            },
            Placement {
                player: "9".into(),
                place: 2
            },
        ]
    );
    assert_eq!(completed.result.scores["7"], 30);
    let gone = cluster.row(server.id()).await;
    assert_eq!((gone.state, gone.matches), (ServerState::Shutdown, 0));

    // A retry after a lost answer changes nothing; nothing lands on the server after it.
    server
        .report(&assignment)
        .place_team("red", 1)
        .place_team("blue", 2)
        .then_shutdown()
        .await
        .unwrap();
    assert_eq!(dispatched::<MatchCompleted>(&fakes).len(), 1);
    assert!(dispatched::<MatchAbandoned>(&fakes).is_empty());
    assert!(allocate(&cluster).await.unwrap_err().is_no_server_ready());
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_server_whose_heartbeats_stop_is_swept_and_its_match_handed_back_once() {
    let cluster = cluster_of(1, fleets()).await;
    let url = cluster.serve().await;
    let fakes = cluster.fakes().await;
    let server = ready(&cluster, &url, "eu-slow").await;
    let allocation = allocate(&cluster).await.unwrap();

    // A minute and a second pass on the app's clock without a heartbeat.
    cluster.on(0, async || testing::sweep().await).await;
    assert!(dispatched::<MatchAbandoned>(&fakes).is_empty(), "not yet");
    cluster.app().travel(61.seconds());
    cluster.on(0, async || testing::sweep().await).await;
    cluster.on(0, async || testing::sweep().await).await;

    let [abandoned] = dispatched::<MatchAbandoned>(&fakes).try_into().unwrap();
    assert_eq!(abandoned.game_match.id, allocation.match_id);
    assert_eq!(abandoned.game_match.state, MatchState::Abandoned);
    assert_eq!(abandoned.reason, AbandonReason::ServerUnhealthy);
    assert_eq!(cluster.row(server.id()).await.state, ServerState::Unhealthy);

    // The server learns it on its next request: here a player's, for a match no heartbeat
    // brought.
    assert!(matches!(
        server.verify_join(&allocation.join_tokens["7"]).await,
        Err(ClientError::Gone)
    ));
    assert_eq!(server.state(), Wire::Unhealthy);
    assert!(matches!(
        server.next_assignment().await,
        Err(ClientError::Gone)
    ));
    let assignment = Assignment {
        match_id: allocation.match_id.to_string(),
        players: vec!["7".into(), "9".into()],
        teams: Vec::new(),
        session: serde_json::json!({}),
    };
    let late = server
        .report(&assignment)
        .place("7", 1)
        .place("9", 2)
        .await
        .unwrap_err();
    assert!(
        matches!(&late, ClientError::Refused { status: 409, code, .. } if code == "match_ended"),
        "{late:?}"
    );
    assert!(dispatched::<MatchCompleted>(&fakes).is_empty());

    // Registered again, it's a new server, and it takes the next match.
    let again = ready(&cluster, &url, "eu-slow").await;
    assert_ne!(again.id(), server.id());
    let next = allocate(&cluster).await.unwrap();
    assert_eq!(next.server_id.to_string(), again.id());
}

#[tokio::test]
async fn a_server_whose_key_is_revoked_finishes_its_match_then_is_shut_down() {
    let cluster = cluster_of(1, fleets()).await;
    let url = cluster.serve().await;
    let mut key = cluster
        .on(0, async || FleetKey::issue("eu-ranked").await.unwrap())
        .await;
    let server = MatchServer::register(
        Registration::new(&url, &key.plain_text)
            .address("203.0.113.7")
            .port("game", 7777),
    )
    .await
    .unwrap();
    server.ready().await.unwrap();
    let allocation = allocate(&cluster).await.unwrap();
    let assignment = tokio::time::timeout(Duration::from_secs(5), server.next_assignment())
        .await
        .expect("a heartbeat a second")
        .unwrap()
        .unwrap();

    let revoked = cluster
        .on(0, async || key.key.revoke().await.unwrap())
        .await;
    assert_eq!((revoked.draining, revoked.shut_down), (1, 0));
    // The next heartbeat says so; the match goes on, and its players still get in.
    tokio::time::timeout(Duration::from_secs(5), async {
        while server.state() != Wire::Draining {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("a heartbeat a second");
    assert_eq!(server.assignments(), std::slice::from_ref(&assignment));
    server
        .verify_join(&allocation.join_tokens["7"])
        .await
        .unwrap();
    assert!(
        allocate(&cluster).await.unwrap_err().is_no_server_ready(),
        "it takes no new match"
    );

    server
        .report(&assignment)
        .place_team("red", 1)
        .place_team("blue", 2)
        .await
        .unwrap();
    assert_eq!(server.state(), Wire::Shutdown);
    assert_eq!(server.next_assignment().await.unwrap(), None);
    let row = cluster.row(server.id()).await;
    assert_eq!((row.state, row.matches), (ServerState::Shutdown, 0));
}
