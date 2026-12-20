//! What `GameServer::register` checks and sends before the app answers; the app's own answers are
//! the app crate's `tests/client.rs`.

use laravel_game_server_client::prelude::*;

/// An API URL on a local port that nothing listens on.
fn nowhere() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}/game", listener.local_addr().unwrap())
}

/// A registration that `check` lets through, to `api_url`.
fn registration(api_url: &str) -> Registration {
    Registration::new(api_url, "01K7XRWX0E4CMFRGZ8F5T0XFJN|the fleet key")
        .address("203.0.113.7")
        .port("game", 7777)
}

#[tokio::test]
async fn a_registration_the_app_would_refuse_is_refused_before_anything_is_sent() {
    let url = nowhere();
    let many_ports = (0..16).fold(registration(&url), |registration, i| {
        registration.port(format!("p{i}"), 7000 + i)
    });
    let cases = [
        (
            Registration::new(&url, "key").port("game", 7777),
            "Registration::address(..) is required",
        ),
        (
            registration(&url).address(""),
            "Registration::address(\"\")",
        ),
        (
            registration(&url).address("203.0.113.7 "),
            "Registration::address(\"203.0.113.7 \")",
        ),
        (
            registration(&url).address("a".repeat(254)),
            "isn't a host name or an IP address",
        ),
        (
            Registration::new(&url, "key").address("203.0.113.7"),
            "has 0 ports: give 1 to 16",
        ),
        (many_ports, "has 17 ports: give 1 to 16"),
        (
            registration(&url).port("Voice", 7778),
            "Registration::port(\"Voice\", 7778)",
        ),
        (
            registration(&url).port("voice", 0),
            "Registration::port(\"voice\", 0)",
        ),
        (registration(&url).capacity(0), "Registration::capacity(0)"),
        (
            registration(&url).capacity(101),
            "Registration::capacity(101)",
        ),
        (
            registration("app.example.com/game"),
            "Registration::new(\"app.example.com/game\", ..)",
        ),
        (
            registration("ftp://app.example.com/game"),
            "such as https://app.example.com/game",
        ),
    ];
    for (registration, expected) in cases {
        match GameServer::register(registration).await {
            Err(Error::Invalid(message)) => assert!(message.contains(expected), "{message}"),
            other => panic!("{expected}: {other:?}"),
        }
    }

    // Each limit itself goes on to the app, which isn't there.
    let sixteen_ports = (0..15).fold(registration(&url), |registration, i| {
        registration.port(format!("p{i}"), 7000 + i)
    });
    for registration in [
        registration(&url).address("a".repeat(253)),
        registration(&url).capacity(100),
        sixteen_ports,
        registration(&format!("{url}/")).port("a-1", 65535),
    ] {
        let result = GameServer::register(registration).await;
        assert!(matches!(result, Err(Error::Http(_))), "{result:?}");
    }
}

/// A one-request HTTP server on a local port: it answers `answer` and hands back the request's
/// head, lower-cased.
fn answering(answer: String) -> (u16, std::thread::JoinHandle<String>) {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() == 1 {
            head.push(byte[0]);
        }
        stream.write_all(answer.as_bytes()).unwrap();
        String::from_utf8(head).unwrap().to_lowercase()
    });
    (port, served)
}

#[tokio::test]
async fn a_redirect_to_another_host_doesnt_take_the_fleet_key_along() {
    let (elsewhere, seen_elsewhere) =
        answering("HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\n\r\n".to_owned());
    let (app, seen_by_app) = answering(format!(
        "HTTP/1.1 307 Temporary Redirect\r\nlocation: http://127.0.0.1:{elsewhere}/game/servers\r\ncontent-length: 0\r\n\r\n"
    ));

    let error = GameServer::register(registration(&format!("http://127.0.0.1:{app}/game")))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Http(_)), "{error:?}");
    let (seen_by_app, seen_elsewhere) =
        (seen_by_app.join().unwrap(), seen_elsewhere.join().unwrap());
    assert!(
        seen_by_app.contains("authorization: bearer 01k7xrwx0e4cmfrgz8f5t0xfjn|the fleet key"),
        "{seen_by_app}"
    );
    assert!(
        seen_elsewhere.starts_with("post /game/servers"),
        "{seen_elsewhere}"
    );
    assert!(
        !seen_elsewhere.contains("authorization"),
        "{seen_elsewhere}"
    );
    assert!(
        !seen_elsewhere.contains("the fleet key"),
        "{seen_elsewhere}"
    );
}

#[tokio::test]
async fn a_server_speaks_https_without_installing_a_provider_for_the_process() {
    for url in [nowhere(), nowhere().replace("http:", "https:")] {
        let error = GameServer::register(registration(&url)).await.unwrap_err();
        assert!(matches!(error, Error::Http(_)), "{error:?}");
        assert!(error.to_string().contains("Check the API URL"), "{error}");
        assert!(!error.to_string().contains("the fleet key"), "{error}");
    }
    assert!(
        rustls::crypto::CryptoProvider::get_default().is_none(),
        "the game installs its own, if it wants one"
    );
}
