//! The provider: its tables, its queues' boot checks, and how a refusal answers a client.

mod common;

use common::{application, cluster, cluster_with, queues, unscoped, user};
use laravel::db;
use laravel::testing::prelude::*;
use laravel_matchmaking::prelude::*;

#[tokio::test]
async fn the_migrations_make_every_table_of_the_pass() {
    let cluster = cluster(1).await;
    for table in [
        "matchmaking_tickets",
        "matchmaking_matchups",
        "matchmaking_queues",
        "matchmaking_ratings",
        "matchmaking_results",
        "matchmaking_outbox",
    ] {
        let rows = cluster
            .on(0, async || unscoped(db::table(table).count()).await)
            .await
            .unwrap_or_else(|error| panic!("{table}: {error}"));
        assert_eq!(rows, 0, "{table}");
    }
}

#[tokio::test]
async fn a_refusal_answers_a_json_client_with_its_code_and_plain_message_and_isnt_reported() {
    async fn join() -> laravel::Result<String> {
        Matchmaking::queue("ranked-2v2")
            .join(&user(7))
            .property("version", "1")
            .await?;
        Ok("joined".to_owned())
    }
    let cluster = cluster_with(1, |url, _| {
        application(url)
            .with_providers(|providers| {
                providers.add(queues());
            })
            .with_routing(|routing, _| {
                routing.routes(|route| {
                    route.post("/join", join);
                });
            })
    })
    .await;
    cluster.app().post("/join").await.assert_ok();
    let again = cluster
        .app()
        .post("/join")
        .header("accept", "application/json")
        .await;
    again
        .assert_status(409)
        .assert_json_path("error", "already_queued")
        .assert_json_path("message", "You're in this queue already.")
        .assert_json_path("queue", "ranked-2v2")
        .assert_json_path("player", "7")
        .assert_nothing_reported();
}

#[tokio::test]
async fn boot_refuses_a_queue_that_cant_work_naming_what_to_fix() {
    let app = application("sqlite::memory:")
        .with_providers(|providers| {
            providers.add(
                MatchmakingServiceProvider::new().queue(Queue::define("ranked-2v2").players(4, 2)),
            );
        })
        .create();
    let command = app.command("list").await;
    command.assert_failed();
    let said = format!("{}{}", command.output(), command.error_output());
    assert!(
        said.contains("Queue::define(\"ranked-2v2\") has .players(4, 2): give 2 ≤ min ≤ max ≤ 100"),
        "{said}"
    );
}
