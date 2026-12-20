//! A cluster of application instances in one process, sharing one database the way separate app
//! servers do: each `Application` has its own connection pool, container and clock, and the
//! database is the only thing they share. Every test gets a database of its own, migrated and
//! committed for real, so concurrent writes meet as they do in production.
//!
//! The database is SQLite in a file, or the server `TEST_DATABASE_URL` names, as CI's PostgreSQL
//! and MySQL jobs do: each test creates its own database there.

#![allow(dead_code, reason = "each test file uses some of these")]

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};

use laravel::db::{self, Json, col, values};
use laravel::event::{self, EventFake};
use laravel::foundation::ApplicationBuilder;
use laravel::str::Ulid;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::time::ToSpan;
use laravel_game_server::prelude::*;
use laravel_game_server_client::protocol::{Data, Registered, Team};
use serde_json::{Value, json};

laravel::db::migrations!(fn migrations = "tests/migrations");

/// The fleets most tests use: one with a label, one in another region that beats faster.
pub fn fleets() -> GameServerServiceProvider {
    GameServerServiceProvider::new()
        .fleet(
            Fleet::define("eu-ranked")
                .region("eu")
                .label("mode", "ranked"),
        )
        .fleet(
            Fleet::define("eu-casual")
                .region("eu")
                .label("mode", "casual"),
        )
        .fleet(
            Fleet::define("us-quick")
                .region("us-east")
                .heartbeat_every(2.seconds())
                .unhealthy_after(2),
        )
}

/// Several instances of one application on one database.
pub struct Cluster {
    pub apps: Vec<Application>,
    pub url: String,
    database: Database,
}

/// Where a test's database lives, to delete it afterwards.
enum Database {
    File(String),
    /// The server's URL and the database's name.
    Server(String, String),
}

impl Cluster {
    /// The first instance, for work that any instance could do.
    pub fn app(&self) -> &Application {
        &self.apps[0]
    }

    /// Run `work` on instance `i`, as a request to that server would: with the `organization`
    /// feature, in [`ORGANIZATION`].
    pub async fn on<T>(&self, i: usize, work: impl AsyncFnOnce() -> T) -> T {
        self.apps[i % self.apps.len()]
            .scope(async || in_organization(work).await)
            .await
    }

    /// Move every instance's clock to `time`, where it stands still.
    pub fn travel_to(&self, time: &str) {
        let at: Timestamp = time
            .parse()
            .expect("a timestamp such as 2026-12-19T09:00:00Z");
        for app in &self.apps {
            app.travel_to(at);
        }
    }

    /// Every result of `work`, run once for each of `n` requests, spread over the servers, all
    /// at once.
    pub async fn race<T: Send + 'static>(
        &self,
        n: usize,
        work: impl Fn(usize) -> Pin<Box<dyn Future<Output = T> + Send>>,
    ) -> Vec<T> {
        let tasks: Vec<_> = (0..n)
            .map(|i| {
                let app = self.apps[i % self.apps.len()].clone();
                let job = work(i);
                tokio::spawn(async move {
                    app.scope(async || in_organization(async || job.await).await)
                        .await
                })
            })
            .collect();
        let mut results = Vec::with_capacity(n);
        for task in tasks {
            results.push(task.await.expect("a request panicked"));
        }
        results
    }

    /// A new key of `fleet`, issued on the first instance.
    pub async fn fleet_key(&self, fleet: &str) -> String {
        self.on(0, async || FleetKey::issue(fleet).await.unwrap().plain_text)
            .await
    }

    /// A server of `fleet` registered over HTTP on instance `i`, with `body` (an address and a
    /// port unless it gives its own): the registration's answer.
    pub async fn register_with(&self, i: usize, fleet: &str, body: Value) -> Registered {
        let key = self.fleet_key(fleet).await;
        let response = self.apps[i % self.apps.len()]
            .post("/game/servers")
            .token(&key)
            .json(body)
            .await;
        response.assert_created();
        serde_json::from_value::<Data<Registered>>(response.json())
            .expect("a registration's answer")
            .data
    }

    /// A server of `fleet` at 203.0.113.7:7777, registered over HTTP: the registration's answer.
    pub async fn register(&self, fleet: &str) -> Registered {
        self.register_with(0, fleet, registration()).await
    }

    /// A server of `fleet`, registered and ready over HTTP: the registration's answer.
    pub async fn ready(&self, fleet: &str) -> Registered {
        self.ready_with(fleet, registration()).await
    }

    /// A server of `fleet`, registered with `body` and ready over HTTP: the registration's answer.
    pub async fn ready_with(&self, fleet: &str, body: Value) -> Registered {
        let registered = self.register_with(0, fleet, body).await;
        self.app()
            .post(format!("/game/servers/{}/ready", registered.id))
            .token(&registered.token)
            .json(json!({}))
            .await
            .assert_ok();
        registered
    }

    /// `POST /game/servers/{id}/heartbeat` on instance `i` with the server's token.
    pub async fn heartbeat(&self, i: usize, server: &Registered) -> TestResponse {
        self.apps[i % self.apps.len()]
            .post(format!("/game/servers/{}/heartbeat", server.id))
            .token(&server.token)
            .json(json!({}))
            .await
    }

    /// The server as the database has it, in whichever organization.
    pub async fn server(&self, registered: &Registered) -> GameServer {
        self.row(&registered.id).await
    }

    /// The server `id` as the database has it, in whichever organization.
    pub async fn row(&self, id: &str) -> GameServer {
        let id: Ulid = id.parse().unwrap();
        self.on(0, async || {
            unscoped(GameServer::query().filter(GameServer::id.eq(id)).first())
                .await
                .unwrap()
                .expect("the server's row")
        })
        .await
    }

    /// The match `id` as the database has it, in whichever organization.
    pub async fn game_match(&self, id: Ulid) -> GameMatch {
        self.on(0, async || {
            unscoped(GameMatch::find(id))
                .await
                .unwrap()
                .expect("the match's row")
        })
        .await
    }

    /// A fake of every event on each instance.
    pub async fn fakes(&self) -> Vec<EventFake> {
        let mut fakes = Vec::new();
        for i in 0..self.apps.len() {
            fakes.push(self.on(i, async || event::fake()).await);
        }
        fakes
    }

    /// Serve the first instance on a free local port, for a real match server: the API's URL.
    /// `Application::serve` binds its own address, so the port is one that was free a moment ago.
    pub async fn serve(&self) -> String {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let app = self.app().clone();
        tokio::spawn(async move { app.serve(("127.0.0.1", port)).await });
        for _ in 0..250 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return format!("http://127.0.0.1:{port}/game");
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("the app didn't start serving on port {port}");
    }

    /// A match of `players` on the server, written as an allocation leaves it, without going
    /// through `GameServers::allocate`: the match row, `allocated`, and the server's slot claimed.
    pub async fn assign(&self, registered: &Registered, players: &[&str]) -> Ulid {
        let server = self.server(registered).await;
        self.on(0, async || {
            let id = laravel::str::ulid();
            let now = laravel::now().timestamp();
            let players: Vec<String> = players.iter().map(ToString::to_string).collect();
            unscoped(db::table("game_matches").insert(values! {
                id: id,
                organization_id: server.organization_id,
                server_id: server.id,
                fleet: server.fleet.as_str(),
                region: server.region.as_str(),
                players: Json(players),
                teams: Json(Vec::<Team>::new()),
                session: json!({}),
                state: MatchState::Allocated,
                allocated_at: now,
                created_at: now,
                updated_at: now,
            }))
            .await
            .unwrap();
            unscoped(
                db::table("game_servers")
                    .filter(col("id").eq(server.id))
                    .update(values! { matches: col("matches") + 1, state: ServerState::Allocated }),
            )
            .await
            .unwrap();
            id
        })
        .await
    }
}

/// The organization a cluster's work runs in, as an app's requests do with the `organization`
/// feature, which refuses a key or a match with none current: one no test makes, or `0` without
/// the feature.
pub const ORGANIZATION: i64 = if cfg!(feature = "organization") {
    99
} else {
    0
};

/// `game-server:fleet-key`'s flag for [`ORGANIZATION`], which the command needs with the
/// `organization` feature.
pub fn organization_flag() -> String {
    if cfg!(feature = "organization") {
        format!(" --organization {ORGANIZATION}")
    } else {
        String::new()
    }
}

/// Runs `work` in [`ORGANIZATION`], past the guard, as the tests read across organizations.
#[cfg(feature = "organization")]
pub async fn in_organization<T>(work: impl AsyncFnOnce() -> T) -> T {
    let organization = organization(ORGANIZATION, "Tests");
    unscoped(organization.execute(|| async move { Ok(work().await) }))
        .await
        .expect("work in the tests' organization")
}

/// Runs `work`: without the `organization` feature there's no organization.
#[cfg(not(feature = "organization"))]
pub async fn in_organization<T>(work: impl AsyncFnOnce() -> T) -> T {
    work().await
}

/// Runs `work` past laravel-organization's guard, when an app has it on, and on the central
/// database, where the crate's tables are with a database for each organization too: the tests
/// read and write across organizations, as the crate's routes and the sweeper do.
pub async fn unscoped<F: IntoFuture>(work: F) -> F::Output {
    #[cfg(feature = "organization")]
    return laravel_organization::central(|| {
        laravel_organization::without_organization_scope(work)
    })
    .await;
    #[cfg(not(feature = "organization"))]
    work.await
}

/// A registration's body: an address and a game port.
pub fn registration() -> Value {
    json!({ "address": "203.0.113.7", "ports": { "game": 7777 } })
}

/// A registration's body that takes `capacity` matches at once.
pub fn capacity(capacity: u32) -> Value {
    json!({ "address": "203.0.113.7", "ports": { "game": 7777 }, "capacity": capacity })
}

/// The `E`s dispatched on any instance.
pub fn dispatched<E: Clone + Send + Sync + 'static>(fakes: &[EventFake]) -> Vec<E> {
    fakes
        .iter()
        .flat_map(|fake| fake.dispatched::<E>())
        .map(|event| (*event).clone())
        .collect()
}

impl Drop for Cluster {
    fn drop(&mut self) {
        match &self.database {
            // With its organizations' files beside it, as `DatabasePerOrganization` makes them.
            Database::File(file) => {
                let stem = file.trim_end_matches(".sqlite");
                let organizations = format!("{stem}_organization");
                for suffix in ["", "-wal", "-shm"] {
                    let _ = std::fs::remove_file(format!("{file}{suffix}"));
                }
                let beside = std::path::Path::new(file)
                    .parent()
                    .and_then(|dir| dir.read_dir().ok());
                for entry in beside.into_iter().flatten().flatten() {
                    if entry.path().to_string_lossy().starts_with(&organizations) {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
            }
            // A runtime of its own, as `Drop` can't await, connected to the server's own
            // database, as a database can't be dropped from inside it.
            Database::Server(server, name) => {
                let (server, name) = (server.clone(), name.clone());
                // With its organizations', as `DatabasePerOrganization` names them.
                let dropped = std::thread::spawn(move || {
                    let postgres = server.starts_with("postgres");
                    let (maintenance, databases) = if postgres {
                        ("postgres", "SELECT datname AS name FROM pg_database")
                    } else {
                        (
                            "mysql",
                            "SELECT schema_name AS name FROM information_schema.schemata",
                        )
                    };
                    let app = Application::configure()
                        .for_testing(env!("CARGO_MANIFEST_DIR"))
                        .with_env("DATABASE_URL", format!("{server}/{maintenance}"))
                        .create();
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("a runtime to drop the database");
                    runtime.block_on(app.scope(async || {
                        let connection = db::default_connection()?;
                        let organizations = format!("{name}_organization");
                        let names: Vec<Named> = connection.query(databases).select_as().await?;
                        for Named { name: database } in names {
                            if database != name && !database.starts_with(&organizations) {
                                continue;
                            }
                            let sql = if postgres {
                                format!("DROP DATABASE IF EXISTS \"{database}\" WITH (FORCE)")
                            } else {
                                format!("DROP DATABASE IF EXISTS `{database}`")
                            };
                            connection.query(db::AssertSqlSafe(sql)).statement().await?;
                        }
                        Ok::<_, laravel::Error>(())
                    }))
                });
                if let Ok(Err(error)) = dropped.join() {
                    eprintln!("couldn't drop the test database: {error}");
                }
            }
        }
    }
}

/// A database's name, as the server lists them.
#[derive(db::FromRow)]
struct Named {
    name: String,
}

static DATABASES: AtomicU64 = AtomicU64::new(0);

/// A new database's URL: a file for SQLite, or a database on `TEST_DATABASE_URL`'s server.
fn new_database() -> (String, Database) {
    let name = format!(
        "game_server_{}_{}",
        std::process::id(),
        DATABASES.fetch_add(1, Ordering::Relaxed)
    );
    match std::env::var("TEST_DATABASE_URL") {
        Ok(url) => {
            let (server, _) = url
                .rsplit_once('/')
                .expect("TEST_DATABASE_URL names a database");
            (
                format!("{server}/{name}"),
                Database::Server(server.to_owned(), name),
            )
        }
        Err(_) => {
            let file = std::env::temp_dir().join(format!("{name}.sqlite"));
            let file = file.to_string_lossy().into_owned();
            (
                format!("sqlite://{file}?mode=rwc&journal_mode=wal&busy_timeout=20000"),
                Database::File(file),
            )
        }
    }
}

/// The app key every instance shares, as an app's servers do: the signing secrets are encrypted
/// with it. Not a secret: the bytes 0 to 31.
const APP_KEY: &str = "base64:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

/// An instance's settings and the tests' own migrations (the cache store's tables, so the rate
/// limits are shared as production's are), without the crate's provider. With the `organization`
/// feature, laravel-organization's provider, as an app with the feature has it.
pub fn application(url: &str) -> ApplicationBuilder {
    #[cfg(feature = "organization")]
    return organized(url, laravel_organization::SharedDatabase);
    #[cfg(not(feature = "organization"))]
    settings(url)
}

/// [`application`] with laravel-organization's `isolation`, as `DatabasePerOrganization`.
#[cfg(feature = "organization")]
pub fn organized(url: &str, isolation: impl laravel_organization::Isolation) -> ApplicationBuilder {
    settings(url)
        .with_env("ORGANIZATION_PROJECTS", "false")
        .with_providers(|providers| {
            providers.add(
                laravel_organization::OrganizationServiceProvider::<User>::new()
                    .isolation(isolation),
            );
        })
}

/// An instance's settings and the tests' own migrations.
fn settings(url: &str) -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_KEY", APP_KEY),
            ("DATABASE_URL", url),
            ("DB_MAX_CONNECTIONS", "4"),
            ("CACHE_STORE", "database"),
        ])
        .with_migrations(migrations())
}

/// The users that laravel-organization's organizations belong to.
#[cfg(feature = "organization")]
#[laravel::model::model]
#[derive(laravel::auth::Authenticatable)]
pub struct User {
    pub id: u64,
    pub name: String,
    pub email: String,
    #[serde(skip)]
    pub password: laravel::hash::PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<laravel::auth::RememberToken>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[cfg(feature = "organization")]
impl laravel_organization::prelude::HasOrganizations for User {}

/// `n` instances on a new, migrated database, with [`fleets`].
pub async fn cluster(n: usize) -> Cluster {
    cluster_of(n, fleets()).await
}

/// `n` instances on a new, migrated database, with `provider`.
pub async fn cluster_of(n: usize, provider: GameServerServiceProvider) -> Cluster {
    cluster_with(n, |url, _| {
        let provider = provider.clone();
        application(url).with_providers(move |providers| {
            providers.add(provider);
        })
    })
    .await
}

/// `n` instances on a new, migrated database, each made by `make` from the database's URL and
/// the instance's number.
pub async fn cluster_with(n: usize, make: impl Fn(&str, usize) -> ApplicationBuilder) -> Cluster {
    let (url, database) = new_database();
    let apps: Vec<Application> = (0..n).map(|i| make(&url, i).create()).collect();
    apps[0]
        .command("migrate:fresh --force")
        .await
        .assert_successful();
    #[cfg(feature = "organization")]
    apps[0]
        .scope(async || {
            let now = laravel::now().timestamp();
            db::table("organizations")
                .insert(values! {
                    id: ORGANIZATION, owner_id: 1, name: "Tests", slug: "tests",
                    created_at: now, updated_at: now,
                })
                .await
                .unwrap();
        })
        .await;
    Cluster {
        apps,
        url,
        database,
    }
}

/// The crate's error inside a `laravel::Error`, or a panic naming the error that isn't one.
pub fn error(error: &laravel::Error) -> Error {
    Error::from_laravel(error)
        .cloned()
        .unwrap_or_else(|| panic!("not the crate's error: {error}"))
}

/// An organization, as laravel-organization's `Organization::find` would read it.
#[cfg(feature = "organization")]
pub fn organization(id: i64, name: &str) -> laravel_organization::Organization {
    serde_json::from_value(json!({
        "id": id, "owner_id": 1, "name": name, "slug": name.to_lowercase(), "personal": false,
        "settings": {}, "deleted_at": null, "suspended_at": null,
        "created_at": "2026-12-19T09:00:00Z", "updated_at": "2026-12-19T09:00:00Z",
    }))
    .unwrap()
}
