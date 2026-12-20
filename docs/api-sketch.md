# API sketch

**This is the pre-code design of 0.1.0, kept as a record of why it is as it is**: the public API of
both crates, the HTTP API between them, the concepts they have and the ones they leave out. It was
written before the code, and the code differs in places (the client is on hyper, not reqwest, and
the security review and the dogfood test changed some calls). The [README](../README.md) and
[docs/api.md](api.md) describe what shipped, and win wherever they differ.

Two crates, one repo:

- **`laravel-game-server`**, in the Laravel Rust app: fleets, registration, allocation, join
  tokens, heartbeats, the sweeper and results.
- **`laravel-game-server-client`**, in the match server (plain tokio or Bevy): no Laravel
  dependency, just reqwest, tokio, serde and HMAC, and a fake for tests. Non-Rust servers (Unity,
  Godot, Unreal) speak the same HTTP API, which [The HTTP API](#the-http-api) documents.

## Both crates in one screen

```rust,ignore
// ---- The app (laravel-game-server) ----
use laravel_game_server::prelude::*;

providers.add(                                                     // src/app.rs; then `laravel migrate`
    GameServerServiceProvider::new()
        .fleet(Fleet::define("eu-ranked").region("eu").label("mode", "ranked"))
        .fleet(Fleet::define("us-casual").region("us-east").heartbeat_every(2.seconds())),
);
// laravel game-server:fleet-key eu-ranked   -> prints a fleet key once; give it to the match servers

let allocation = GameServers::allocate(AllocationRequest::new("eu").players(&players)).await?;
// Allocation { match_id, address, ports, join_tokens, .. }: send each player its address and token
// Err(error) if error.is_no_server_ready() => retry in a moment

#[listener]
async fn record(event: Event<MatchCompleted>) -> laravel::Result<()> { /* event.result.placements */ Ok(()) }
// MatchAbandoned { game_match, reason } when a server died or left mid-match: hand the players back

// ---- The match server (laravel-game-server-client) ----
use laravel_game_server_client::prelude::*;

let server = GameServer::register(
    Registration::new("https://app.example.com/game", fleet_key).address("203.0.113.7").port("game", 7777),
).await?;                                                          // heartbeats start in the background
server.ready().await?;
while let Some(assignment) = server.next_assignment().await? {     // the match the app allocated here
    let join = server.verify_join(&token).await?;                  // per player, checked locally
    server.report(&assignment).place("7", 1).place("9", 2).score("7", 30).await?;
}
server.shutdown().await?;
```

## Concepts, and only these

| Concept | Crate | What it is |
| --- | --- | --- |
| `Fleet` | app | A kind of match server, defined in code: its region, labels, and heartbeat period and threshold |
| `FleetKey` | app | A model: a long secret a fleet's servers register with, stored as its SHA-256, one fleet's |
| `GameServer` | app | A model: one registered match server process, its address, ports, labels, capacity and state |
| `ServerState` | both | `registering`, `ready`, `allocated`, `draining`, `shutdown`, `unhealthy` |
| `GameServers` | app | The facade: `allocate` |
| `AllocationRequest` / `Allocation` | app | What a match needs (region, labels, players, teams, session) and where it got (server, address, ports, join tokens) |
| `GameMatch` | app | A model: one allocated match on one server, with its players, teams and session |
| `MatchResult` | app | A model: a match's reported result, one per match: placements, scores, stats |
| `MatchCompleted` / `MatchAbandoned` | app | The events once a match is reported, or handed back because its server died or left |
| `ServerTokens` | app | The `RequestGuard` that authenticates match servers by their server token |
| `GameServer` | client | The match server's handle: register, ready, assignments, verify joins, report, shut down |
| `Registration` | client | What the server tells the app at registration: address, ports, labels, capacity |
| `Assignment` | client | A match the app allocated to this server: its id, players, teams and session |
| `Join` | client | A verified join token: the match, the player and the expiry |
| `FakeApp` | client | The test fake: assigns matches, signs join tokens, records reports |

## Names, and why

- **`Fleet::define(name)`**: Agones' and PlayFab's word for a group of like servers, and the
  owner's line. Defined in code on the provider, as laravel-leaderboard's boards are: a typo is a
  boot error, not a row.
- **`register`, `ready`, `shutdown`**: Agones SDK's `Ready()` and `Shutdown()`, GameLift's
  `ProcessReady`. Registration says who the server is; `ready` says it can take a match.
- **`allocate`**: Agones' `GameServerAllocation` and PlayFab's `RequestMultiplayerServer`. The
  allocation key is PlayFab's session id: a retry with the same key returns the same server.
- **`next_assignment`**: what Agones' `WatchGameServer` and PlayFab's `ReadyForPlayers` give a
  server: the match it's allocated. It arrives on the heartbeat, as polling (owner's rule).
- **`verify_join`**: GameLift's `AcceptPlayerSession`, but local: the token is HMAC-signed with
  the server's own secret, so the server checks it without calling the app.
- **`report`**: the result, as Nakama and Steam have servers write it. `place`, `score` and
  `stats` are what laravel-leaderboard and laravel-matchmaking read from it.
- **`GameMatch`**, not `Match`: `match` is a keyword, and the table is `game_matches`.
- **Two `GameServer`s**: the app's model and the match server's handle are on the two ends of one
  thing, each in its own crate's prelude; no program but the integration test uses both.

## The app crate: `laravel-game-server`

### Setup (foundation, ✓)

```rust,ignore
GameServerServiceProvider::new() -> Self                                       // ✓
    .fleet(Fleet) -> Self                                                      // ✓ boot refuses two of one name

Fleet::define(name: impl Into<String>) -> Fleet                                // ✓
Fleet .region(impl Into<String>)                                               // ✓ required
      .label(key: impl Into<String>, value: impl Into<String>)                 // ✓ every server of the fleet has it
      .heartbeat_every(impl Into<ExactDuration>)                               // ✓ default 5 s, 1 to 60 whole seconds
      .unhealthy_after(missed: u32)                                            // ✓ default 3, 1 to 10
```

Boot refuses, with an error that names the fleet and what to fix:

- a name that isn't 1 to 64 of `a-z`, `0-9`, `-`, `_` and `.`; two fleets of one name;
- a fleet without a region, or a region that isn't 1 to 64 of those characters;
- a label key that isn't 1 to 63 of `a-z`, `0-9`, `-`, `_`, `.` and `/`, or a value over 63
  characters or with a control character; more than 32 labels;
- a heartbeat outside 1 to 60 seconds, or not whole seconds; `unhealthy_after` outside 1 to 10;
- a `GAME_SERVER_*` setting out of range.

A server is **unhealthy** once `heartbeat_every × unhealthy_after` (15 s by default, as Agones'
5 s × 3) has passed since its last heartbeat.

### Settings (`GameServerConfig`, ✓)

| Variable | Default | What it sets |
| --- | --- | --- |
| `GAME_SERVER_PATH` | `/game` | Where the match servers' routes are |
| `GAME_SERVER_JOIN_TOKEN_TTL_SECONDS` | `300` | How long a join token is good for: 30 to 86,400 |
| `GAME_SERVER_REGISTRATIONS_PER_MINUTE` | `120` | Registrations each client IP may make a minute: 1 or more |
| `GAME_SERVER_REQUESTS_PER_MINUTE` | `600` | Requests each registered server may make a minute, on all its routes: 1 or more |
| `GAME_SERVER_PRUNE_AFTER_DAYS` | `7` | How long `game-server:prune` keeps a server that ended: 1 to 3,650 |

### Fleet keys (foundation, ✓; owner's decision 1)

```rust,ignore
FleetKey::issue(fleet: &str) -> NewFleetKey                                    // ✓ async; UnknownFleet for an undefined fleet
NewFleetKey { key: FleetKey, plain_text: String }                              // ✓ Debug hides plain_text
fleet_key.revoke() -> PendingRevoke   .now()   .await -> Revoked             // ✓ security review: its servers drain, or stop with now()
FleetKey fields: id: Ulid, organization_id, fleet, last_used_at, revoked_at, created_at, updated_at   // ✓
```

```text
laravel game-server:fleet-key eu-ranked                    # prints the new key once, and its id
laravel game-server:fleet-key eu-ranked --revoke 01K7X..   # revokes one; its servers drain
laravel game-server:fleet-key eu-ranked --revoke 01K7X.. --now   # and shut down at once
laravel game-server:fleet-key eu-ranked --organization 3   # with the organization feature
```

- A key is `{id}|{secret}`, as Sanctum's tokens are: the id finds the row, and the secret's SHA-256
  is compared with the stored one in constant time (`subtle`). The secret is 48 random
  characters. The plain key exists only in the command's output and `NewFleetKey`.
- A fleet can have several keys at once, so one can be rotated: issue the new one, move the
  servers to it, revoke the old one. Revoking stops new registrations with it, and drains the
  servers it registered (owner's decision, security review): one with a match is `draining`,
  takes no new match, reports its matches and shuts down with the last; one without shuts down
  now. `--now` shuts them all down and abandons their matches.
- With the `organization` feature, a key belongs to the organization current when it was issued
  (the command's `--organization`); with none current it's refused (security review). A
  server registered with it belongs to that organization and acts only in it: **the organization
  comes from the key, never from anything the server sends** (owner's decision 1).

### Registration and lifecycle (foundation, ✓)

`POST {path}/servers` with the fleet key registers a server; [The HTTP API](#the-http-api) has the
bodies. The server's states:

```text
registering ──ready──▶ ready ──allocate──▶ allocated ──last match ends──▶ ready
     │                   │                     │
     │                   └──── key revoked ────┴──▶ draining ──last match ends──▶ shutdown
     └───────────────────┴─────────────────────┴──▶ shutdown   (it deregisters, or then_shutdown)
                                               └──▶ unhealthy  (it missed its heartbeats: final)
```

- **registering**: just registered, loading. Heartbeats keep it alive; it gets no match.
- **ready**: `POST .../ready` (the client's `server.ready()`). It can take a match.
- **allocated**: it has one match or more; with `capacity` over 1 it can take more until it has
  `capacity`. When its last match ends, it's **ready again by itself** (owner's decision 2).
- **draining**: its fleet key was revoked while it had a match (security review). It takes no new
  match and reports the ones it has; with the last, it's shutdown.
- **shutdown**: it deregistered, its last report said `then_shutdown`, or its key was revoked.
  Final.
- **unhealthy**: the sweeper saw its heartbeats stop. Final: **a live server re-registers** and
  gets a new id, as Agones never reuses an unhealthy GameServer. Its unfinished matches are handed
  back with `MatchAbandoned`.

`ServerState::is_live()` is `registering | ready | allocated | draining`. A request from a server that isn't
live answers `410 server_gone`, which tells it to register again. A server's `capacity` is 1
unless it registers with more (1 to 100).

```rust,ignore
GameServer fields: id: Ulid, organization_id, fleet, region, address, ports: Json<BTreeMap<String, u16>>,   // ✓
                   labels: Json<BTreeMap<String, String>>, capacity: i32, matches: i32, state: ServerState,
                   heartbeats: i64, last_heartbeat_at, healthy_until, ready_at, ended_at, created_at, updated_at
                   // and, never serialized: token_hash, signing_secret: Encrypted<String>
ServerState::{Registering, Ready, Allocated, Shutdown, Unhealthy}  .is_live()                             // ✓
ServerTokens: RequestGuard<User = GameServer>                                                             // ✓
```

- A server's labels are its fleet's plus its own from registration (such as `version` or `map`);
  it can't set a key its fleet sets (`422`). Up to 32, the same rules as a fleet's.
- `ServerTokens` is public, so an app can put its own match-server routes behind
  `Authenticate::via::<ServerTokens>()` and take `Authenticated<GameServer>`. A missing or wrong
  token is `401 unknown_server_token`, the same body whatever was wrong.
- The signing secret is stored encrypted with the app key (`Encrypted<String>`), as allocation
  needs it to sign join tokens; the server token only as its SHA-256. Neither is ever serialized,
  logged, in an error or in an event, and the registration's answer is the only place they appear.

### Allocation (step 2)

```rust,ignore
GameServers::allocate(AllocationRequest) -> Allocation                         // async
AllocationRequest::new(region: impl Into<String>) -> AllocationRequest
    .fleet(impl Into<String>)                       // only that fleet's servers
    .label(key, value)                              // only servers with every label asked for
    .allocation_key(impl Into<String>)              // a retry with it returns the same allocation
    .players(ids: impl IntoIterator<Item: ToString>)  // 1 to 1,000 players, each once
    .team(name, ids: impl IntoIterator<Item: ToString>)  // adds the team and its players
    .session(serde_json::Value)                     // up to 16 KB, handed to the server as is
Allocation { match_id: Ulid, server_id: Ulid, fleet, region, address, ports: BTreeMap<String, u16>,
             join_tokens: BTreeMap<String, String>, join_tokens_expire_at: Timestamp }   // Serialize
GameMatch fields: id: Ulid, organization_id, allocation_key: Option<String>, server_id: Ulid, fleet,      // ✓
                  region, players: Json<Vec<String>>, teams: Json<Vec<Team>>, session: Value,
                  state: MatchState, allocated_at, ended_at, created_at, updated_at
MatchState::{Allocated, Completed, Abandoned}                                                             // ✓
Team { name: String, players: Vec<String> }                                                               // ✓ the client's, re-exported
```

- It picks a live server of the region (and the fleet, if asked) that has every label asked for,
  has had a heartbeat within its threshold (`healthy_until > now`), and has a free slot
  (`matches < capacity`), fullest first, then oldest: Agones' default Packed. In **one
  transaction**: it writes the match row first, then selects the server
  `FOR UPDATE SKIP LOCKED`, then claims it with one conditional `UPDATE` (`matches = matches + 1`,
  `state = allocated`, on the same conditions) that must count one row. A server's slot is never
  given to two matches, on any number of app servers.
- **`NoServerReady`** (`503 no_server_ready`) when no server qualifies; nothing is written. The
  caller retries in a moment (laravel-matchmaking keeps the ticket matched meanwhile).
- **The allocation key**: unique per organization. A retry with a key whose match is still
  allocated, and the same players in any order, returns that allocation (the same server and
  match, with fresh join tokens); other players, or a match that ended, get
  `409 allocation_key_used` (security review: a key alone gave its players' join tokens). Two
  allocations with one key at once make one match: the second waits on the unique index, then
  reads the first's.
- **Join tokens**: one per player, signed with the server's secret, holding the match, the player
  and the expiry (`GAME_SERVER_JOIN_TOKEN_TTL_SECONDS`). Send each player **its own** token, with
  the address and port; never the whole map.
- Players are opaque ids to the crate (an app's user ids, as strings): 1 to 64 characters, no
  control characters. A team's players are among the match's; a player is on one team at most.
- With the `organization` feature, only the current organization's servers: outside one,
  organization `0`'s.

### Heartbeats, the sweeper, results (step 3)

The routes are in [The HTTP API](#the-http-api). What they do:

- **A heartbeat** is one conditional `UPDATE` on a live server: `last_heartbeat_at = now`,
  `healthy_until = now + period × threshold`, `heartbeats = heartbeats + 1` (so MySQL counts it as
  changed even on a clock that stands still). It answers the server's state and **every match it
  has now** (`state = allocated`), not only new ones: a lost answer loses nothing, and the client
  crate turns the new ones into assignments. Not live: `410 server_gone`.
- **The sweeper**, `game-server:sweep`, every five seconds `on_one_runner()`: for each live server
  with `healthy_until < now`, one conditional `UPDATE` to `unhealthy` (on the same condition, so a
  heartbeat that committed first wins), and in the same transaction its `allocated` matches become
  `abandoned`; `MatchAbandoned { reason: ServerUnhealthy }` for each, through the outbox, as the
  match's organization. Two sweepers at once mark each server once.
- **A result**, `POST {path}/matches/{match}/result`: inserts the `match_results` row first
  (unique on the match id), then ends the match (`allocated` to `completed`) and frees its slot
  (`matches = matches − 1`, `allocated` to `ready` at 0), and writes `MatchCompleted` to the
  outbox, in one transaction. **Reported twice, applied once**: the second report answers
  `200` with `recorded: false` and the first's result. A match of another server is `404
  unknown_match`; an abandoned one is `409 match_ended` (its players were handed back).
- **`then_shutdown`** in the result's body puts the server in `shutdown` in the same transaction,
  so no allocation lands between the report and the shutdown on any app server (owner's
  decision 2); any other match it still had is abandoned with `ServerShutdown`. With `capacity`
  over 1, report the others first.
- **Deregister**, `DELETE {path}/servers/{server}`: `shutdown`, and its `allocated` matches are
  abandoned with `MatchAbandoned { reason: ServerShutdown }`.
- **`game-server:prune`**, daily `on_one_runner()`: deletes servers that ended more than
  `GAME_SERVER_PRUNE_AFTER_DAYS` ago, and their labels, 1,000 a statement, and the outbox's events
  published before then. Matches and results stay.
- A result's placements name the match's players, each once, at places 1 or more (ties share a
  place); scores name the match's players; stats are any JSON up to 16 KB.

```rust,ignore
MatchResult fields: id, organization_id, match_id: Ulid, server_id: Ulid, placements: Json<Vec<Placement>>,   // ✓
                    scores: Json<BTreeMap<String, i64>>, stats: Value, created_at, updated_at
Placement { player: String, place: u32 }                                                                       // ✓ the client's, re-exported
```

### Events (types: foundation, ✓; dispatched by step 3)

| Event | Fields | When |
| --- | --- | --- |
| `MatchCompleted` | `game_match: GameMatch`, `result: MatchResult` | at least once per match, once the result's commit is in |
| `MatchAbandoned` | `game_match: GameMatch`, `reason: AbandonReason` (`ServerUnhealthy`, `ServerShutdown`) | at least once per match, once the commit that ended it is in |

At least once (owner's decision, security review), as laravel-shop's `shop_outbox`: the event is a
`game_server_outbox` row written in the transaction that ended the match, published after the
commit, and again by the `game-server:outbox` tick (every second) after a crash or a listener's
failure, once its 60 s lease runs out. A match ends once, so `match_id` is unique there.

Both carry the organization in `game_match.organization_id`, and their listeners run in it. Neither
carries a token or secret. A listener keys its work by `game_match.id`, the same on each delivery: laravel-leaderboard and
laravel-matchmaking will listen to `MatchCompleted` (each behind its own feature, later), and this
crate depends on neither.

```rust,ignore
#[listener]
async fn requeue(event: Event<MatchAbandoned>) -> laravel::Result<()> {
    for player in event.game_match.players.iter() { /* put back in the queue */ }
    Ok(())
}
```

### Testing an app (step 2, step 3)

```rust,ignore
laravel_game_server::testing::ready_server("eu-ranked").await -> TestServer   // step 2: registered and ready, as a real one
TestServer { id: Ulid, token: String, signing_secret: String }
laravel_game_server::testing::sweep().await                                   // step 3: runs the sweeper now
```

`ready_server` goes through the same code as `POST {path}/servers`, so `allocate` finds it;
`signing_secret` lets a test verify a join token with the client crate's `JoinToken::verify`.

### Organizations (feature `organization`, foundation ✓)

Fleet keys, servers, matches and results belong to an organization (`0` without the feature). A
key belongs to the organization current when it was issued (refused outside one); a server to its
key's organization; a match to the organization current at `allocate`, which only sees that
organization's servers. The match servers' routes run as the server's organization, so its
matches, results and events are that organization's and nothing it sends can change it. The
sweeper runs across organizations and dispatches each `MatchAbandoned` as its match's organization. With the feature,
laravel-organization 0.2's guard covers the four models (`#[belongs_to_organization]`), and the
crate's own writes name their organization.

### Errors (foundation, ✓)

`Error`, with `GameServerError` on `laravel::Error` (`error.is_no_server_ready()` and one `is_*`
for each), `Error::from_laravel(&error)`, `error.message()` in plain words, and `error.code()` for
a client. A refusal on the match servers' routes is always JSON; elsewhere JSON when the request
expects it: `{"message", "error", ..fields}`. Nothing secret is in a message or a field.

| Variant | Status | Code |
| --- | --- | --- |
| `UnknownFleet { fleet }` | 404 | `unknown_fleet` |
| `UnknownFleetKey` | 401 | `unknown_fleet_key` |
| `UnknownServerToken` | 401 | `unknown_server_token` |
| `ServerGone { state }` | 410 | `server_gone` |
| `NoServerReady { region, fleet, labels }` | 503 | `no_server_ready` |
| `AllocationKeyUsed { allocation_key, match_id, state }` | 409 | `allocation_key_used` |
| `UnknownMatch { match_id }` | 404 | `unknown_match` |
| `MatchEnded { match_id, state }` | 409 | `match_ended` |
| `Invalid { reason, message }` | 422 | `invalid_game_server_input` |
| `Config { setting, message }` | 500 | `game_server_misconfigured` |

## The HTTP API

Every route is under `GAME_SERVER_PATH` (`/game`), outside the `web` group (no session, no CSRF),
JSON in and out. Every answer is wrapped in `data`, as laravel-leaderboard's are. Auth is
`Authorization: Bearer <token>`: the fleet key to register, the server token after.

| Route | Auth | Body | Answer |
| --- | --- | --- | --- |
| `POST /servers` | fleet key | `{address, ports: {name: port}, capacity?, labels?}` | `201 {data: Registered}` (✓) |
| `POST /servers/{server}/ready` | server token | `{}` | `200 {data: ServerStatus}` (✓) |
| `POST /servers/{server}/heartbeat` | server token | `{}` | `200 {data: ServerStatus}` (step 3) |
| `DELETE /servers/{server}` | server token | none | `200 {data: ServerStatus}` (step 3) |
| `POST /matches/{match}/result` | server token | `{placements, scores?, stats?, then_shutdown?}` | `200 {data: Reported}` (step 3) |

```text
Registered   {id, token, signing_secret, fleet, region, labels, capacity, state, heartbeat_seconds, unhealthy_after}
ServerStatus {state, matches: [Assignment]}
Assignment   {match_id, players: [player], teams: [{name, players}], session}
Reported     {match_id, recorded: bool}
Error        {message, error, ..fields}          // 401, 404, 409, 410, 422, 429, 503
```

- **Registered** is the only answer with `token` and `signing_secret`: keep them in memory.
- **Rate limits**: `GAME_SERVER_REGISTRATIONS_PER_MINUTE` per fleet key on registration (once the
  key is checked, so requests without it can't spend the servers' minute: security review),
  `GAME_SERVER_REQUESTS_PER_MINUTE` per server on the rest, `429` past them.
  The limits need a shared cache store (`database` or `redis`) on several app servers.
- `{server}` in a path must be the token's server, else `401 unknown_server_token`.
- **A join token** is `v1.<payload>.<signature>`: `payload` is base64url (no padding) of the JSON
  `{"m": match_id, "p": player, "x": expiry as Unix seconds}`, and `signature` is base64url of
  HMAC-SHA256 over `v1.<payload>`, keyed with the server's `signing_secret` as UTF-8 bytes. A
  server checks the signature in constant time, then `x` against its clock.
- The protocol's types are the client crate's `protocol` module (foundation, ✓), which the app
  crate serializes too, so the two can't drift.

## The client crate: `laravel-game-server-client`

### Wire types and join tokens (foundation, ✓)

```rust,ignore
laravel_game_server_client::protocol::{RegisterRequest, Registered, ServerStatus, Assignment, Team,
    ReportRequest, Placement, Reported, ServerState, ErrorBody, Data}                       // ✓ serde
JoinToken::sign(secret: &str, join: &Join) -> String                                    // ✓ the app signs
JoinToken::verify(secret: &str, token: &str, now: SystemTime) -> Result<Join, Error>    // ✓ constant time
Join { match_id: String, player: String, expires_at: u64 }                              // ✓ Unix seconds
```

### The match server (step 4)

```rust,ignore
GameServer::register(Registration) -> Result<GameServer>         // async; heartbeats start at once
Registration::new(api_url: impl Into<String>, fleet_key: impl Into<String>)
    .address(impl Into<String>)                                  // required: where players connect
    .port(name: impl Into<String>, port: u16)                    // one or more
    .label(key, value)                                           // the server's own labels
    .capacity(u32)                                               // matches at once, default 1
server.id() -> &str
server.state() -> ServerState                                    // as the app last answered
server.ready() -> Result<()>                                     // async
server.next_assignment() -> Result<Option<Assignment>>           // async; Ok(None) after shutdown()
server.assignments() -> Vec<Assignment>                          // the matches it has now
server.verify_join(token: &str) -> Result<Join>                  // async: local, see below
server.report(&Assignment) -> PendingReport                      // awaits to Result<()>
PendingReport .place(player, place: u32) .place_team(team, place: u32) .score(player, i64)
              .stats(serde_json::Value) .then_shutdown()
server.shutdown() -> Result<()>                                  // async; deregisters, stops heartbeats
GameServer: Clone + Send + Sync                                  // share it with the game's tasks
```

- **Heartbeats** run on a tokio task from `register` on, every `heartbeat_seconds` the app gave.
  A failed heartbeat (the network, a `5xx`) is logged with `tracing` and retried on the next tick;
  the app's sweeper is the only judge of health. A `410` ends the task: `next_assignment` then
  returns `Err(Error::Gone)`, and the server registers again (a new `GameServer`).
- **Assignments**: each heartbeat's answer lists the server's matches; one it hasn't seen is
  queued for `next_assignment`, once.
- **`verify_join`** checks the token's signature and expiry locally, then that its match is one
  of this server's. A player can arrive before the heartbeat that brings their match, so for a
  match it doesn't know yet it sends one heartbeat at once and looks again: no call per player in
  the common case, and no player refused for arriving early. Otherwise `Error::UnknownMatch`.
- **`report`** is safe to retry (the app applies a result once). `then_shutdown()` makes it the
  server's last request: the app takes it out in the same transaction (owner's decision 2), and
  `next_assignment` returns `Ok(None)`.
- A Bevy server runs `GameServer` on a tokio runtime (such as `bevy_tokio_tasks`) and passes
  assignments to its systems over a channel; nothing depends on Bevy.

```rust,ignore
pub enum Error {
    Refused { status: u16, code: String, message: String },   // the app's JSON refusal, such as unknown_fleet_key
    Gone,                                                     // 410: the app took this server out; register again
    InvalidJoinToken,                                         // not a token, or not signed by this server
    JoinTokenExpired { match_id: String, player: String },
    UnknownMatch { match_id: String },                        // signed, but not one of this server's matches
    ShutDown,                                                 // called after shutdown()
    Invalid(String),                                          // a registration the app would refuse
    Http(reqwest::Error),
}
```

### The fake (step 4)

```rust,ignore
let (server, app) = GameServer::fake();               // a registered, ready server and the app it talks to
let assignment = app.assign(Assignment::new(["7", "9"]).team("red", ["7"]).session(json!({"map": "dust"})));
let token = app.join_token(&assignment.match_id, "7");
server.verify_join(&token).await?;                    // Ok(Join { player: "7", .. })
server.report(&assignment).place("7", 1).await?;
assert_eq!(app.report(&assignment.match_id).unwrap().placements[0].place, 1);
app.take_out();                                       // as the sweeper would: next_assignment is Err(Gone)
```

It runs the same code as the real server above the HTTP layer, so a game's tests cover its match
logic without an app.

## Race-free on any number of app servers

- **Allocation**: the match row first (the allocation key's unique index serializes retries),
  then `FOR UPDATE SKIP LOCKED` on the server, then one conditional `UPDATE` that must count one
  row, all in one transaction. Two app servers never give one slot to two matches; servers skip
  each other's locked rows instead of waiting.
- **Heartbeat against the sweeper**: both are one conditional `UPDATE` of the server's row, so the
  database orders them. A heartbeat that commits first moves `healthy_until`, and the sweeper's
  condition fails; a sweep that commits first makes the heartbeat find no live row, and the server
  registers again. The sweeper never frees a server that just beat.
- **Results**: the insert is unique on the match id, and the match's state change is conditional,
  so a result reported twice, or on two app servers at once, is applied once, and its
  `MatchCompleted` row written once.
- **The outbox**: each publisher claims a row with one conditional `UPDATE` (unpublished and its
  lease free), so the tick on every app server at once sends each event once while its publisher
  lives.
- **`then_shutdown`** locks the server's row in the result's transaction, so an allocation either
  committed before it (and that match is abandoned with it) or skips the row.
- **No cache lock across servers**: the database cache store's lock deadlocks on MySQL in Laravel
  Rust 0.3.0, so every cross-server guard here is a row claim. `on_one_runner()` only saves work.
- **Clocks**: the app servers' clocks decide `healthy_until` and the sweep; a second of skew
  between app servers moves a sweep by a second. A match server's clock decides a join token's
  expiry.
- The tests race many apps as servers on SQLite, PostgreSQL 16 and MySQL 8.4.

## Not in the API, on purpose

- **Agones and GameLift adapters, reservations, player tracking, Packed or Distributed placement
  as a choice, draining for rollouts, autoscaling hints, an admin dashboard**: later (scope §7).
- **A push channel to servers**: polling on the heartbeat is the baseline (owner's rule); a match
  reaches its server within one heartbeat, and `verify_join` covers a player who arrives first.
- **A match time limit**: a live server that never reports keeps its slot until it's swept or
  shuts down. Later, if servers need it.
- **Changing a server's labels or capacity**: register again.
- **Fleets as rows**: fleets are code, keys are rows.
- **Ed25519 join tokens**: HMAC with a per-server secret (scope choice 5); public keys only matter
  if third parties run servers.
