//! `GameServers::allocate`: a match on a ready server, safe on any number of app servers.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::{Future, IntoFuture};
use std::pin::Pin;

use laravel::db::{self, Condition, Json, col, values};
use laravel::str::Ulid;
use laravel::time::Timestamp;
use laravel_game_server_client::protocol::Team;
use laravel_game_server_client::{Join, JoinToken};
use serde::Serialize;

use crate::error::Busy;
use crate::integrations::organization::{current_organization, unscoped};
use crate::models::fleet::{Fleets, check_labels, is_name};
use crate::models::lifecycle::ATTEMPTS;
use crate::{Error, GameMatch, GameServer, GameServerConfig, MatchState, ServerState};

/// How many candidate servers allocation reads at a time.
const FEW: u64 = 8;

/// The most players a match can have.
const MOST_PLAYERS: usize = 1_000;

/// The most bytes of JSON a match's session can be.
const LARGEST_SESSION: usize = 16 * 1_024;

/// The facade of the app's side: [`allocate`](Self::allocate) a match on a ready server.
///
/// ```no_run
/// use laravel_game_server::prelude::*;
///
/// # async fn example(players: Vec<u64>) -> laravel::Result<()> {
/// let allocation = GameServers::allocate("eu").players(&players).await?;
/// # Ok(()) }
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub struct GameServers;

impl GameServers {
    /// A match in `region`, such as `eu`: chain what it needs, then await it. Awaiting it
    /// allocates the match on a live server of the region (and fleet and labels asked for) with a
    /// free slot, fullest first, then oldest, in one transaction that claims the slot, so no two
    /// matches get it on any number of app servers. The server gets the match on its next
    /// heartbeat; send each player their [`seat`](Allocation::seat): the address, the ports and
    /// **their own** join token. A retry with the same allocation key and players returns the
    /// same match, with fresh join tokens.
    ///
    /// ```no_run
    /// use laravel_game_server::prelude::*;
    ///
    /// # async fn example(players: Vec<u64>) -> laravel::Result<()> {
    /// let allocation = GameServers::allocate("eu")
    ///     .label("mode", "ranked")
    ///     .allocation_key("ticket-81")
    ///     .players(&players);
    /// match allocation.await {
    ///     Ok(allocation) => println!("{}:{}", allocation.address, allocation.ports["game"]),
    ///     Err(error) if error.is_no_server_ready() => { /* try again in a moment */ }
    ///     Err(error) => return Err(error),
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// With the `organization` feature, only the current organization's servers, and the match
    /// is that organization's; with none current, it's refused.
    ///
    /// # Errors
    ///
    /// Awaiting it is [`Error::NoServerReady`] when no server has a free slot, and nothing is
    /// written: try again in a moment (it's an expected answer, which isn't reported, and its
    /// `503` says `Retry-After: 1`). [`Error::AllocationKeyUsed`] for the key of a match that
    /// ended or of other players, [`Error::UnknownFleet`] for a fleet that isn't defined,
    /// [`Error::Invalid`] for a request that can't be a match, saying what to fix, and, with the
    /// `organization` feature, [`Error::Config`] when no organization is current.
    pub fn allocate(region: impl Into<String>) -> AllocationRequest {
        AllocationRequest::new(region)
    }
}

/// Allocates the match: see [`GameServers::allocate`].
impl IntoFuture for AllocationRequest {
    type Output = laravel::Result<Allocation>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(allocate(self))
    }
}

/// The match `request` asks for, on the server whose slot it claimed.
async fn allocate(request: AllocationRequest) -> laravel::Result<Allocation> {
    let (players, teams) = request.check()?;
    if let Some(fleet) = &request.fleet {
        let fleet = Fleets::current().await?.get(fleet)?;
        if fleet.region_name() != request.region {
            return Err(Error::invalid(
                "That fleet isn't in that region.",
                format!(
                    ".fleet({:?}) is a fleet of region {:?}, not GameServers::allocate({:?})'s: ask for its region, or another fleet",
                    fleet.name,
                    fleet.region_name(),
                    request.region
                ),
            )
            .into());
        }
    }
    let organization_id = current_organization("GameServers::allocate(..)")?;
    let now = laravel::now().timestamp();
    let placing = Placing {
        request: &request,
        players: &players,
        teams: &teams,
        organization_id,
        now,
    };
    // Boxed: the transaction holds its body inline on the stack in debug builds.
    let (match_id, players, server) =
        unscoped(db::transaction_with_attempts(ATTEMPTS, async |_| {
            Box::pin(placing.place()).await
        }))
        .await?;
    let expires_at = expiry(now)?;
    Ok(Allocation {
        match_id,
        join_tokens: players
            .iter()
            .map(|player| {
                let token = join_token(&server, match_id, player, expires_at);
                (player.clone(), token)
            })
            .collect(),
        join_tokens_expire_at: expires_at,
        server_id: server.id,
        fleet: server.fleet,
        region: server.region,
        address: server.address,
        ports: server.ports.0,
    })
}

/// One allocation's request, checked, and what it runs with.
#[derive(Clone, Copy)]
struct Placing<'a> {
    request: &'a AllocationRequest,
    players: &'a [String],
    teams: &'a [Team],
    organization_id: i64,
    now: Timestamp,
}

impl Placing<'_> {
    /// The match's id and players and its server: a new match on a server whose slot this
    /// transaction claimed, or the allocation key's match. The match row is written first, so a
    /// second allocation with the key waits on the unique index until this one ends, and SQLite's
    /// write lock is held from the start.
    async fn place(self) -> laravel::Result<(Ulid, Vec<String>, GameServer)> {
        let match_id = laravel::str::ulid();
        let row = values! {
            id: match_id,
            organization_id: self.organization_id,
            allocation_key: &self.request.allocation_key,
            players: Json(self.players),
            teams: Json(self.teams),
            session: &self.request.session,
            state: MatchState::Allocated,
            allocated_at: self.now,
            created_at: self.now,
            updated_at: self.now,
        };
        let matches = db::table("game_matches");
        if let Some(key) = &self.request.allocation_key {
            if matches.insert_or_ignore(row).await? == 0 {
                return self.again(key).await;
            }
        } else {
            matches.insert(row).await?;
        }
        let server = self.claim().await?;
        GameMatch::query()
            .filter(GameMatch::id.eq(match_id))
            .update_values(values! {
                server_id: server.id,
                fleet: server.fleet.as_str(),
                region: server.region.as_str(),
            })
            .await?;
        Ok((match_id, self.players.to_vec(), server))
    }

    /// The match the allocation key `key` was used for, if it's still on its server and its
    /// players are this request's: a key is one match's, so another caller's players can't get
    /// its join tokens.
    async fn again(self, key: &str) -> laravel::Result<(Ulid, Vec<String>, GameServer)> {
        let first = GameMatch::query()
            .filter(
                GameMatch::organization_id.eq(self.organization_id)
                    & GameMatch::allocation_key.eq(key),
            )
            .shared_lock()
            .first()
            .await?
            .ok_or_else(|| laravel::Error::msg("the allocation key's match is gone"))?;
        let players: BTreeSet<&String> = self.players.iter().collect();
        if first.state != MatchState::Allocated || players != first.players.iter().collect() {
            return Err(Error::AllocationKeyUsed {
                allocation_key: key.to_owned(),
                match_id: first.id.to_string(),
                state: first.state,
            }
            .into());
        }
        let server = GameServer::find(first.server_id)
            .await?
            .ok_or_else(|| laravel::Error::msg("the match's server is gone"))?;
        Ok((first.id, first.players.0, server))
    }

    /// A slot on the fullest, then oldest, server that has one, claimed for the match. Servers
    /// another allocation holds are skipped rather than waited for, and tried last, when only
    /// they are left. Each lock is of one row, as MySQL locks every row a sorted locking read
    /// looks at.
    async fn claim(self) -> laravel::Result<GameServer> {
        let request = self.request;
        let mut candidates = GameServer::query().filter(
            GameServer::organization_id.eq(self.organization_id)
                & GameServer::region.eq(request.region.as_str())
                & claimable(self.now),
        );
        if let Some(fleet) = &request.fleet {
            candidates = candidates.filter(GameServer::fleet.eq(fleet.as_str()));
        }
        for (key, value) in &request.labels {
            candidates = candidates.filter(db::exists(db::table("game_server_labels").filter(
                col("game_server_labels.server_id").eq(col("game_servers.id"))
                    & col("game_server_labels.key").eq(key.as_str())
                    & col("game_server_labels.value").eq(value.as_str()),
            )));
        }
        let mut tried: Vec<Ulid> = Vec::new();
        let mut held = Vec::new();
        loop {
            let few: Vec<Ulid> = candidates
                .clone()
                .filter(GameServer::id.is_not_in(tried.clone()))
                .order_by(GameServer::matches.desc())
                .order_by(GameServer::created_at.asc())
                .order_by(GameServer::id.asc())
                .limit(FEW)
                .pluck(GameServer::id)
                .await?;
            for &id in &few {
                let locked = GameServer::query()
                    .filter(GameServer::id.eq(id))
                    .skip_locked()
                    .value(GameServer::id)
                    .await?;
                if locked.is_none() {
                    held.push(id);
                } else if let Some(server) = self.take(id).await? {
                    return Ok(server);
                }
            }
            tried.extend(&few);
            if few.len() < FEW as usize {
                break;
            }
        }
        // The other allocation may leave a slot, or roll back: wait for it.
        for id in held {
            if let Some(server) = self.take(id).await? {
                return Ok(server);
            }
        }
        Err(Busy::answer(Error::NoServerReady {
            region: request.region.clone(),
            fleet: request.fleet.clone(),
            labels: request.labels.clone(),
        }))
    }

    /// The server `id`, if this claims one of its slots: one conditional `UPDATE`, on the
    /// candidates' own condition.
    async fn take(self, id: Ulid) -> laravel::Result<Option<GameServer>> {
        let taken = GameServer::query()
            .filter(GameServer::id.eq(id) & claimable(self.now))
            .update_values(values! {
                matches: col("matches") + 1,
                state: ServerState::Allocated,
            })
            .await?;
        if taken == 0 {
            return Ok(None);
        }
        GameServer::find(id).await
    }
}

/// A server that can take a match at `now`: ready or allocated, healthy, with a free slot.
fn claimable(now: Timestamp) -> Condition {
    GameServer::state.is_in([ServerState::Ready, ServerState::Allocated])
        & GameServer::healthy_until.gt(now)
        & GameServer::matches.lt(GameServer::capacity)
}

/// When join tokens signed at `now` expire: `GAME_SERVER_JOIN_TOKEN_TTL_SECONDS` later, to the
/// second.
fn expiry(now: Timestamp) -> laravel::Result<Timestamp> {
    let ttl = i64::try_from(GameServerConfig::current().join_token_ttl.as_secs())?;
    Ok(Timestamp::from_second(now.as_second() + ttl)?)
}

/// `player`'s join token into match `match_id` on `server`, good until `expires_at`.
fn join_token(server: &GameServer, match_id: Ulid, player: &str, expires_at: Timestamp) -> String {
    let join = Join {
        match_id: match_id.to_string(),
        player: player.to_owned(),
        // Before 1970 only on a clock that's wrong: expired, then.
        expires_at: u64::try_from(expires_at.as_second()).unwrap_or(0),
    };
    JoinToken::sign(&server.signing_secret, &join)
}

/// What a match needs: a region, and the fleet, labels, players, teams and session it asks for.
/// [`GameServers::allocate`] starts one, and awaiting it allocates the match.
///
/// ```no_run
/// use laravel_game_server::prelude::*;
///
/// # async fn example() -> laravel::Result<()> {
/// let allocation = GameServers::allocate("eu")
///     .label("mode", "ranked")
///     .allocation_key("ticket-81")
///     .team("red", [7, 9])
///     .team("blue", [12, 14])
///     .session(serde_json::json!({ "map": "dust" }))
///     .await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq)]
#[must_use = "a match is allocated when its request is awaited"]
pub struct AllocationRequest {
    pub(crate) region: String,
    pub(crate) fleet: Option<String>,
    pub(crate) labels: BTreeMap<String, String>,
    pub(crate) allocation_key: Option<String>,
    pub(crate) players: Vec<String>,
    pub(crate) teams: Vec<Team>,
    pub(crate) session: serde_json::Value,
}

impl AllocationRequest {
    /// A match in `region`, such as `eu`: a fleet's region. The same as
    /// [`GameServers::allocate`], for code that builds a request to await later.
    ///
    /// ```
    /// let request = laravel_game_server::AllocationRequest::new("eu").players(["7", "9"]);
    /// ```
    pub fn new(region: impl Into<String>) -> Self {
        Self {
            region: region.into(),
            fleet: None,
            labels: BTreeMap::new(),
            allocation_key: None,
            players: Vec::new(),
            teams: Vec::new(),
            session: serde_json::json!({}),
        }
    }

    /// Only a server of the fleet `fleet`, which is a fleet of the request's region.
    ///
    /// ```
    /// let request = laravel_game_server::GameServers::allocate("eu").fleet("eu-ranked");
    /// ```
    pub fn fleet(mut self, fleet: impl Into<String>) -> Self {
        self.fleet = Some(fleet.into());
        self
    }

    /// Only a server with the label `key` of `value`, its fleet's or its own.
    ///
    /// ```
    /// let request = laravel_game_server::GameServers::allocate("eu").label("version", "1.4.2");
    /// ```
    pub fn label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(key.into(), value.into());
        self
    }

    /// The caller's key for the match, such as its matchmaking ticket: 1 to 128 characters. A
    /// retry with it and the same players returns the same match, while the match lasts.
    ///
    /// ```
    /// let request = laravel_game_server::GameServers::allocate("eu").allocation_key("ticket-81");
    /// ```
    pub fn allocation_key(mut self, key: impl Into<String>) -> Self {
        self.allocation_key = Some(key.into());
        self
    }

    /// The match's players, by the app's ids for them, such as user ids: 1 to 64 characters
    /// each, with no space at either end. A player given twice, here or in a
    /// [`team`](Self::team), plays once.
    ///
    /// ```
    /// let players: Vec<u64> = vec![7, 9];
    /// let request = laravel_game_server::GameServers::allocate("eu").players(&players);
    /// ```
    pub fn players<P: ToString>(mut self, players: impl IntoIterator<Item = P>) -> Self {
        self.players
            .extend(players.into_iter().map(|player| player.to_string()));
        self
    }

    /// A team of the match, `name`, and its players, who are the match's players too. A player
    /// is on one team at most.
    ///
    /// ```
    /// let request = laravel_game_server::GameServers::allocate("eu").team("red", [7, 9]).team("blue", [12, 14]);
    /// ```
    pub fn team<P: ToString>(
        mut self,
        name: impl Into<String>,
        players: impl IntoIterator<Item = P>,
    ) -> Self {
        let players: Vec<String> = players
            .into_iter()
            .map(|player| player.to_string())
            .collect();
        self.players.extend(players.iter().cloned());
        self.teams.push(Team {
            name: name.into(),
            players,
        });
        self
    }

    /// What the server gets with the match, such as the map: any JSON up to 16 KB.
    ///
    /// ```
    /// let request = laravel_game_server::GameServers::allocate("eu").session(serde_json::json!({ "map": "dust" }));
    /// ```
    pub fn session(mut self, session: serde_json::Value) -> Self {
        self.session = session;
        self
    }

    /// The match's players, each once, in the order they were first given (by `players` or
    /// `team`, in the order of the calls), and its teams, each player once; or the error that
    /// says what to fix in the request.
    fn check(&self) -> Result<(Vec<String>, Vec<Team>), Error> {
        let region = &self.region;
        if !is_name(region) {
            return Err(Error::invalid(
                "That region isn't valid.",
                format!(
                    "GameServers::allocate({region:?}) isn't a region a fleet can have: give 1 to 64 of a-z, 0-9, -, _ and ., such as \"eu\""
                ),
            ));
        }
        if let Some(fleet) = self.fleet.as_ref().filter(|fleet| !is_name(fleet)) {
            return Err(Error::invalid(
                "That fleet isn't valid.",
                format!(
                    ".fleet({fleet:?}) isn't a fleet's name: give 1 to 64 of a-z, 0-9, -, _ and ., such as \"eu-ranked\""
                ),
            ));
        }
        check_labels(&self.labels).map_err(|message| {
            Error::invalid(
                "Those labels aren't valid.",
                format!("AllocationRequest {message}"),
            )
        })?;
        if let Some(key) = self
            .allocation_key
            .as_ref()
            .filter(|key| !is_text(key, 128))
        {
            return Err(Error::invalid(
                "That allocation key isn't valid.",
                format!(
                    ".allocation_key({key:?}) isn't a key: give 1 to 128 characters with no control character, such as a matchmaking ticket's id"
                ),
            ));
        }
        let size = self.session.to_string().len();
        if size > LARGEST_SESSION {
            return Err(Error::invalid(
                "That match's session is too big.",
                format!(
                    ".session(..) is {size} bytes of JSON: give 16 KB at most, such as {{\"map\": \"dust\"}}"
                ),
            ));
        }

        let mut seen = BTreeSet::new();
        let players: Vec<String> = self
            .players
            .iter()
            .filter(|player| seen.insert(player.as_str()))
            .cloned()
            .collect();
        // Laravel's input middleware trims a result's strings, so an id with a space at either
        // end could never be placed.
        if let Some(player) = players
            .iter()
            .find(|player| !is_text(player, 64) || player.trim() != player.as_str())
        {
            return Err(Error::invalid(
                "That player's id isn't valid.",
                format!(
                    "AllocationRequest has the player {player:?}: give ids of 1 to 64 characters with no control character and no space at either end, such as a user id"
                ),
            ));
        }
        if players.is_empty() || players.len() > MOST_PLAYERS {
            return Err(Error::invalid(
                if players.is_empty() {
                    "A match needs at least one player."
                } else {
                    "That's too many players."
                },
                format!(
                    "AllocationRequest has {} players: give 1 to 1,000 with .players(..) or .team(..)",
                    players.len()
                ),
            ));
        }

        // Each player's team, by player.
        let mut team_of: BTreeMap<&str, &str> = BTreeMap::new();
        let mut teams: Vec<Team> = Vec::with_capacity(self.teams.len());
        for team in &self.teams {
            let name = &team.name;
            if !is_text(name, 64) {
                return Err(Error::invalid(
                    "That team's name isn't valid.",
                    format!(
                        ".team({name:?}, ..) isn't a team's name: give 1 to 64 characters with no control character, such as \"red\""
                    ),
                ));
            }
            if teams.iter().any(|before| before.name == *name) {
                return Err(Error::invalid(
                    "Two teams have the same name.",
                    format!(
                        ".team({name:?}, ..) names a team twice: give each team a name of its own"
                    ),
                ));
            }
            let mut members = Vec::with_capacity(team.players.len());
            for player in &team.players {
                match team_of.insert(player, name) {
                    None => members.push(player.clone()),
                    Some(other) if other == name => {}
                    Some(other) => {
                        return Err(Error::invalid(
                            "A player can be on one team only.",
                            format!(
                                ".team({name:?}, ..) has the player {player:?}, who is on .team({other:?}, ..) too: put each player on one team"
                            ),
                        ));
                    }
                }
            }
            teams.push(Team {
                name: name.clone(),
                players: members,
            });
        }
        Ok((players, teams))
    }
}

/// Whether `text` is 1 to `most` characters with no control character: a player's id, a team's
/// name or an allocation key.
fn is_text(text: &str, most: usize) -> bool {
    !text.is_empty() && text.chars().count() <= most && !text.contains(char::is_control)
}

/// Where a match got: its server, the address and ports players connect to, and each player's
/// join token. Send each player their [`seat`](Self::seat), never the whole map: `Serialize`
/// leaves the join tokens out, and `Debug` hides them.
///
/// ```no_run
/// use laravel_game_server::prelude::*;
///
/// # async fn example(players: Vec<u64>) -> laravel::Result<()> {
/// let allocation = GameServers::allocate("eu").players(&players).await?;
/// let seat = allocation.seat(7).unwrap();
/// println!("connect to {}:{} with {}", seat.address, seat.ports["game"], seat.token);
/// # Ok(()) }
/// ```
#[derive(Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Allocation {
    pub match_id: Ulid,
    pub server_id: Ulid,
    pub fleet: String,
    pub region: String,
    /// Where players connect: the server's host name or IP address.
    pub address: String,
    /// The server's ports by name, such as `{"game": 7777}`.
    pub ports: BTreeMap<String, u16>,
    /// Each player's join token, by player: their bearer credentials, so not serialized.
    #[serde(skip)]
    pub join_tokens: BTreeMap<String, String>,
    /// When the join tokens expire: `GAME_SERVER_JOIN_TOKEN_TTL_SECONDS` after the allocation, to
    /// the second.
    pub join_tokens_expire_at: Timestamp,
}

impl Allocation {
    /// `player`'s seat in the match: the address, the ports and their own join token, to send
    /// that player. `None` for a player who isn't in the match.
    ///
    /// ```no_run
    /// use laravel::prelude::*;
    /// use laravel_game_server::prelude::*;
    ///
    /// # async fn example(red: Vec<u64>, blue: Vec<u64>, player: u64) -> laravel::Result<Json<Seat>> {
    /// let allocation = GameServers::allocate("eu").team("red", &red).team("blue", &blue).await?;
    /// Ok(Json(allocation.seat(player).or_abort(404)?))
    /// # }
    /// ```
    #[must_use]
    pub fn seat(&self, player: impl ToString) -> Option<Seat> {
        let player = player.to_string();
        Some(Seat {
            match_id: self.match_id,
            token: self.join_tokens.get(&player)?.clone(),
            player,
            address: self.address.clone(),
            ports: self.ports.clone(),
            expires_at: self.join_tokens_expire_at,
        })
    }
}

impl fmt::Debug for Allocation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let join_tokens: BTreeMap<&String, &str> = self
            .join_tokens
            .keys()
            .map(|player| (player, "[hidden]"))
            .collect();
        formatter
            .debug_struct("Allocation")
            .field("match_id", &format_args!("{}", self.match_id))
            .field("server_id", &format_args!("{}", self.server_id))
            .field("fleet", &self.fleet)
            .field("region", &self.region)
            .field("address", &self.address)
            .field("ports", &self.ports)
            .field("join_tokens", &join_tokens)
            .field("join_tokens_expire_at", &self.join_tokens_expire_at)
            .finish()
    }
}

/// One player's seat in a match: where they connect, and their own join token, which the match
/// server checks. A handler answers it as it is (`Serialize`); `Debug` hides the token.
///
/// ```no_run
/// use laravel::prelude::*;
/// use laravel_game_server::prelude::*;
///
/// # async fn example(game_match: GameMatch, player: u64) -> laravel::Result<Json<Seat>> {
/// // A player who lost their connection, or whose token expired, while the match goes on:
/// Ok(Json(game_match.seat(player).await?))
/// # }
/// ```
#[derive(Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Seat {
    pub match_id: Ulid,
    pub player: String,
    /// Where the player connects: the server's host name or IP address.
    pub address: String,
    /// The server's ports by name, such as `{"game": 7777}`.
    pub ports: BTreeMap<String, u16>,
    /// The player's join token: their bearer credential into the match.
    pub token: String,
    /// When the token expires.
    pub expires_at: Timestamp,
}

impl fmt::Debug for Seat {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Seat")
            .field("match_id", &format_args!("{}", self.match_id))
            .field("player", &self.player)
            .field("address", &self.address)
            .field("ports", &self.ports)
            .field("token", &"[hidden]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl GameMatch {
    /// `player`'s seat in the match, with a join token signed now: for a player who lost their
    /// connection or their token, while the match is on its server. Each call signs a new token,
    /// good for `GAME_SERVER_JOIN_TOKEN_TTL_SECONDS`.
    ///
    /// ```no_run
    /// use laravel::prelude::*;
    /// use laravel_game_server::prelude::*;
    ///
    /// # async fn example(match_id: laravel::str::Ulid, player: u64) -> laravel::Result<Json<Seat>> {
    /// let game_match = GameMatch::find_or_fail(match_id).await?;
    /// Ok(Json(game_match.seat(player).await?))
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::MatchEnded`] once the match completed or was abandoned, and [`Error::Invalid`]
    /// for a player who isn't in it.
    pub async fn seat(&self, player: impl ToString) -> laravel::Result<Seat> {
        let player = player.to_string();
        if self.state != MatchState::Allocated {
            return Err(Error::MatchEnded {
                match_id: self.id.to_string(),
                state: self.state,
            }
            .into());
        }
        if !self.players.contains(&player) {
            return Err(Error::invalid(
                "That player isn't in that match.",
                format!(
                    "game_match.seat({player:?}): match {} has the players {:?}: give one of them",
                    self.id, self.players.0
                ),
            )
            .into());
        }
        // The match's server, whatever organization is current: the match's own.
        let server = unscoped(GameServer::find(self.server_id))
            .await?
            .ok_or_else(|| laravel::Error::msg("the match's server is gone"))?;
        let expires_at = expiry(laravel::now().timestamp())?;
        Ok(Seat {
            match_id: self.id,
            token: join_token(&server, self.id, &player, expires_at),
            player,
            address: server.address,
            ports: server.ports.0,
            expires_at,
        })
    }
}
