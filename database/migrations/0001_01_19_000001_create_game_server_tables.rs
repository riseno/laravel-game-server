use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // `organization_id` is 0 outside an organization, so the indexes that start with it cover
    // every row. The lengths keep the indexes under MySQL's 3,072 bytes in utf8mb4.
    //
    // A fleet's keys: the secret only as its SHA-256.
    tx.schema()
        .create("game_fleet_keys", |table| {
            table.ulid("id").primary();
            table.big_integer("organization_id").default(0);
            table.string("fleet").length(64);
            table.string("key_hash").length(64);
            table.timestamp("last_used_at").nullable();
            table.timestamp("revoked_at").nullable();
            table.timestamps();
            table
                .index(["organization_id", "fleet"])
                .name("game_fleet_keys_fleet_index");
        })
        .await?;
    // One row per registered server process; one that registers again is a new row.
    tx.schema()
        .create("game_servers", |table| {
            table.ulid("id").primary();
            table.big_integer("organization_id").default(0);
            table.string("fleet").length(64);
            // The key it registered with: revoking the key drains its servers.
            table.ulid("fleet_key_id");
            table.string("region").length(64);
            table.string("address").length(253);
            table.json("ports");
            table.json("labels");
            table.integer("capacity");
            table.integer("matches").default(0);
            table.string("state").length(16);
            table.string("token_hash").length(64);
            // Encrypted with the app key: allocation signs join tokens with it.
            table.text("signing_secret");
            table.big_integer("heartbeats").default(0);
            table.timestamp("last_heartbeat_at");
            table.timestamp("healthy_until");
            table.timestamp("ready_at").nullable();
            table.timestamp("ended_at").nullable();
            table.timestamps();
            // Allocation's candidates: live servers of a region with a recent heartbeat.
            table
                .index(["organization_id", "region", "state", "healthy_until"])
                .name("game_servers_allocation_index");
            // The sweeper's: live servers whose heartbeats stopped, across organizations.
            table
                .index(["state", "healthy_until"])
                .name("game_servers_sweep_index");
            table.index(["ended_at"]).name("game_servers_prune_index");
            table
                .index(["fleet_key_id", "state"])
                .name("game_servers_fleet_key_index");
        })
        .await?;
    // A server's labels, its fleet's and its own, one row each, so allocation matches them with
    // the same SQL on every database.
    tx.schema()
        .create("game_server_labels", |table| {
            table.id();
            table.ulid("server_id");
            table.string("key").length(63);
            table.string("value").length(63);
            table
                .unique(["server_id", "key"])
                .name("game_server_labels_unique");
            table
                .index(["key", "value", "server_id"])
                .name("game_server_labels_match_index");
        })
        .await?;
    // One row per allocated match. `server_id`, `fleet` and `region` are NULL only inside the
    // allocation's transaction, which writes the row first and the server it got after.
    tx.schema()
        .create("game_matches", |table| {
            table.ulid("id").primary();
            table.big_integer("organization_id").default(0);
            table.string("allocation_key").length(128).nullable();
            table.ulid("server_id").nullable();
            table.string("fleet").length(64).nullable();
            table.string("region").length(64).nullable();
            table.json("players");
            table.json("teams");
            table.json("session");
            table.string("state").length(16);
            table.timestamp("allocated_at");
            table.timestamp("ended_at").nullable();
            table.timestamps();
            // A retry with the key finds the match; NULLs don't collide.
            table
                .unique(["organization_id", "allocation_key"])
                .name("game_matches_allocation_key_unique");
            // A server's matches, for its heartbeats and its end.
            table
                .index(["server_id", "state"])
                .name("game_matches_server_index");
        })
        .await?;
    // One result per match: a second report finds the first.
    tx.schema()
        .create("match_results", |table| {
            table.id();
            table.big_integer("organization_id").default(0);
            table.ulid("match_id").unique();
            table.ulid("server_id");
            table.json("placements");
            table.json("scores");
            table.json("stats");
            table.timestamps();
        })
        .await?;
    // The end of each match, `MatchCompleted` or `MatchAbandoned`, written in the transaction that
    // ended it and published after, at least once: a match ends once, so one row a match.
    tx.schema()
        .create("game_server_outbox", |table| {
            table.id();
            table.ulid("match_id").unique();
            table.string("name").length(64);
            table.long_text("payload");
            table.big_integer("attempts").default(0);
            table.timestamp("locked_until").nullable();
            table.timestamp("published_at").nullable();
            table.text("last_error").nullable();
            table.timestamp("created_at");
            table
                .index(["published_at", "id"])
                .name("game_server_outbox_publish_index");
        })
        .await
}
