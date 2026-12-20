use laravel::config::{Config, Env, Section};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;
use laravel::http::{IntoResponse, Json, Request, Response, StatusCode};
use laravel::time::ExactDuration;

use crate::error::Busy;
use crate::models::fleet::Fleets;
use crate::{Error, Fleet};

laravel::db::migrations!(pub(crate) fn migrations = "database/migrations");

/// Registers the game servers: the `game_*` and `match_results` migrations, the fleets, the
/// match servers' routes under `GAME_SERVER_PATH`, `game-server:fleet-key`, the sweeper every
/// five seconds and the prune daily, each on one server, and the `game-server:outbox` tick that
/// sends out the events a crash or a failing listener left; and renders the crate's refusals as
/// JSON. Booting fails, with an error that names what to fix, for a fleet that can't work and a
/// setting out of range.
///
/// ```no_run
/// use laravel::Application;
/// use laravel_game_server::prelude::*;
///
/// let app = Application::configure().with_providers(|providers| {
///     providers.add(
///         GameServerServiceProvider::new()
///             .fleet(Fleet::define("eu-ranked").region("eu").label("mode", "ranked"))
///             .fleet(Fleet::define("us-casual").region("us-east")),
///     );
/// });
/// # let _ = app;
/// ```
#[derive(Clone, Debug, Default)]
pub struct GameServerServiceProvider {
    fleets: Vec<Fleet>,
}

impl GameServerServiceProvider {
    /// The provider, with no fleets yet.
    ///
    /// ```
    /// let provider = laravel_game_server::GameServerServiceProvider::new();
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add `fleet`, whose keys register its servers. Boot refuses two fleets of one name.
    ///
    /// ```
    /// use laravel_game_server::prelude::*;
    ///
    /// let provider = GameServerServiceProvider::new().fleet(Fleet::define("eu-ranked").region("eu"));
    /// ```
    #[must_use]
    pub fn fleet(mut self, fleet: Fleet) -> Self {
        self.fleets.push(fleet);
        self
    }
}

impl ServiceProvider for GameServerServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.migrations().add(migrations());
        app.instance(Fleets::new(&self.fleets));
        // A refusal tells a JSON client what it is and why, in plain words, and leaves the
        // developer's message, which names the calls to make, to the log. The match servers'
        // routes always expect JSON. A full fleet is an expected answer: not reported.
        app.errors()
            .render(render)
            .render(|busy: &Busy, request, status| render(&busy.0, request, status))
            .dont_report::<Busy>();
        crate::console::register(app);
        crate::events::outbox::register(app);
        crate::http::register(app);
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        app.config().section::<GameServerConfig>().check()?;
        Fleets::check(&self.fleets)?;
        Ok(())
    }
}

/// `refusal`'s answer to a request that expects JSON; a `Config` error renders as any failure.
fn render(refusal: &Error, request: &Request, status: StatusCode) -> Option<Response> {
    if matches!(refusal, Error::Config { .. }) {
        return None;
    }
    // The message may echo a fleet's or a match's id from a request: one line in the log.
    let message = refusal.to_string().replace(char::is_control, " ");
    tracing::debug!(error = refusal.code(), "{message}");
    request
        .expects_json()
        .then(|| (status, Json(refusal.body())).into_response())
}

/// The crate's settings, read from these variables, then changed in code if the app likes:
///
/// | Variable | Default | What it sets |
/// | --- | --- | --- |
/// | `GAME_SERVER_PATH` | `/game` | Where the match servers' routes are |
/// | `GAME_SERVER_JOIN_TOKEN_TTL_SECONDS` | `300` | How long a join token is good for: 30 to 86,400 |
/// | `GAME_SERVER_REGISTRATIONS_PER_MINUTE` | `120` | Registrations each fleet key may make a minute: 1 or more |
/// | `GAME_SERVER_REQUESTS_PER_MINUTE` | `600` | Requests each registered server may make a minute, on all its routes: 1 or more |
/// | `GAME_SERVER_PRUNE_AFTER_DAYS` | `7` | How long `game-server:prune` keeps a server that ended, and an event published: 1 to 3,650 |
///
/// Boot refuses a setting out of range.
///
/// ```no_run
/// use laravel::Application;
/// use laravel_game_server::prelude::*;
///
/// # fn example() {
/// Application::configure().with_config(|config, _env| {
///     let game_servers = config.section_mut::<GameServerConfig>();
///     game_servers.path = "/api/game".to_owned();
/// });
/// # }
/// ```
#[derive(Clone, Debug, Section)]
#[non_exhaustive]
pub struct GameServerConfig {
    /// Where the match servers' routes are, such as `/game`.
    #[env("GAME_SERVER_PATH", default = "/game")]
    pub path: String,
    /// How long a join token is good for.
    #[env("GAME_SERVER_JOIN_TOKEN_TTL_SECONDS", seconds, default = 300)]
    pub join_token_ttl: ExactDuration,
    /// Registrations each fleet key may make a minute.
    #[env("GAME_SERVER_REGISTRATIONS_PER_MINUTE", default = 120)]
    pub registrations_per_minute: u32,
    /// Requests each registered server may make a minute, on all its routes.
    #[env("GAME_SERVER_REQUESTS_PER_MINUTE", default = 600)]
    pub requests_per_minute: u32,
    /// How many days `game-server:prune` keeps a server that ended.
    #[env("GAME_SERVER_PRUNE_AFTER_DAYS", default = 7)]
    pub prune_after_days: u32,
}

impl GameServerConfig {
    /// The settings as the app has them.
    pub(crate) fn current() -> Self {
        laravel::config().section::<Self>().clone()
    }

    /// The settings' error, if one is out of range.
    fn check(&self) -> Result<(), Error> {
        let path = &self.path;
        if !path.starts_with('/') || path.ends_with('/') || path.contains(char::is_whitespace) {
            return Err(Error::config(
                "GAME_SERVER_PATH",
                format!(
                    "is {path:?}: give a path that starts with / and doesn't end with one, such as /game"
                ),
            ));
        }
        let ttl = self.join_token_ttl.as_secs();
        if !(30..=86_400).contains(&ttl) {
            return Err(Error::config(
                "GAME_SERVER_JOIN_TOKEN_TTL_SECONDS",
                format!("is {ttl}: give 30 to 86,400, such as 300"),
            ));
        }
        for (setting, value) in [
            (
                "GAME_SERVER_REGISTRATIONS_PER_MINUTE",
                self.registrations_per_minute,
            ),
            ("GAME_SERVER_REQUESTS_PER_MINUTE", self.requests_per_minute),
        ] {
            if value == 0 {
                return Err(Error::config(setting, "is 0: give 1 or more, such as 600"));
            }
        }
        if !(1..=3_650).contains(&self.prune_after_days) {
            return Err(Error::config(
                "GAME_SERVER_PRUNE_AFTER_DAYS",
                format!("is {}: give 1 to 3,650, such as 7", self.prune_after_days),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use laravel::time::ToSpan;

    use super::*;

    #[test]
    fn refuses_settings_out_of_range() {
        let config = || GameServerConfig::default();
        assert!(config().check().is_ok());
        assert_eq!(config().path, "/game");
        assert_eq!(config().join_token_ttl, 300.seconds());
        assert_eq!(config().requests_per_minute, 600);

        let mut path = config();
        path.path = "/game/".to_owned();
        assert!(
            path.check()
                .unwrap_err()
                .to_string()
                .starts_with("GAME_SERVER_PATH is")
        );

        let mut ttl = config();
        ttl.join_token_ttl = 29.seconds().into();
        assert_eq!(
            ttl.check().unwrap_err().to_string(),
            "GAME_SERVER_JOIN_TOKEN_TTL_SECONDS is 29: give 30 to 86,400, such as 300"
        );

        let mut rate = config();
        rate.registrations_per_minute = 0;
        assert!(rate.check().is_err());

        let mut prune = config();
        prune.prune_after_days = 0;
        assert!(prune.check().is_err());
    }
}
