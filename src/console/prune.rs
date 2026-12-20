//! `matchmaking:prune`, daily: tickets that ended and matchups made more than
//! `MATCHMAKING_PRUNE_AFTER_DAYS` ago, published outbox rows and result keys of that age.

use laravel::config::Section;
use laravel::console::{Console, clap};
use laravel::container::Registrar;
use laravel::db::{self, Decode, IntoExpr};
use laravel::time::{SignedDuration, Timestamp};

use crate::MatchmakingConfig;
use crate::integrations::organization::each_database;

/// How many rows a statement deletes.
const CHUNK: u64 = 1_000;

/// Delete what matchmaking no longer needs, in every organization: tickets that ended, matchups,
/// published outbox rows and result keys, older than `MATCHMAKING_PRUNE_AFTER_DAYS`. Ratings
/// stay. Every statement is idempotent, so every server runs it. With a database for each
/// organization, it prunes each one's.
#[derive(clap::Parser)]
#[command(name = "matchmaking:prune")]
pub(crate) struct Prune {}

#[laravel::console::command]
impl Prune {
    async fn handle(
        self,
        console: &mut Console,
        config: Section<MatchmakingConfig>,
    ) -> laravel::Result<()> {
        let days = config.prune_after_days;
        let before = laravel::now().timestamp() - SignedDuration::from_hours(24 * i64::from(days));
        let pruned = each_database(|| async move {
            Ok([
                prune::<u64>("matchmaking_tickets", "ended_at", before).await?,
                prune::<String>("matchmaking_matchups", "created_at", before).await?,
                prune::<u64>("matchmaking_outbox", "published_at", before).await?,
                prune::<u64>("matchmaking_results", "created_at", before).await?,
            ])
        })
        .await?;
        let [tickets, matchups, outbox, results] = pruned.iter().fold([0; 4], |sum, pruned| {
            [0, 1, 2, 3].map(|i| sum[i] + pruned[i])
        });
        let count = |n: u64, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
        console.info(format!(
            "Pruned {}, {}, {} and {} older than {}.",
            count(tickets, "ticket row"),
            count(matchups, "matchup"),
            count(outbox, "published event"),
            count(results, "result key"),
            count(days.into(), "day"),
        ));
        Ok(())
    }
}

/// The command and its schedule. No `on_one_runner()`: its cache lock deadlocks on MySQL's
/// database store, and the prune needs none.
pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<Prune>();
    app.schedule().command("matchmaking:prune").daily();
}

/// Delete `table`'s rows whose `column` is before `before`, 1,000 a statement, by their `id` (a
/// `T`), so servers pruning at once each delete a row once: how many this one deleted.
async fn prune<T: Decode + IntoExpr + Send + 'static>(
    table: &'static str,
    column: &'static str,
    before: Timestamp,
) -> laravel::Result<u64> {
    let old = || db::table(table).filter(db::col(column).lt(before));
    let mut deleted = 0;
    loop {
        let ids: Vec<T> = old()
            .order_by(db::col("id").asc())
            .limit(CHUNK)
            .pluck("id")
            .await?;
        let last = (ids.len() as u64) < CHUNK;
        if !ids.is_empty() {
            deleted += old().filter(db::col("id").is_in(ids)).delete().await?;
        }
        if last {
            return Ok(deleted);
        }
    }
}
