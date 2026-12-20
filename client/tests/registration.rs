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
        (
            registration("http://app.example.com/game"),
            "is http:// to another machine",
        ),
        (
            registration(&url.replace("127.0.0.1", "0.0.0.0")),
            "or call .allow_insecure_http() on a network you trust",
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
        registration(&url.replace("127.0.0.1", "localhost")),
        registration(&url.replace("127.0.0.1", "[::1]")),
        registration(&url.replace("127.0.0.1", "0.0.0.0")).allow_insecure_http(),
    ] {
        let result = GameServer::register(registration).await;
        assert!(
            matches!(result, Err(Error::Http { status: None, .. })),
            "{result:?}"
        );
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
async fn a_redirect_isnt_followed_so_the_fleet_key_goes_nowhere_else() {
    let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    elsewhere.set_nonblocking(true).unwrap();
    let (app, seen_by_app) = answering(format!(
        "HTTP/1.1 307 Temporary Redirect\r\nlocation: http://{}/game/servers\r\ncontent-length: 0\r\n\r\n",
        elsewhere.local_addr().unwrap()
    ));

    let url = format!("http://127.0.0.1:{app}/game");
    let error = GameServer::register(registration(&url)).await.unwrap_err();
    assert!(
        matches!(&error, Error::Http { url: at, status: Some(307), .. } if *at == format!("{url}/servers")),
        "{error:?}"
    );
    assert!(!error.to_string().contains("the fleet key"), "{error}");
    assert!(
        seen_by_app
            .join()
            .unwrap()
            .contains("authorization: bearer 01k7xrwx0e4cmfrgz8f5t0xfjn|the fleet key")
    );
    assert_eq!(
        elsewhere.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "nothing went to the redirect's host"
    );
}

#[tokio::test]
async fn an_api_url_without_game_server_path_says_so() {
    let (app, _) = answering(
        "HTTP/1.1 404 Not Found\r\ncontent-type: text/html\r\ncontent-length: 9\r\n\r\nNot Found"
            .to_owned(),
    );

    let error = GameServer::register(registration(&format!("http://127.0.0.1:{app}")))
        .await
        .unwrap_err();

    assert!(
        matches!(
            error,
            Error::Http {
                status: Some(404),
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        format!(
            "The app's API isn't at http://127.0.0.1:{app}/servers (404): give Registration::new(..) the app's URL and GAME_SERVER_PATH, /game unless it's set, such as https://app.example.com/game"
        )
    );
}

/// A game's own reqwest with no TLS feature, in the same build as the crate, as a match server
/// that calls another HTTP service has: cargo unifies a crate's features across the build, so the
/// client crate mustn't turn on any of reqwest's.
#[tokio::test]
async fn a_games_own_plain_reqwest_client_works_beside_the_crate() {
    let (port, served) = answering("HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok".to_owned());

    let client = reqwest::Client::new();
    let answer = client
        .get(format!("http://127.0.0.1:{port}/up"))
        .send()
        .await
        .unwrap();

    assert_eq!(answer.status(), 200);
    assert_eq!(answer.text().await.unwrap(), "ok");
    assert!(served.join().unwrap().starts_with("get /up"));
}

#[tokio::test]
async fn a_server_speaks_https_without_installing_a_provider_for_the_process() {
    for url in [nowhere(), nowhere().replace("http:", "https:")] {
        let error = GameServer::register(registration(&url)).await.unwrap_err();
        assert!(
            matches!(error, Error::Http { status: None, .. }),
            "{error:?}"
        );
        assert!(error.to_string().contains("Check the API URL"), "{error}");
        assert!(!error.to_string().contains("the fleet key"), "{error}");
    }
    assert!(
        rustls::crypto::CryptoProvider::get_default().is_none(),
        "the game installs its own, if it wants one"
    );
}
