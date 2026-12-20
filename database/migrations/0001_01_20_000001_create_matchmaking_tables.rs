use laravel::db::{Driver, Transaction};

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // Player ids and result keys compare exactly, as on PostgreSQL and SQLite: MySQL's default
    // collation ignores case and accents, so "Bob" and "bob" would be one player.
    let exact = match tx.driver() {
        Driver::MySql => Some("utf8mb4_0900_bin"),
        Driver::MariaDb => Some("utf8mb4_nopad_bin"),
        _ => None,
    };
    // `organization_id` is 0 until the `organization` feature, so the indexes that start with it
    // cover every row. The lengths keep the indexes under MySQL's 3,072 bytes in utf8mb4.
    //
    // One row per player of a ticket: a party's rows share `ticket_id`, and every change of status
    // is one conditional UPDATE of all of them. `queued` is 1 while the ticket is open and NULL
    // after, so the unique index allows one open ticket per player per queue (NULLs repeat on
    // every database).
    tx.schema()
        .create("matchmaking_tickets", |table| {
            table.id();
            table.ulid("ticket_id");
            table.big_integer("organization_id").default(0);
            table.string("queue").length(64);
            let player = table.string("player_id").length(64);
            if let Some(exact) = exact {
                player.collation(exact);
            }
            table.boolean("queued").nullable();
            table.string("status").length(16);
            table.string("reason").length(32).nullable();
            table.integer("size");
            table.double("player_rating");
            table.double("rating");
            table.json("regions");
            table.json("properties");
            table.ulid("matchup_id").nullable();
            table.integer("team").nullable();
            table.timestamp("expires_at");
            table.timestamp("matched_at").nullable();
            table.timestamp("ended_at").nullable();
            table.timestamps();
            table
                .unique(["organization_id", "queue", "player_id", "queued"])
                .name("matchmaking_tickets_open_unique");
            table
                .index(["ticket_id"])
                .name("matchmaking_tickets_ticket_index");
            // The matcher's: a queue's searching tickets, the longest-waiting first.
            table
                .index(["organization_id", "queue", "status", "created_at"])
                .name("matchmaking_tickets_queue_index");
            // The matcher's: which organizations have work in a queue.
            table
                .index(["queue", "status", "organization_id"])
                .name("matchmaking_tickets_work_index");
            table
                .index(["matchup_id"])
                .name("matchmaking_tickets_matchup_index");
            table
                .index(["ended_at"])
                .name("matchmaking_tickets_prune_index");
        })
        .await?;
    // One row per matchup the matcher made. `seats` is encrypted with the app key: each player's
    // own seat from the hand-off, such as a join token.
    tx.schema()
        .create("matchmaking_matchups", |table| {
            table.ulid("id").primary();
            table.big_integer("organization_id").default(0);
            table.string("queue").length(64);
            table.string("status").length(16);
            table.string("region").length(64).nullable();
            table.json("teams");
            table.json("players");
            table.json("tickets");
            table.json("properties");
            table.json("connection").nullable();
            table.long_text("seats").nullable();
            table.integer("hand_off_attempts").default(0);
            table.timestamp("hand_off_until").nullable();
            table.timestamp("locked_until").nullable();
            table.text("last_error").nullable();
            table.timestamp("found_at");
            table.timestamp("assigned_at").nullable();
            table.timestamp("completed_at").nullable();
            table.timestamps();
            // The matcher's: a queue's matchups whose hand-off is due.
            table
                .index(["organization_id", "queue", "status", "found_at"])
                .name("matchmaking_matchups_queue_index");
            table
                .index(["created_at"])
                .name("matchmaking_matchups_prune_index");
        })
        .await?;
    // The matcher's lease of each queue in each organization: one runner at a time.
    tx.schema()
        .create("matchmaking_queues", |table| {
            table.id();
            table.big_integer("organization_id").default(0);
            table.string("queue").length(64);
            table.string("runner").length(32).nullable();
            table.timestamp("locked_until").nullable();
            table.big_integer("runs").default(0);
            table.timestamp("last_run_at").nullable();
            table
                .unique(["organization_id", "queue"])
                .name("matchmaking_queues_unique");
        })
        .await?;
    // With laravel-organization's database for each organization, the central database's list of
    // the organizations matchmaking has been in: `noted` while one has work, so the matcher runs
    // those alone, and `NULL` once a run left it none.
    tx.schema()
        .create("matchmaking_organizations", |table| {
            table.big_integer("organization_id").primary();
            table.ulid("noted").nullable();
        })
        .await?;
    // One rating per player and queue.
    tx.schema()
        .create("matchmaking_ratings", |table| {
            table.id();
            table.big_integer("organization_id").default(0);
            table.string("queue").length(64);
            let player = table.string("player_id").length(64);
            if let Some(exact) = exact {
                player.collation(exact);
            }
            table.double("rating");
            table.double("deviation");
            table.double("volatility");
            table.integer("games").default(0);
            table.timestamps();
            table
                .unique(["organization_id", "queue", "player_id"])
                .name("matchmaking_ratings_unique");
        })
        .await?;
    // The results applied to the ratings, by their key: a second delivery finds the first.
    tx.schema()
        .create("matchmaking_results", |table| {
            table.id();
            table.big_integer("organization_id").default(0);
            table.string("queue").length(64);
            let key = table.string("result_key").length(128);
            if let Some(exact) = exact {
                key.collation(exact);
            }
            table.timestamp("created_at");
            table
                .unique(["organization_id", "queue", "result_key"])
                .name("matchmaking_results_unique");
            table
                .index(["created_at"])
                .name("matchmaking_results_prune_index");
        })
        .await?;
    // Each matchup's events, `found` and `assigned`, written in the transaction that made the
    // change and published after it, at least once, by each organization's run.
    tx.schema()
        .create("matchmaking_outbox", |table| {
            table.id();
            table.big_integer("organization_id").default(0);
            table.ulid("matchup_id");
            table.string("event").length(16);
            table.big_integer("attempts").default(0);
            table.timestamp("locked_until").nullable();
            table.timestamp("published_at").nullable();
            table.text("last_error").nullable();
            table.timestamp("created_at");
            table
                .unique(["matchup_id", "event"])
                .name("matchmaking_outbox_unique");
            table
                .index(["organization_id", "published_at", "id"])
                .name("matchmaking_outbox_due_index");
            table
                .index(["published_at", "id"])
                .name("matchmaking_outbox_publish_index");
        })
        .await
}
