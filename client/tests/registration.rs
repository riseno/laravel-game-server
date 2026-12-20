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

#[tokio::test]
async fn a_server_speaks_https_on_ring_without_installing_a_provider_for_the_process() {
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
