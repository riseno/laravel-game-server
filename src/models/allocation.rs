//! `GameServers::allocate`: a match on a ready server, safe on any number of app servers. Step 2
//! builds it; the signatures are the sketch's.

use std::collections::BTreeMap;

use laravel::str::Ulid;
use laravel::time::Timestamp;
use laravel_game_server_client::protocol::Team;
use serde::Serialize;

/// The facade of the app's side: [`allocate`](Self::allocate) a match on a ready server.
///
/// ```no_run
/// use laravel_game_server::prelude::*;
///
/// # async fn example(players: Vec<u64>) -> laravel::Result<()> {
/// let allocation = GameServers::allocate(AllocationRequest::new("eu").players(&players)).await?;
/// # Ok(()) }
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub struct GameServers;

impl GameServers {
    /// Allocate a match on a live server of the request's region (and fleet and labels) with a
    /// free slot, in one transaction that claims the slot, so no two matches get it on any number
    /// of app servers. A retry with the same allocation key returns the same allocation.
    ///
    /// # Errors
    ///
    /// [`Error::NoServerReady`](crate::Error::NoServerReady) when no server has a free slot: try
    /// again in a moment. [`Error::AllocationKeyUsed`](crate::Error::AllocationKeyUsed) for the
    /// key of a match that ended, and `Invalid` for a request that can't be a match. With the
    /// `organization` feature, only the current organization's servers: outside one, organization
    /// `0`'s.
    pub async fn allocate(request: AllocationRequest) -> laravel::Result<Allocation> {
        let _ = request;
        todo!("step 2")
    }
}

/// What a match needs: a region, and the fleet, labels, players, teams and session it asks for.
///
/// ```
/// use laravel_game_server::AllocationRequest;
///
/// let request = AllocationRequest::new("eu")
///     .label("mode", "ranked")
///     .allocation_key("ticket-81")
///     .team("red", [7, 9])
///     .team("blue", [12, 14])
///     .session(serde_json::json!({ "map": "dust" }));
/// ```
#[derive(Clone, Debug, PartialEq)]
#[must_use]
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
    /// A match in `region`, such as `eu`: a fleet's region.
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

    /// Only a server of the fleet `fleet`.
    ///
    /// ```
    /// let request = laravel_game_server::AllocationRequest::new("eu").fleet("eu-ranked");
    /// ```
    pub fn fleet(mut self, fleet: impl Into<String>) -> Self {
        self.fleet = Some(fleet.into());
        self
    }

    /// Only a server with the label `key` of `value`, its fleet's or its own.
    ///
    /// ```
    /// let request = laravel_game_server::AllocationRequest::new("eu").label("version", "1.4.2");
    /// ```
    pub fn label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(key.into(), value.into());
        self
    }

    /// The caller's key for the match, such as its matchmaking ticket: a retry with it returns the
    /// same allocation, while the match lasts.
    ///
    /// ```
    /// let request = laravel_game_server::AllocationRequest::new("eu").allocation_key("ticket-81");
    /// ```
    pub fn allocation_key(mut self, key: impl Into<String>) -> Self {
        self.allocation_key = Some(key.into());
        self
    }

    /// The match's players, by the app's ids for them, such as user ids.
    ///
    /// ```
    /// let players: Vec<u64> = vec![7, 9];
    /// let request = laravel_game_server::AllocationRequest::new("eu").players(&players);
    /// ```
    pub fn players<P: ToString>(mut self, players: impl IntoIterator<Item = P>) -> Self {
        self.players
            .extend(players.into_iter().map(|player| player.to_string()));
        self
    }

    /// A team of the match, `name`, and its players, who are the match's players too.
    ///
    /// ```
    /// let request = laravel_game_server::AllocationRequest::new("eu").team("red", [7, 9]).team("blue", [12, 14]);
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
    /// let request = laravel_game_server::AllocationRequest::new("eu").session(serde_json::json!({ "map": "dust" }));
    /// ```
    pub fn session(mut self, session: serde_json::Value) -> Self {
        self.session = session;
        self
    }
}

/// Where a match got: its server, the address and ports players connect to, and each player's
/// join token. Send each player **its own** token, never the whole map.
///
/// ```no_run
/// use laravel_game_server::prelude::*;
///
/// # async fn example(players: Vec<u64>) -> laravel::Result<()> {
/// let allocation = GameServers::allocate(AllocationRequest::new("eu").players(&players)).await?;
/// let port = allocation.ports["game"];
/// let token = &allocation.join_tokens["7"];
/// println!("connect to {}:{port} with {token}", allocation.address);
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Allocation {
    pub match_id: Ulid,
    pub server_id: Ulid,
    pub fleet: String,
    pub region: String,
    pub address: String,
    pub ports: BTreeMap<String, u16>,
    /// Each player's join token, by player.
    pub join_tokens: BTreeMap<String, String>,
    pub join_tokens_expire_at: Timestamp,
}
