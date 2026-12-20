//! The fake app, for a game's tests: a registered, ready server, matches assigned from the test,
//! join tokens signed for them, and the reports kept.

use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::protocol::{Assignment, ReportRequest, Reported, ServerState, ServerStatus, Team};
use crate::server::{Call, Transport};
use crate::{Error, GameServer, Join, JoinToken};

/// How often the fake's server beats: often, so a match assigned in a test arrives at once.
const HEARTBEAT: Duration = Duration::from_millis(10);

/// How long the fake's join tokens are good for, as the app's are by default.
const JOIN_TOKEN_TTL: Duration = Duration::from_secs(300);

/// The app a [`GameServer::fake`] talks to: it answers as the app does, from memory.
///
/// ```no_run
/// use laravel_game_server_client::prelude::*;
///
/// # async fn example() -> Result<(), laravel_game_server_client::Error> {
/// let (server, app) = GameServer::fake();
/// let assignment = app.assign(Assignment::new(["7", "9"]));
/// let token = app.join_token(&assignment.match_id, "7");
/// server.verify_join(&token).await?;
/// server.report(&assignment).place("7", 1).place("9", 2).await?;
/// assert_eq!(app.report(&assignment.match_id).unwrap().placements[0].place, 1);
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct FakeApp {
    app: Arc<Mutex<App>>,
}

/// What the fake app knows of its one server.
struct App {
    signing_secret: String,
    state: ServerState,
    /// Every match assigned, oldest first.
    matches: Vec<FakeMatch>,
    /// How many heartbeats to fail before answering, and how many came, for the crate's own
    /// tests.
    #[cfg(test)]
    failing: u32,
    #[cfg(test)]
    heartbeats: u32,
}

struct FakeMatch {
    assignment: Assignment,
    ended: Option<Ended>,
}

enum Ended {
    Completed(ReportRequest),
    Abandoned,
}

impl GameServer {
    /// A registered, ready server and the fake app it talks to, with no network. Its heartbeats
    /// run every 10 ms on a tokio task, so call it inside a runtime, as in a `#[tokio::test]`.
    ///
    /// ```no_run
    /// use laravel_game_server_client::prelude::*;
    ///
    /// # async fn example() -> Result<(), laravel_game_server_client::Error> {
    /// let (server, app) = GameServer::fake();
    /// let assignment = app.assign(Assignment::new(["7", "9"]).team("red", ["7"]).team("blue", ["9"]));
    /// assert_eq!(server.next_assignment().await?, Some(assignment));
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn fake() -> (Self, FakeApp) {
        fake_beating_every(HEARTBEAT)
    }
}

/// A fake app and its server, beating every `every`.
fn fake_beating_every(every: Duration) -> (GameServer, FakeApp) {
    let signing_secret = random(48);
    let app = FakeApp {
        app: Arc::new(Mutex::new(App {
            signing_secret: signing_secret.clone(),
            state: ServerState::Ready,
            matches: Vec::new(),
            #[cfg(test)]
            failing: 0,
            #[cfg(test)]
            heartbeats: 0,
        })),
    };
    let server = GameServer::start(
        ulid(),
        signing_secret,
        ServerState::Ready,
        Transport::Fake(app.clone()),
        every,
    );
    (server, app)
}

impl FakeApp {
    /// Allocate `assignment` to the server, as the app's `GameServers::allocate` does: its next
    /// heartbeat brings it.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, app: laravel_game_server_client::testing::FakeApp) -> Result<(), laravel_game_server_client::Error> {
    /// use laravel_game_server_client::protocol::Assignment;
    ///
    /// let assignment = app.assign(Assignment::new(["7", "9"]).session(serde_json::json!({"map": "dust"})));
    /// assert_eq!(server.next_assignment().await?.unwrap().session["map"], "dust");
    /// # Ok(()) }
    /// ```
    pub fn assign(&self, assignment: Assignment) -> Assignment {
        let mut app = self.app();
        if app.state == ServerState::Ready {
            app.state = ServerState::Allocated;
        }
        app.matches.push(FakeMatch {
            assignment: assignment.clone(),
            ended: None,
        });
        assignment
    }

    /// A join token for `player` in `match_id`, signed as the app signs them: good for five
    /// minutes.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, app: laravel_game_server_client::testing::FakeApp, assignment: laravel_game_server_client::protocol::Assignment) -> Result<(), laravel_game_server_client::Error> {
    /// let token = app.join_token(&assignment.match_id, "7");
    /// assert_eq!(server.verify_join(&token).await?.player, "7");
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn join_token(&self, match_id: &str, player: &str) -> String {
        self.sign(match_id, player, SystemTime::now() + JOIN_TOKEN_TTL)
    }

    /// A join token for `player` in `match_id`, signed as the app signs them, that expired a
    /// minute ago: for a test of what the game tells a player whose token ran out.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, app: laravel_game_server_client::testing::FakeApp, assignment: laravel_game_server_client::protocol::Assignment) {
    /// use laravel_game_server_client::Error;
    ///
    /// let token = app.expired_join_token(&assignment.match_id, "7");
    /// assert!(matches!(server.verify_join(&token).await, Err(Error::JoinTokenExpired { .. })));
    /// # }
    /// ```
    #[must_use]
    pub fn expired_join_token(&self, match_id: &str, player: &str) -> String {
        self.sign(
            match_id,
            player,
            SystemTime::now() - Duration::from_secs(60),
        )
    }

    /// The report the server made for `match_id`, if the fake app took one: the first, as the app
    /// keeps a match's result once.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, app: laravel_game_server_client::testing::FakeApp, assignment: laravel_game_server_client::protocol::Assignment) -> Result<(), laravel_game_server_client::Error> {
    /// server.report(&assignment).place("7", 1).place("9", 2).score("7", 30).await?;
    /// let report = app.report(&assignment.match_id).unwrap();
    /// assert_eq!(report.scores["7"], 30);
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn report(&self, match_id: &str) -> Option<ReportRequest> {
        let app = self.app();
        let game_match = app
            .matches
            .iter()
            .find(|game_match| game_match.assignment.match_id == match_id)?;
        match &game_match.ended {
            Some(Ended::Completed(report)) => Some(report.clone()),
            _ => None,
        }
    }

    /// Take the server out, as the sweeper does when its heartbeats stop: its matches are handed
    /// back, and its next heartbeat is refused, so `next_assignment` returns [`Error::Gone`].
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, app: laravel_game_server_client::testing::FakeApp) {
    /// use laravel_game_server_client::Error;
    ///
    /// app.take_out();
    /// assert!(matches!(server.next_assignment().await, Err(Error::Gone)));
    /// # }
    /// ```
    pub fn take_out(&self) {
        let mut app = self.app();
        if app.state.is_live() {
            app.end(ServerState::Unhealthy);
        }
    }

    /// Revoke the server's fleet key, as `game-server:fleet-key --revoke` does: a server with a
    /// match is `draining` (no new match, its matches go on to their reports, and it shuts down
    /// with the last one), and a server with none shuts down now, so `next_assignment` returns
    /// `Ok(None)`.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, app: laravel_game_server_client::testing::FakeApp, assignment: laravel_game_server_client::protocol::Assignment) -> Result<(), laravel_game_server_client::Error> {
    /// use laravel_game_server_client::protocol::ServerState;
    ///
    /// app.drain();
    /// tokio::time::sleep(std::time::Duration::from_millis(20)).await;     // the next heartbeat
    /// assert_eq!(server.state(), ServerState::Draining);
    /// server.report(&assignment).place("7", 1).await?;
    /// assert_eq!(server.next_assignment().await?, None);
    /// # Ok(()) }
    /// ```
    pub fn drain(&self) {
        let mut app = self.app();
        if !app.state.is_live() {
            return;
        }
        if app
            .matches
            .iter()
            .any(|game_match| game_match.ended.is_none())
        {
            app.state = ServerState::Draining;
        } else {
            app.end(ServerState::Shutdown);
        }
    }

    /// Revoke the server's fleet key now, as `--revoke <id> --now` does: the server shuts down at
    /// once and its matches are handed back, so `next_assignment` returns `Ok(None)` after its
    /// next heartbeat.
    ///
    /// ```no_run
    /// # async fn example(server: laravel_game_server_client::GameServer, app: laravel_game_server_client::testing::FakeApp) -> Result<(), laravel_game_server_client::Error> {
    /// app.drain_now();
    /// assert_eq!(server.next_assignment().await?, None);
    /// # Ok(()) }
    /// ```
    pub fn drain_now(&self) {
        let mut app = self.app();
        if app.state.is_live() {
            app.end(ServerState::Shutdown);
        }
    }

    /// The fake's answer to `call`: as the app's, with a server that isn't live answering with
    /// its state and no match, as the app's `410` does.
    pub(crate) fn on_status(&self, call: Call) -> Result<ServerStatus, Error> {
        let mut app = self.app();
        #[cfg(test)]
        if call == Call::Heartbeat {
            app.heartbeats += 1;
            if app.failing > 0 {
                app.failing -= 1;
                return Err(Error::Refused {
                    status: 503,
                    code: "unavailable".into(),
                    message: "The fake app failed this heartbeat, as the test asked.".into(),
                });
            }
        }
        if call == Call::Deregister && app.state.is_live() {
            app.end(ServerState::Shutdown);
        }
        let matches = app
            .matches
            .iter()
            .filter(|game_match| game_match.ended.is_none())
            .map(|game_match| game_match.assignment.clone())
            .collect();
        Ok(ServerStatus {
            state: app.state,
            matches,
        })
    }

    /// The fake's answer to a report, in the app's order: `404` for a match it never assigned,
    /// `recorded: false` for a match reported already, `409` for a match handed back; else it
    /// completes the match. The report was checked as the app checks it before it was sent.
    pub(crate) fn on_report(
        &self,
        match_id: &str,
        report: &ReportRequest,
    ) -> Result<Reported, Error> {
        let refused = |status, code: &str, message: &str| {
            Err(Error::Refused {
                status,
                code: code.into(),
                message: message.into(),
            })
        };
        let reported = |recorded| {
            Ok(Reported {
                match_id: match_id.to_owned(),
                recorded,
            })
        };
        let mut app = self.app();
        let Some(game_match) = app
            .matches
            .iter_mut()
            .find(|game_match| game_match.assignment.match_id == match_id)
        else {
            return refused(404, "unknown_match", "That match isn't on this server.");
        };
        match game_match.ended {
            Some(Ended::Completed(_)) => return reported(false),
            Some(Ended::Abandoned) => return refused(409, "match_ended", "That match has ended."),
            None => game_match.ended = Some(Ended::Completed(report.clone())),
        }
        let last = app
            .matches
            .iter()
            .all(|game_match| game_match.ended.is_some());
        if report.then_shutdown || (last && app.state == ServerState::Draining) {
            app.end(ServerState::Shutdown);
        } else if last && app.state == ServerState::Allocated {
            app.state = ServerState::Ready;
        }
        reported(true)
    }

    fn sign(&self, match_id: &str, player: &str, expires_at: SystemTime) -> String {
        let expires_at = expires_at
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let join = Join {
            match_id: match_id.to_owned(),
            player: player.to_owned(),
            expires_at,
        };
        JoinToken::sign(&self.app().signing_secret, &join)
    }

    fn app(&self) -> MutexGuard<'_, App> {
        self.app.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl App {
    /// The server leaves as `state`, and its matches are handed back.
    fn end(&mut self, state: ServerState) {
        self.state = state;
        for game_match in &mut self.matches {
            game_match.ended.get_or_insert(Ended::Abandoned);
        }
    }
}

impl fmt::Debug for FakeApp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let app = self.app();
        let matches: Vec<&str> = app
            .matches
            .iter()
            .map(|game_match| game_match.assignment.match_id.as_str())
            .collect();
        formatter
            .debug_struct("FakeApp")
            .field("signing_secret", &"[hidden]")
            .field("state", &app.state)
            .field("matches", &matches)
            .finish()
    }
}

impl Assignment {
    /// An assignment of `players`, with a new match id, for [`FakeApp::assign`].
    ///
    /// ```no_run
    /// use laravel_game_server_client::protocol::Assignment;
    ///
    /// let assignment = Assignment::new(["7", "9"]).team("red", ["7"]).team("blue", ["9"]);
    /// ```
    #[must_use]
    pub fn new<P: ToString>(players: impl IntoIterator<Item = P>) -> Self {
        Self {
            match_id: ulid(),
            players: players
                .into_iter()
                .map(|player| player.to_string())
                .collect(),
            teams: Vec::new(),
            session: serde_json::json!({}),
        }
    }

    /// Add the team `name` of `players`, and its players to the match's, as the app's
    /// `AllocationRequest::team` does.
    ///
    /// ```no_run
    /// use laravel_game_server_client::protocol::Assignment;
    ///
    /// let assignment = Assignment::new(["7"]).team("red", ["7", "9"]);
    /// assert_eq!(assignment.players, ["7", "9"]);
    /// ```
    #[must_use]
    pub fn team<P: ToString>(mut self, name: &str, players: impl IntoIterator<Item = P>) -> Self {
        let players: Vec<String> = players
            .into_iter()
            .map(|player| player.to_string())
            .collect();
        for player in &players {
            if !self.players.contains(player) {
                self.players.push(player.clone());
            }
        }
        self.teams.push(Team {
            name: name.to_owned(),
            players,
        });
        self
    }

    /// Hand the server `session`, as the app's `AllocationRequest::session` does.
    ///
    /// ```no_run
    /// use laravel_game_server_client::protocol::Assignment;
    ///
    /// let assignment = Assignment::new(["7", "9"]).session(serde_json::json!({"map": "dust"}));
    /// ```
    #[must_use]
    pub fn session(mut self, session: serde_json::Value) -> Self {
        self.session = session;
        self
    }
}

/// Crockford's base32, as ULIDs are written.
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A new id in the app's format, a ULID: the millisecond, then random characters.
fn ulid() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let time: String = (0..10)
        .rev()
        .map(|i| char::from(CROCKFORD[(millis >> (5 * i)) as usize % 32]))
        .collect();
    time + &random(16)
}

/// `n` random characters of [`CROCKFORD`], from std's hasher keys: enough for a fake's ids and
/// secret, never for a real one.
fn random(n: usize) -> String {
    (0..n)
        .map(|i| char::from(CROCKFORD[RandomState::new().hash_one(i) as usize % 32]))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use tokio::time::{Instant, sleep, timeout};

    use super::*;

    /// Every event logged on this thread while the guard lives, as text.
    fn logs() -> (Arc<Mutex<Vec<String>>>, tracing::subscriber::DefaultGuard) {
        struct Logs(Arc<Mutex<Vec<String>>>);
        struct Text(String);
        impl tracing::field::Visit for Text {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
                let _ = write!(self.0, " {}={value:?}", field.name());
            }
        }
        impl tracing::Subscriber for Logs {
            fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }
            fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
            fn event(&self, event: &tracing::Event<'_>) {
                let mut text = Text(event.metadata().level().to_string());
                event.record(&mut text);
                self.0.lock().unwrap().push(text.0);
            }
            fn enter(&self, _: &tracing::span::Id) {}
            fn exit(&self, _: &tracing::span::Id) {}
        }
        let logs = Arc::new(Mutex::new(Vec::new()));
        let guard = tracing::subscriber::set_default(Logs(logs.clone()));
        (logs, guard)
    }

    #[tokio::test]
    async fn a_failed_heartbeat_is_logged_and_the_next_tick_sends_another_until_the_server_is_out()
    {
        let (logs, _guard) = logs();
        let (server, app) = GameServer::fake();
        app.app().failing = 1;
        let assignment = app.assign(Assignment::new(["7"]));
        let next = timeout(Duration::from_secs(5), server.next_assignment())
            .await
            .expect("the heartbeat after the failed one brings the match");
        assert_eq!(next.unwrap(), Some(assignment));
        assert_eq!(app.app().failing, 0);

        app.take_out();
        assert!(matches!(server.next_assignment().await, Err(Error::Gone)));
        let beats = app.app().heartbeats;
        sleep(HEARTBEAT * 5).await;
        assert_eq!(app.app().heartbeats, beats, "no heartbeat after a 410");

        let logs = logs.lock().unwrap();
        let secret = app.app().signing_secret.clone();
        assert!(logs.iter().all(|line| !line.contains(&secret)), "{logs:?}");
        let failed: Vec<&String> = logs
            .iter()
            .filter(|line| line.contains("A heartbeat failed"))
            .collect();
        assert_eq!(failed.len(), 1, "{logs:?}");
        assert!(failed[0].starts_with("WARN"), "{logs:?}");
        assert!(failed[0].contains(server.id()), "{logs:?}");
        assert!(
            failed[0].contains("The fake app failed this heartbeat"),
            "{logs:?}"
        );
        assert!(
            logs.iter()
                .any(|line| line.starts_with("WARN") && line.contains("register again")),
            "{logs:?}"
        );
    }

    #[tokio::test]
    async fn the_heartbeats_stop_with_the_last_clone_or_a_shutdown() {
        let (server, app) = GameServer::fake();
        let clone = server.clone();
        drop(server);
        sleep(HEARTBEAT * 3).await;
        assert!(app.app().heartbeats > 0, "a clone keeps them going");
        drop(clone);
        sleep(HEARTBEAT * 2).await;
        let beats = app.app().heartbeats;
        sleep(HEARTBEAT * 5).await;
        assert_eq!(app.app().heartbeats, beats);

        let (server, app) = GameServer::fake();
        server.shutdown().await.unwrap();
        let beats = app.app().heartbeats;
        sleep(HEARTBEAT * 5).await;
        assert_eq!(app.app().heartbeats, beats);
    }

    #[tokio::test]
    async fn players_who_arrive_together_share_one_heartbeat_and_such_heartbeats_are_a_second_apart()
     {
        let (server, app) = fake_beating_every(Duration::from_secs(3_600));
        let start = Instant::now();
        let stale = app.join_token("01K7XRWX0E4CMFRGZ8F5T0XFJN", "7");
        assert!(matches!(
            server.verify_join(&stale).await,
            Err(Error::UnknownMatch { match_id }) if match_id == "01K7XRWX0E4CMFRGZ8F5T0XFJN"
        ));
        assert_eq!(app.app().heartbeats, 1);

        let tokens: Vec<String> = (0..4)
            .map(|_| {
                let assignment = app.assign(Assignment::new(["7"]));
                app.join_token(&assignment.match_id, "7")
            })
            .collect();
        let (a, b, c, d) = tokio::join!(
            server.verify_join(&tokens[0]),
            server.verify_join(&tokens[1]),
            server.verify_join(&tokens[2]),
            server.verify_join(&tokens[3]),
        );
        for join in [a, b, c, d] {
            assert_eq!(join.unwrap().player, "7");
        }
        assert_eq!(app.app().heartbeats, 2, "one heartbeat for the four");
        let waited = start.elapsed();
        assert!(waited >= Duration::from_secs(1), "{waited:?}");
        assert!(waited < Duration::from_secs(2), "{waited:?}");
    }

    #[tokio::test]
    async fn debug_hides_the_fakes_signing_secret() {
        let (server, app) = GameServer::fake();
        let assignment = app.assign(Assignment::new(["7"]));
        let secret = app.app().signing_secret.clone();
        assert_eq!(secret.len(), 48);
        for debug in [
            format!("{server:?}"),
            format!("{app:?}"),
            format!("{:?}", server.report(&assignment).place("7", 1)),
        ] {
            assert!(!debug.contains(&secret), "{debug}");
            assert!(debug.contains("[hidden]"), "{debug}");
        }
    }
}
