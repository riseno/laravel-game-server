//! The match server's handle on the app: registration, heartbeats, assignments, join tokens,
//! reports and shutdown.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime};

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::header::{AUTHORIZATION, CONTENT_TYPE};
use hyper::{Method, Request, StatusCode};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use rustls_platform_verifier::BuilderVerifierExt;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::Notify;
use tokio::time::{Instant, MissedTickBehavior};
use url::Url;

use crate::protocol::{
    Assignment, Data, ErrorBody, Registered, ReportRequest, Reported, ServerState, ServerStatus,
};
use crate::testing::FakeApp;
use crate::{Error, Join, JoinToken, PendingReport, Registration};

/// How long a request to the app may take.
const TIMEOUT: Duration = Duration::from_secs(10);

/// The least time between two heartbeats that `verify_join` sends for a match the server doesn't
/// know yet, so a player replaying an old token can't spend the server's request limit.
const SPACING: Duration = Duration::from_secs(1);

/// A registered match server. [`register`](Self::register) starts its heartbeats on a tokio task,
/// which runs until [`shutdown`](Self::shutdown) or until the app takes the server out. Clones
/// share the one registration, so the game's tasks can each hold one.
///
/// ```no_run
/// use laravel_game_server_client::prelude::*;
///
/// # async fn example(fleet_key: String, token: String) -> Result<(), laravel_game_server_client::Error> {
/// let server = GameServer::register(
///     Registration::new("https://app.example.com/game", fleet_key).address("203.0.113.7").port("game", 7777),
/// )
/// .await?;
/// server.ready().await?;
/// while let Some(assignment) = server.next_assignment().await? {
///     let join = server.verify_join(&token).await?;
///     server.report(&assignment).place(&join.player, 1).await?;
/// }
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct GameServer {
    inner: Arc<Inner>,
}

struct Inner {
    id: String,
    signing_secret: String,
    transport: Transport,
    live: Mutex<Live>,
    /// Wakes `next_assignment` when an answer changed the queue or the state.
    changed: Notify,
    /// Held while the server asks the app for its status, so the answers apply in the order they
    /// were asked for.
    asked: tokio::sync::Mutex<Asked>,
}

/// When the server last asked the app for its status.
struct Asked {
    /// For the answer applied last.
    status: Instant,
    /// For `verify_join`, last.
    extra: Option<Instant>,
}

/// The server as the app last answered.
struct Live {
    state: ServerState,
    assignments: Vec<Assignment>,
    /// The matches `next_assignment` hasn't handed out yet, oldest first.
    queue: VecDeque<Assignment>,
}

/// A call that the app answers with the server's status.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Call {
    Ready,
    Heartbeat,
    Deregister,
}

/// How the server reaches the app: over HTTP, or in memory to the fake.
pub(crate) enum Transport {
    /// Boxed: hyper's client is large, and the fake's handle small.
    Http(Box<Http>),
    Fake(FakeApp),
}

/// The app's API, with the server's token.
pub(crate) struct Http {
    client: Client,
    api_url: Url,
    id: String,
    token: String,
}

/// HTTP/1.1, and HTTPS on rustls.
type Client = hyper_util::client::legacy::Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

impl GameServer {
    /// Register with the app as a server of the fleet key's fleet, then send heartbeats in the
    /// background, every period the app gave. The server is `registering` until
    /// [`ready`](Self::ready).
    ///
    /// ```no_run
    /// use laravel_game_server_client::prelude::*;
    ///
    /// # async fn example() -> Result<(), laravel_game_server_client::Error> {
    /// let fleet_key = std::env::var("FLEET_KEY").unwrap();
    /// let server = GameServer::register(
    ///     Registration::new("https://app.example.com/game", fleet_key)
    ///         .address("203.0.113.7")
    ///         .port("game", 7777)
    ///         .label("version", "1.4.2")
    ///         .capacity(2),
    /// )
    /// .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a registration the app would refuse (no address or port, or a
    /// capacity out of range), [`Error::Refused`] when the app refuses it (such as
    /// `unknown_fleet_key`), and [`Error::Http`] when it can't be reached.
    pub async fn register(registration: Registration) -> Result<Self, Error> {
        let (api_url, body) = registration.check()?;
        let client = client()?;
        let url = path(&api_url, &["servers"]);
        let (status, answer) = send(
            &client,
            Method::POST,
            &url,
            &registration.fleet_key,
            Some(&body),
        )
        .await?;
        let registered: Registered = read(&url, status, &answer)?;
        let every = Duration::from_secs(registered.heartbeat_seconds.max(1).into());
        let http = Http {
            client,
            api_url,
            id: registered.id.clone(),
            token: registered.token,
        };
        Ok(Self::start(
            registered.id,
            registered.signing_secret,
            registered.state,
            Transport::Http(Box::new(http)),
            every,
        ))
    }

    /// A server that `transport` reaches, beating every `every` from now on.
    pub(crate) fn start(
        id: String,
        signing_secret: String,
        state: ServerState,
        transport: Transport,
        every: Duration,
    ) -> Self {
        let inner = Arc::new(Inner {
            id,
            signing_secret,
            transport,
            live: Mutex::new(Live {
                state,
                assignments: Vec::new(),
                queue: VecDeque::new(),
            }),
            changed: Notify::new(),
            asked: tokio::sync::Mutex::new(Asked {
                status: Instant::now(),
                extra: None,
            }),
        });
        tokio::spawn(heartbeats(Arc::downgrade(&inner), every));
        Self { inner }
    }

    /// The server's id, as the app gave it.
    ///
    /// ```no_run
    /// # fn example(server: laravel_game_server_client::GameServer) {
    /// println!("registered as {}", server.id());
    /// # }
    /// ```
    #[must_use]
    pub fn id(&self) -> &str {
        &self.inner.id
    }

    /// The server's state, as the app last answered: `registering` until `ready`, `ready` or
    /// `allocated` while it's live, then `shutdown` or `unhealthy`.
    ///
    /// ```no_run
    /// # fn example(server: laravel_game_server_client::GameServer) {
    /// if !server.state().is_live() { /* register again */ }
    /// # }
    /// ```
    #[must_use]
    pub fn state(&self) -> ServerState {
        self.inner.live().state
    }

    /// Tell the app the server can take a match.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer) -> Result<(), laravel_game_server_client::Error> {
    /// // Load the map and the assets, then:
    /// server.ready().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Gone`] when the app took the server out, [`Error::ShutDown`] after a shutdown,
    /// [`Error::Refused`] when the app refuses the request, and [`Error::Http`] when it can't be
    /// reached.
    pub async fn ready(&self) -> Result<(), Error> {
        self.status(Call::Ready, None).await?;
        self.check()
    }

    /// The next match the app allocated here, once a heartbeat brings it, each match once;
    /// `Ok(None)` once the server shut down.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer) -> Result<(), laravel_game_server_client::Error> {
    /// while let Some(assignment) = server.next_assignment().await? {
    ///     // Start assignment.match_id with assignment.players and assignment.session.
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Gone`] when the app took the server out: register again.
    pub async fn next_assignment(&self) -> Result<Option<Assignment>, Error> {
        loop {
            let changed = self.inner.changed.notified();
            {
                let mut live = self.inner.live();
                if let Some(assignment) = live.queue.pop_front() {
                    return Ok(Some(assignment));
                }
                if live.state == ServerState::Shutdown {
                    return Ok(None);
                }
                if !live.state.is_live() {
                    return Err(Error::Gone);
                }
            }
            changed.await;
        }
    }

    /// The matches the server has now, as the app last answered, oldest first.
    ///
    /// ```no_run
    /// # fn example(server: laravel_game_server_client::GameServer) {
    /// let players: usize = server.assignments().iter().map(|assignment| assignment.players.len()).sum();
    /// # }
    /// ```
    #[must_use]
    pub fn assignments(&self) -> Vec<Assignment> {
        self.inner.live().assignments.clone()
    }

    /// The claims of a player's join token, checked locally: this server's secret signed it, it
    /// hasn't expired, and its match is one of this server's. For a match it doesn't know yet, as
    /// when a player arrives before the heartbeat that brings their match, it sends a heartbeat at
    /// once and looks again; players who arrive together share it, and such heartbeats are a
    /// second apart at least.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, token: &str) -> Result<(), laravel_game_server_client::Error> {
    /// let join = server.verify_join(token).await?;
    /// // Let join.player into join.match_id.
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::InvalidJoinToken`], [`Error::JoinTokenExpired`] and [`Error::UnknownMatch`];
    /// [`Error::Gone`] or [`Error::ShutDown`] once the server is out; and the errors of a
    /// heartbeat, for a match it doesn't know yet.
    pub async fn verify_join(&self, token: &str) -> Result<Join, Error> {
        let arrived = Instant::now();
        self.check()?;
        let join = JoinToken::verify(&self.inner.signing_secret, token, SystemTime::now())?;
        if !self.has(&join.match_id) {
            self.status(Call::Heartbeat, Some(arrived)).await?;
            self.check()?;
            if !self.has(&join.match_id) {
                return Err(Error::UnknownMatch {
                    match_id: join.match_id,
                });
            }
        }
        Ok(join)
    }

    /// Report `assignment`'s result: chain the placements, scores and stats, then await it. Safe
    /// to retry: the app applies a match's result once.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, assignment: laravel_game_server_client::protocol::Assignment) -> Result<(), laravel_game_server_client::Error> {
    /// server.report(&assignment).place("7", 1).place("9", 2).score("7", 30).await?;
    /// # Ok(()) }
    /// ```
    pub fn report(&self, assignment: &Assignment) -> PendingReport {
        PendingReport::new(self.clone(), assignment)
    }

    /// Deregister, and stop the heartbeats. The app hands back any match the server still had.
    /// A second call, or a retry after a lost answer, is `Ok` too.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer) -> Result<(), laravel_game_server_client::Error> {
    /// // On SIGTERM:
    /// server.shutdown().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Gone`] when the app took the server out first, [`Error::Refused`] when it
    /// refuses the request, and [`Error::Http`] when it can't be reached.
    pub async fn shutdown(&self) -> Result<(), Error> {
        match self
            .status(Call::Deregister, None)
            .await
            .and_then(|()| self.check())
        {
            Ok(()) | Err(Error::ShutDown) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Send the report's body, then take the match off the server, as the app has: the server is
    /// `ready` again at its last match (`shutdown` if it was draining), and `shutdown` with
    /// `then_shutdown`. It waits its turn with the heartbeats, so an answer from before the report
    /// can't bring the match back.
    pub(crate) async fn send_report(
        &self,
        match_id: &str,
        report: &ReportRequest,
    ) -> Result<(), Error> {
        let _asked = self.inner.asked.lock().await;
        self.inner.transport.report(match_id, report).await?;
        let (state, matches) = {
            let live = self.inner.live();
            let matches: Vec<Assignment> = live
                .assignments
                .iter()
                .filter(|assignment| assignment.match_id != match_id)
                .cloned()
                .collect();
            (live.state, matches)
        };
        let state = match state {
            _ if report.then_shutdown => ServerState::Shutdown,
            ServerState::Allocated if matches.is_empty() => ServerState::Ready,
            ServerState::Draining if matches.is_empty() => ServerState::Shutdown,
            state => state,
        };
        self.apply(ServerStatus { state, matches });
        Ok(())
    }

    /// Ask the app for the server's status with `call`, and take its answer in. With
    /// `fresh_after`, for `verify_join`, an answer asked for since then is enough: if one came in
    /// while this waited its turn, nothing is sent; else it goes out `SPACING` after the last one
    /// `verify_join` sent.
    async fn status(&self, call: Call, fresh_after: Option<Instant>) -> Result<(), Error> {
        let mut asked = self.inner.asked.lock().await;
        if let Some(since) = fresh_after {
            if asked.status >= since {
                return Ok(());
            }
            if let Some(extra) = asked.extra {
                tokio::time::sleep_until(extra + SPACING).await;
            }
        }
        self.check()?;
        let at = Instant::now();
        if fresh_after.is_some() {
            asked.extra = Some(at);
        }
        let status = self.inner.transport.status(call).await?;
        asked.status = at;
        self.apply(status);
        Ok(())
    }

    /// Take in the app's answer: matches it hasn't seen join the queue, once; ones that ended
    /// leave it. A server that isn't live has no matches.
    fn apply(&self, status: ServerStatus) {
        let mut live = self.inner.live();
        let matches = if status.state.is_live() {
            status.matches
        } else {
            Vec::new()
        };
        for assignment in &matches {
            if !live
                .assignments
                .iter()
                .any(|known| known.match_id == assignment.match_id)
            {
                live.queue.push_back(assignment.clone());
            }
        }
        live.queue.retain(|queued| {
            matches
                .iter()
                .any(|assignment| assignment.match_id == queued.match_id)
        });
        live.assignments = matches;
        live.state = status.state;
        drop(live);
        self.inner.changed.notify_waiters();
    }

    /// `Ok` while the server is live; else why not.
    fn check(&self) -> Result<(), Error> {
        match self.state() {
            state if state.is_live() => Ok(()),
            ServerState::Shutdown => Err(Error::ShutDown),
            _ => Err(Error::Gone),
        }
    }

    /// Whether `match_id` is one of the server's matches.
    fn has(&self, match_id: &str) -> bool {
        self.inner
            .live()
            .assignments
            .iter()
            .any(|assignment| assignment.match_id == match_id)
    }
}

impl Inner {
    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for GameServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let app = match &self.inner.transport {
            Transport::Http(http) => http.api_url.as_str(),
            Transport::Fake(_) => "fake",
        };
        let live = self.inner.live();
        formatter
            .debug_struct("GameServer")
            .field("id", &self.inner.id)
            .field("app", &app)
            .field("token", &"[hidden]")
            .field("signing_secret", &"[hidden]")
            .field("state", &live.state)
            .field("assignments", &live.assignments)
            .finish()
    }
}

/// The heartbeats, every `every`, until the server is out or its last clone is dropped. A failed
/// one is logged, and the next tick sends another: the app's sweeper is the only judge of health.
async fn heartbeats(server: Weak<Inner>, every: Duration) {
    let mut ticks = tokio::time::interval_at(Instant::now() + every, every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let Some(inner) = server.upgrade() else {
            return;
        };
        let server = GameServer { inner };
        let beat = server.status(Call::Heartbeat, None).await;
        match beat.and_then(|()| server.check()) {
            Ok(()) => {}
            Err(Error::ShutDown) => return,
            Err(Error::Gone) => {
                tracing::warn!(
                    server = server.id(),
                    "The app took this server out (it missed its heartbeats): the heartbeats stopped; register again"
                );
                return;
            }
            Err(error) => tracing::warn!(
                server = server.id(),
                %error,
                "A heartbeat failed: the next one goes out in {} s",
                every.as_secs_f32()
            ),
        }
    }
}

impl Transport {
    async fn status(&self, call: Call) -> Result<ServerStatus, Error> {
        match self {
            Self::Http(http) => http.status(call).await,
            Self::Fake(app) => app.on_status(call),
        }
    }

    async fn report(&self, match_id: &str, report: &ReportRequest) -> Result<Reported, Error> {
        match self {
            Self::Http(http) => http.report(match_id, report).await,
            Self::Fake(app) => app.on_report(match_id, report),
        }
    }
}

impl Http {
    /// The app's answer to `call`. Its `410` is the status of a server that isn't live, with the
    /// state the refusal names.
    async fn status(&self, call: Call) -> Result<ServerStatus, Error> {
        let server = |route: &str| path(&self.api_url, &["servers", &self.id, route]);
        let (method, url) = match call {
            Call::Ready => (Method::POST, server("ready")),
            Call::Heartbeat => (Method::POST, server("heartbeat")),
            Call::Deregister => (Method::DELETE, path(&self.api_url, &["servers", &self.id])),
        };
        let body = (method == Method::POST).then(|| serde_json::json!({}));
        let (status, answer) = send(&self.client, method, &url, &self.token, body.as_ref()).await?;
        if status == StatusCode::GONE {
            let state = serde_json::from_slice::<ErrorBody>(&answer)
                .ok()
                .and_then(|body| body.fields.get("state").cloned())
                .and_then(|state| serde_json::from_value(state).ok())
                .unwrap_or(ServerState::Unhealthy);
            return Ok(ServerStatus {
                state,
                matches: Vec::new(),
            });
        }
        read(&url, status, &answer)
    }

    async fn report(&self, match_id: &str, report: &ReportRequest) -> Result<Reported, Error> {
        let url = path(&self.api_url, &["matches", match_id, "result"]);
        let (status, answer) =
            send(&self.client, Method::POST, &url, &self.token, Some(report)).await?;
        read(&url, status, &answer)
    }
}

/// The HTTP client: rustls on the crate's provider and the platform's roots, given to this
/// connector rather than installed for the whole process, where the game may install its own.
fn client() -> Result<Client, Error> {
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()
        .and_then(BuilderVerifierExt::with_platform_verifier)
        .map_err(|error| {
            Error::Invalid(format!(
                "The app's HTTPS certificate can't be checked on this machine ({error}): install its CA certificates, such as the ca-certificates package, in the match server's image"
            ))
        })?
        .with_no_client_auth();
    let connector = HttpsConnectorBuilder::new()
        .with_tls_config(tls)
        .https_or_http()
        .enable_http1()
        .build();
    Ok(hyper_util::client::legacy::Client::builder(TokioExecutor::new()).build(connector))
}

/// Send `method` to `url` with `token` as the bearer token and `body` as JSON, and get the answer's
/// status and body, within `TIMEOUT`. No redirect is followed, so the token goes nowhere else.
async fn send(
    client: &Client,
    method: Method,
    url: &Url,
    token: &str,
    body: Option<&impl Serialize>,
) -> Result<(StatusCode, Bytes), Error> {
    let failed = |message: String| Error::Http {
        url: url.to_string(),
        status: None,
        message,
    };
    let mut request = Request::builder()
        .method(method)
        .uri(url.as_str())
        .header(AUTHORIZATION, format!("Bearer {token}"));
    let mut json = Vec::new();
    if let Some(body) = body {
        request = request.header(CONTENT_TYPE, "application/json");
        json = serde_json::to_vec(body).map_err(|error| failed(error.to_string()))?;
    }
    let request = request
        .body(Full::new(Bytes::from(json)))
        .map_err(|error| failed(chain(&error)))?;
    let exchange = async {
        let answer = client
            .request(request)
            .await
            .map_err(|error| failed(chain(&error)))?;
        let status = answer.status();
        let body = answer
            .into_body()
            .collect()
            .await
            .map_err(|error| failed(chain(&error)))?;
        Ok((status, body.to_bytes()))
    };
    tokio::time::timeout(TIMEOUT, exchange)
        .await
        .unwrap_or_else(|_| Err(failed(format!("no answer within {} s", TIMEOUT.as_secs()))))
}

/// `error` and its causes, on one line.
fn chain(error: &(dyn std::error::Error + 'static)) -> String {
    std::iter::successors(Some(error), |error| error.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}

/// aws-lc-rs, rustls's default, unless only the `ring` feature is on.
#[cfg(feature = "aws-lc-rs")]
fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::aws_lc_rs::default_provider()
}

/// ring, for a platform where aws-lc-rs is hard to build. It has no post-quantum key exchange.
#[cfg(all(feature = "ring", not(feature = "aws-lc-rs")))]
fn provider() -> rustls::crypto::CryptoProvider {
    #[expect(
        deprecated,
        reason = "the ring feature asks for it: rustls deprecates it for its missing post-quantum key exchange"
    )]
    rustls::crypto::ring::default_provider()
}

/// `api_url` with `segments` added to its path, each escaped.
fn path(api_url: &Url, segments: &[&str]) -> Url {
    let mut url = api_url.clone();
    url.path_segments_mut()
        .expect("checked: an http or https URL")
        .pop_if_empty()
        .extend(segments);
    url
}

/// The answer's data, or the refusal it is: [`Error::Refused`] with the app's JSON body,
/// [`Error::Gone`] for a `410`, or [`Error::Http`] for an answer that isn't the app's.
fn read<T: DeserializeOwned>(url: &Url, status: StatusCode, body: &[u8]) -> Result<T, Error> {
    let not_the_app = |message: String| Error::Http {
        url: url.to_string(),
        status: Some(status.as_u16()),
        message,
    };
    if status.is_success() {
        return serde_json::from_slice::<Data<T>>(body)
            .map(|answer| answer.data)
            .map_err(|error| not_the_app(format!("its body isn't the app's answer: {error}")));
    }
    if status == StatusCode::GONE {
        return Err(Error::Gone);
    }
    match serde_json::from_slice::<ErrorBody>(body) {
        Ok(body) => Err(Error::Refused {
            status: status.as_u16(),
            code: body.error,
            message: body.message,
        }),
        Err(_) => Err(not_the_app(
            status.canonical_reason().unwrap_or("no reason").to_owned(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn debug_hides_the_token_and_the_signing_secret() {
        let http = Http {
            client: client().unwrap(),
            api_url: Url::parse("http://127.0.0.1:9/game").unwrap(),
            id: "01K7XRWX0E4CMFRGZ8F5T0XFJN".into(),
            token: "01K7XRWX0E4CMFRGZ8F5T0XFJN|the-server-token".into(),
        };
        let server = GameServer::start(
            "01K7XRWX0E4CMFRGZ8F5T0XFJN".into(),
            "the-signing-secret".into(),
            ServerState::Registering,
            Transport::Http(Box::new(http)),
            Duration::from_secs(3_600),
        );
        let assignment = Assignment {
            match_id: "01K7XRWX0E4CMFRGZ8F5T0XFJP".into(),
            players: vec!["7".into()],
            teams: Vec::new(),
            session: serde_json::json!({}),
        };
        let registration = Registration::new("http://127.0.0.1:9/game", "01K7|the-fleet-key");
        for debug in [
            format!("{server:?}"),
            format!("{:?}", server.report(&assignment).place("7", 1)),
            format!("{registration:?}"),
        ] {
            for secret in ["the-server-token", "the-signing-secret", "the-fleet-key"] {
                assert!(!debug.contains(secret), "{debug}");
            }
        }
        assert!(format!("{server:?}").contains("http://127.0.0.1:9/game"));
    }

    #[test]
    fn a_path_escapes_each_segment_and_keeps_the_api_urls_path() {
        let api_url = Url::parse("https://app.example.com/game/").unwrap();
        assert_eq!(
            path(&api_url, &["matches", "../servers/01K7?x", "result"]).as_str(),
            "https://app.example.com/game/matches/..%2Fservers%2F01K7%3Fx/result"
        );
        let root = Url::parse("http://127.0.0.1:8000").unwrap();
        assert_eq!(
            path(&root, &["servers"]).as_str(),
            "http://127.0.0.1:8000/servers"
        );
    }

    #[test]
    fn https_prefers_post_quantum_key_exchange_unless_only_ring_is_on() {
        let groups: Vec<_> = provider()
            .kx_groups
            .iter()
            .map(|group| group.name())
            .collect();
        if cfg!(feature = "aws-lc-rs") {
            assert_eq!(groups[0], rustls::NamedGroup::X25519MLKEM768);
        } else {
            assert!(
                !groups.contains(&rustls::NamedGroup::X25519MLKEM768),
                "{groups:?}"
            );
        }
    }

    #[test]
    fn a_server_can_be_shared_with_the_games_tasks() {
        fn shareable<T: Clone + Send + Sync + 'static>() {}
        shareable::<GameServer>();
    }
}
