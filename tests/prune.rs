//! `matchmaking:prune`: what ended long ago goes, 1,000 rows a statement, on every server at once;
//! what's young or open, and every rating, stays.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use common::{Cluster, application, cluster, cluster_with, duel, matched, queues, unscoped};
use laravel::db::{self, Values, values};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

/// The most values a `delete` bound, on the apps that listen for it.
static MOST_BOUND: AtomicUsize = AtomicUsize::new(0);

/// Writes an outbox row of `matchup`'s `event`, made at `at`, published then if `published`.
fn outbox(matchup: &str, event: &str, at: Timestamp, published: bool) -> Values {
    values! {
        matchup_id: matchup.to_owned(),
        event: event.to_owned(),
        published_at: published.then_some(at),
        created_at: at,
    }
}

/// Inserts `rows` into `table`.
async fn insert(cluster: &Cluster, table: &'static str, rows: Vec<Values>) {
    cluster
        .on(0, async move || {
            for rows in rows.chunks(500) {
                unscoped(db::table(table).insert(rows.to_vec()))
                    .await
                    .unwrap();
            }
        })
        .await;
}

/// The count in `output` before `what`, as the prune prints it.
fn pruned(output: &str, what: &str) -> u64 {
    let before = &output[..output
        .find(what)
        .unwrap_or_else(|| panic!("{what} in {output}"))];
    before
        .trim_end()
        .rsplit(' ')
        .next()
        .and_then(|count| count.parse().ok())
        .unwrap_or_else(|| panic!("a count before {what} in {output}"))
}

#[tokio::test]
async fn prune_deletes_what_ended_long_ago_and_keeps_what_is_young_or_open() {
    let cluster = cluster(1).await;
    let (old, young): (Timestamp, Timestamp) = (
        "2026-12-01T09:00:00Z".parse().unwrap(),
        "2026-12-07T09:00:00Z".parse().unwrap(),
    );
    cluster.travel_to("2026-12-01T09:00:00Z");
    let ended = duel(&cluster, 1).await;
    cluster.on(0, async || ended.cancel().await.unwrap()).await;
    duel(&cluster, 2).await;
    let old_matchup = matched(&cluster, "duel", &[]).await.to_string();
    cluster.travel_to("2026-12-07T09:00:00Z");
    let recent = duel(&cluster, 3).await;
    cluster.on(0, async || recent.cancel().await.unwrap()).await;
    let young_matchup = matched(&cluster, "duel", &[]).await.to_string();
    insert(
        &cluster,
        "matchmaking_outbox",
        vec![
            outbox(&old_matchup, "found", old, true),
            outbox(&old_matchup, "assigned", old, false),
            outbox(&young_matchup, "found", young, true),
        ],
    )
    .await;
    insert(
        &cluster,
        "matchmaking_results",
        vec![
            values! { queue: "duel", result_key: "old", created_at: old },
            values! { queue: "duel", result_key: "young", created_at: young },
        ],
    )
    .await;
    insert(
        &cluster,
        "matchmaking_ratings",
        vec![values! {
            queue: "duel", player_id: "1", rating: 1500.0, deviation: 350.0, volatility: 0.06,
            games: 1, created_at: old, updated_at: old,
        }],
    )
    .await;

    // A week and a second after the old rows.
    cluster.travel_to("2026-12-08T09:00:01Z");
    cluster
        .app()
        .command("matchmaking:prune")
        .await
        .assert_successful()
        .assert_error_output_contains(
            "Pruned 1 ticket row, 1 matchup, 1 published event and 1 result key older than 7 days.",
        );
    assert_eq!(
        cluster.count("matchmaking_tickets", "player_id", "1").await,
        0,
        "ended long ago"
    );
    assert_eq!(
        cluster.count("matchmaking_tickets", "player_id", "2").await,
        1,
        "open"
    );
    assert_eq!(
        cluster.count("matchmaking_tickets", "player_id", "3").await,
        1,
        "young"
    );
    assert_eq!(
        cluster
            .count("matchmaking_matchups", "id", &old_matchup)
            .await,
        0
    );
    assert_eq!(
        cluster
            .count("matchmaking_matchups", "id", &young_matchup)
            .await,
        1
    );
    assert_eq!(
        cluster.count("matchmaking_outbox", "event", "found").await,
        1,
        "young"
    );
    assert_eq!(
        cluster
            .count("matchmaking_outbox", "event", "assigned")
            .await,
        1,
        "unpublished"
    );
    assert_eq!(
        cluster
            .count("matchmaking_results", "result_key", "old")
            .await,
        0
    );
    assert_eq!(
        cluster
            .count("matchmaking_results", "result_key", "young")
            .await,
        1
    );
    assert_eq!(
        cluster.count("matchmaking_ratings", "player_id", "1").await,
        1,
        "ratings stay"
    );

    let again = cluster.app().command("matchmaking:prune").await;
    again.assert_successful();
    assert_eq!(pruned(again.error_output(), "ticket row"), 0, "idempotent");
}

#[tokio::test]
async fn every_server_prunes_at_once_and_each_row_goes_once_a_thousand_a_statement() {
    let cluster = cluster_with(3, |url, _| {
        application(url)
            .with_env("MATCHMAKING_PRUNE_AFTER_DAYS", "1")
            .with_providers(|providers| {
                providers.add(queues());
            })
    })
    .await;
    let old: Timestamp = "2026-12-01T09:00:00Z".parse().unwrap();
    // More than three servers delete with one statement each.
    let rows = (0..3_500)
        .map(|i| outbox(&format!("matchup-{i:05}"), "found", old, true))
        .collect();
    insert(&cluster, "matchmaking_outbox", rows).await;
    for i in 0..3 {
        cluster
            .on(i, async || {
                db::listen(|query| {
                    if query.sql.starts_with("delete") {
                        MOST_BOUND.fetch_max(query.bindings.len(), Ordering::Relaxed);
                    }
                });
            })
            .await;
    }
    cluster.travel_to("2026-12-02T09:00:01Z");
    let (a, b, c) = tokio::join!(
        cluster.apps[0].command("matchmaking:prune"),
        cluster.apps[1].command("matchmaking:prune"),
        cluster.apps[2].command("matchmaking:prune"),
    );
    let mut total = 0;
    for run in [&a, &b, &c] {
        run.assert_successful();
        total += pruned(run.error_output(), "published event");
    }
    assert_eq!(total, 3_500, "each row deleted by one server");
    assert_eq!(
        MOST_BOUND.load(Ordering::Relaxed),
        1_001,
        "1,000 ids a statement, and the cutoff"
    );
    assert!(
        a.error_output().contains("older than 1 day."),
        "{}",
        a.error_output()
    );
    assert_eq!(
        cluster.count("matchmaking_outbox", "event", "found").await,
        0
    );
}
