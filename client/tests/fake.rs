//! A match server's life against the fake app: the same code as against the real one, above the
//! HTTP layer.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use laravel_game_server_client::prelude::*;
use laravel_game_server_client::protocol::{Placement, ReportRequest, Team};
use serde_json::json;
use tokio::time::timeout;

/// `Err(Error::Refused { status, code, message })`, the app's refusal.
fn refused<T: std::fmt::Debug>(result: Result<T, Error>) -> (u16, String, String) {
    match result {
        Err(Error::Refused {
            status,
            code,
            message,
        }) => (status, code, message),
        other => panic!("not a refusal: {other:?}"),
    }
}

#[tokio::test]
async fn an_assignment_arrives_once_on_next_assignment() {
    let (server, app) = GameServer::fake();
    assert_eq!(server.state(), ServerState::Ready);
    assert_eq!(server.id().len(), 26);
    let first = app.assign(
        Assignment::new(["7", "9"])
            .team("red", ["7"])
            .team("blue", ["9"])
            .session(json!({"map": "dust"})),
    );
    let second = app.assign(Assignment::new(["4"]));

    assert_eq!(server.next_assignment().await.unwrap(), Some(first.clone()));
    assert_eq!(
        server.next_assignment().await.unwrap(),
        Some(second.clone())
    );
    assert_eq!(server.assignments(), [first, second]);
    assert_eq!(server.state(), ServerState::Allocated);
    // The heartbeats keep listing both, and neither comes again.
    assert!(
        timeout(Duration::from_millis(100), server.next_assignment())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_player_who_arrives_before_their_matchs_heartbeat_is_let_in() {
    let (server, app) = GameServer::fake();
    let assignment = app.assign(Assignment::new(["7", "9"]));
    assert!(
        server.assignments().is_empty(),
        "no heartbeat brought it yet"
    );

    let join = server
        .verify_join(&app.join_token(&assignment.match_id, "9"))
        .await
        .unwrap();
    assert_eq!(join.match_id, assignment.match_id);
    assert_eq!(join.player, "9");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!((now + 299..=now + 300).contains(&join.expires_at));
    assert_eq!(server.assignments(), std::slice::from_ref(&assignment));
    // The heartbeat it sent brought the match: the game still gets it, once.
    assert_eq!(server.next_assignment().await.unwrap(), Some(assignment));
}

#[tokio::test]
async fn a_forged_expired_or_other_matchs_token_is_refused() {
    let (server, app) = GameServer::fake();
    let (_, other_app) = GameServer::fake();
    let assignment = app.assign(Assignment::new(["7"]));

    let forged = other_app.join_token(&assignment.match_id, "7");
    for token in [forged.as_str(), "not a token", ""] {
        assert!(
            matches!(
                server.verify_join(token).await,
                Err(Error::InvalidJoinToken)
            ),
            "{token}"
        );
    }
    assert!(matches!(
        server.verify_join(&app.expired_join_token(&assignment.match_id, "7")).await,
        Err(Error::JoinTokenExpired { match_id, player }) if match_id == assignment.match_id && player == "7"
    ));
    let elsewhere = Assignment::new(["7"]);
    assert!(matches!(
        server.verify_join(&app.join_token(&elsewhere.match_id, "7")).await,
        Err(Error::UnknownMatch { match_id }) if match_id == elsewhere.match_id
    ));

    // A match the server reported is no longer one of its own.
    let token = app.join_token(&assignment.match_id, "7");
    assert_eq!(server.verify_join(&token).await.unwrap().player, "7");
    server.report(&assignment).place("7", 1).await.unwrap();
    assert!(server.assignments().is_empty());
    assert!(matches!(
        server.verify_join(&token).await,
        Err(Error::UnknownMatch { match_id }) if match_id == assignment.match_id
    ));
}

#[tokio::test]
async fn a_report_places_each_teams_players_and_is_kept_once() {
    let (server, app) = GameServer::fake();
    let assignment = app.assign(
        Assignment::new(["7", "4", "9"])
            .team("red", ["7", "4"])
            .team("blue", ["9"]),
    );
    assert_eq!(
        server.next_assignment().await.unwrap(),
        Some(assignment.clone())
    );

    server
        .report(&assignment)
        .place_team("red", 1)
        .place_team("blue", 2)
        .score("7", 30)
        .score("9", -5)
        .stats(json!({"rounds": 12}))
        .await
        .unwrap();
    let report = ReportRequest {
        placements: vec![
            Placement {
                player: "7".into(),
                place: 1,
            },
            Placement {
                player: "4".into(),
                place: 1,
            },
            Placement {
                player: "9".into(),
                place: 2,
            },
        ],
        scores: [("7".to_owned(), 30), ("9".to_owned(), -5)].into(),
        stats: json!({"rounds": 12}),
        then_shutdown: false,
    };
    assert_eq!(app.report(&assignment.match_id), Some(report.clone()));
    assert!(server.assignments().is_empty());
    assert_eq!(
        server.state(),
        ServerState::Ready,
        "ready again at its last match"
    );

    // Sent again, with another body: done already, and the first one stays.
    server
        .report(&assignment)
        .place_team("red", 2)
        .place_team("blue", 1)
        .await
        .unwrap();
    assert_eq!(app.report(&assignment.match_id), Some(report));

    let error = server
        .report(&assignment)
        .place_team("green", 1)
        .place_team("blue", 2)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Invalid(message) if message.contains(r#""green""#) && message.contains(r#"["red", "blue"]"#)),
        "{error}"
    );
}

#[tokio::test]
async fn a_report_the_app_would_refuse_is_refused_before_its_sent() {
    let (server, app) = GameServer::fake();
    let assignment = app.assign(Assignment::new(["7", "9"]));
    let report = || server.report(&assignment);
    let cases = [
        (report().place("7", 1), r#"doesn't place "9""#),
        (
            report().place("7", 1).place("9", 2).place("4", 3),
            r#"places "4", who isn't one of the match's players"#,
        ),
        (
            report().place("7", 1).place("7", 2).place("9", 3),
            r#"places "7" twice"#,
        ),
        (report().place("7", 0).place("9", 1), r#"places "7" at 0"#),
        (
            report().place("7", 1).place("9", 2).score("4", 3),
            r#"scores "4", who isn't one of the match's players"#,
        ),
        (
            report()
                .place("7", 1)
                .place("9", 2)
                .stats(json!({"pad": "x".repeat(16_375)})),
            "has stats of 16385 bytes as JSON",
        ),
    ];
    for (pending, expected) in cases {
        match pending.await {
            Err(Error::Invalid(message)) => assert!(
                message.starts_with(&format!("report(..) of match {} ", assignment.match_id))
                    && message.contains(expected),
                "{message}"
            ),
            other => panic!("{expected}: {other:?}"),
        }
    }
    assert_eq!(app.report(&assignment.match_id), None);
    assert_eq!(
        server.next_assignment().await.unwrap(),
        Some(assignment.clone())
    );

    let (status, code, _) = refused(server.report(&Assignment::new(["7"])).place("7", 1).await);
    assert_eq!((status, code.as_str()), (404, "unknown_match"));

    // Each limit itself is taken: a tie, a negative score, and 16 KB of stats.
    report()
        .place("7", 1)
        .place("9", 1)
        .score("9", -1)
        .stats(json!({"pad": "x".repeat(16_374)}))
        .await
        .unwrap();
    assert_eq!(
        app.report(&assignment.match_id).unwrap().placements[1].place,
        1
    );
}

#[tokio::test]
async fn then_shutdown_takes_the_server_out_with_its_report() {
    let (server, app) = GameServer::fake();
    let first = app.assign(Assignment::new(["7"]));
    let second = app.assign(Assignment::new(["9"]));
    assert_eq!(server.next_assignment().await.unwrap(), Some(first.clone()));
    assert_eq!(
        server.next_assignment().await.unwrap(),
        Some(second.clone())
    );
    let waiting = tokio::spawn({
        let server = server.clone();
        async move { server.next_assignment().await }
    });
    tokio::task::yield_now().await;

    server
        .report(&first)
        .place("7", 1)
        .then_shutdown()
        .await
        .unwrap();
    assert_eq!(waiting.await.unwrap().unwrap(), None);
    assert_eq!(server.next_assignment().await.unwrap(), None);
    assert_eq!(server.state(), ServerState::Shutdown);
    assert!(server.assignments().is_empty());
    assert!(app.report(&first.match_id).unwrap().then_shutdown);

    // The other match was handed back; a retry of the last report is still done.
    let (status, code, _) = refused(server.report(&second).place("9", 1).await);
    assert_eq!((status, code.as_str()), (409, "match_ended"));
    server
        .report(&first)
        .place("7", 1)
        .then_shutdown()
        .await
        .unwrap();
    assert!(matches!(server.ready().await, Err(Error::ShutDown)));
    assert!(matches!(
        server
            .verify_join(&app.join_token(&first.match_id, "7"))
            .await,
        Err(Error::ShutDown)
    ));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_server_the_app_took_out_is_gone() {
    let (server, app) = GameServer::fake();
    let assignment = app.assign(Assignment::new(["7"]));
    assert_eq!(
        server.next_assignment().await.unwrap(),
        Some(assignment.clone())
    );

    app.take_out();
    assert!(matches!(server.next_assignment().await, Err(Error::Gone)));
    assert_eq!(server.state(), ServerState::Unhealthy);
    assert!(server.assignments().is_empty());
    assert!(matches!(server.ready().await, Err(Error::Gone)));
    assert!(matches!(
        server
            .verify_join(&app.join_token(&assignment.match_id, "7"))
            .await,
        Err(Error::Gone)
    ));
    assert!(matches!(server.shutdown().await, Err(Error::Gone)));
    let (status, code, _) = refused(server.report(&assignment).place("7", 1).await);
    assert_eq!((status, code.as_str()), (409, "match_ended"));
}

#[tokio::test]
async fn a_server_whose_key_is_revoked_drains_and_shuts_down_with_its_last_match() {
    let (server, app) = GameServer::fake();
    let first = app.assign(Assignment::new(["7"]));
    let second = app.assign(Assignment::new(["9"]));
    for assignment in [&first, &second] {
        assert_eq!(
            server.next_assignment().await.unwrap().as_ref(),
            Some(assignment)
        );
    }

    app.drain();
    timeout(Duration::from_secs(1), async {
        while server.state() != ServerState::Draining {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("draining on the next heartbeat");
    server
        .verify_join(&app.join_token(&second.match_id, "9"))
        .await
        .unwrap();
    server.report(&first).place("7", 1).await.unwrap();
    assert_eq!(server.state(), ServerState::Draining, "a match to go");
    server.report(&second).place("9", 1).await.unwrap();
    assert_eq!(server.state(), ServerState::Shutdown);
    assert_eq!(server.next_assignment().await.unwrap(), None);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(server.state(), ServerState::Shutdown, "as the app has it");

    // A server with no match shuts down at once; `drain_now` hands its matches back.
    let (idle, idle_app) = GameServer::fake();
    idle_app.drain();
    assert_eq!(idle.next_assignment().await.unwrap(), None);
    let (busy, busy_app) = GameServer::fake();
    let abandoned = busy_app.assign(Assignment::new(["7"]));
    assert!(busy.next_assignment().await.unwrap().is_some());
    busy_app.drain_now();
    assert_eq!(busy.next_assignment().await.unwrap(), None);
    assert_eq!(busy.state(), ServerState::Shutdown);
    let (status, code, _) = refused(busy.report(&abandoned).place("7", 1).await);
    assert_eq!((status, code.as_str()), (409, "match_ended"));
}

#[tokio::test]
async fn a_server_that_shut_down_takes_no_more_matches() {
    let (server, app) = GameServer::fake();
    let assignment = app.assign(Assignment::new(["7"]));
    assert_eq!(
        server.next_assignment().await.unwrap(),
        Some(assignment.clone())
    );

    server.shutdown().await.unwrap();
    assert_eq!(server.state(), ServerState::Shutdown);
    assert!(server.assignments().is_empty());
    assert_eq!(server.next_assignment().await.unwrap(), None);
    assert!(matches!(server.ready().await, Err(Error::ShutDown)));
    assert!(matches!(
        server
            .verify_join(&app.join_token(&assignment.match_id, "7"))
            .await,
        Err(Error::ShutDown)
    ));
    server.shutdown().await.unwrap();
    let (status, code, _) = refused(server.report(&assignment).place("7", 1).await);
    assert_eq!((status, code.as_str()), (409, "match_ended"));
}

#[tokio::test]
async fn an_assignment_for_a_test_is_a_match_as_the_app_allocates_one() {
    let (a, b) = (Assignment::new(["7"]), Assignment::new([7]));
    assert_ne!(a.match_id, b.match_id);
    for id in [&a.match_id, &b.match_id] {
        assert_eq!(id.len(), 26);
        assert!(
            id.bytes()
                .all(|byte| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&byte)),
            "{id}"
        );
    }
    assert_eq!(b.players, ["7"]);
    assert_eq!(a.session, json!({}));

    let teams = Assignment::new(["7"])
        .team("red", ["7", "9"])
        .team("blue", [4]);
    assert_eq!(teams.players, ["7", "9", "4"]);
    assert_eq!(
        teams.teams,
        [
            Team {
                name: "red".into(),
                players: vec!["7".into(), "9".into()]
            },
            Team {
                name: "blue".into(),
                players: vec!["4".into()]
            },
        ]
    );
}
