//! `testing::assert_queued`, `assert_matched` and `assert_not_queued`: they pass where the
//! ticket is, and otherwise panic saying where the test asked and where the ticket is.

mod common;

use std::future::Future;

use common::{Cluster, assigned, cluster, duel, in_organization, matched, user};
use laravel_matchmaking::testing;
use serde_json::json;

/// The message `assertion` panics with, run on the cluster's first app.
async fn panic_of<F: Future<Output = ()> + Send + 'static>(
    cluster: &Cluster,
    assertion: impl FnOnce() -> F + Send + 'static,
) -> String {
    let app = cluster.app().clone();
    let panic = tokio::spawn(async move {
        app.scope(async || in_organization(async || assertion().await).await)
            .await
    })
    .await
    .expect_err("the assertion panics")
    .into_panic();
    panic
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_else(|| panic!("a message: {panic:?}"))
}

#[tokio::test]
async fn each_assertion_passes_where_the_ticket_is() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            testing::assert_not_queued(&user(1), "duel").await
        })
        .await;
    let (a, b) = (duel(&cluster, 1).await, duel(&cluster, 2).await);
    cluster
        .on(0, async || testing::assert_queued(&user(1), "duel").await)
        .await;
    let matchup = matched(&cluster, "duel", &[&a, &b]).await;
    cluster
        .on(0, async || testing::assert_matched(&user(1), "duel").await)
        .await;
    assigned(&cluster, matchup, json!({}), &[]).await;
    cluster
        .on(0, async || {
            testing::assert_matched(&user(2), "duel").await;
            testing::assert_not_queued(&user(2), "duel").await;
        })
        .await;
}

#[tokio::test]
async fn each_assertion_says_where_it_was_asked_and_where_the_ticket_is() {
    let cluster = cluster(1).await;
    let none = panic_of(&cluster, async || {
        testing::assert_queued(&user(1), "duel").await;
    })
    .await;
    assert!(none.starts_with("tests/assertions.rs:"), "{none}");
    assert!(
        none.ends_with(
            ": player \"1\" isn't searching in queue \"duel\": they have no ticket in it"
        ),
        "{none}"
    );

    let ticket = duel(&cluster, 1).await;
    let open = panic_of(&cluster, async || {
        testing::assert_not_queued(&user(1), "duel").await;
    })
    .await;
    assert!(
        open.ends_with(&format!(
            ": player \"1\" is in queue \"duel\": their latest ticket, {}, is searching",
            ticket.id
        )),
        "{open}"
    );
    let searching = panic_of(&cluster, async || {
        testing::assert_matched(&user(1), "duel").await;
    })
    .await;
    assert!(
        searching.ends_with(&format!(
            ": player \"1\" isn't in a matchup in queue \"duel\": their latest ticket, {}, is searching",
            ticket.id
        )),
        "{searching}"
    );

    let other = duel(&cluster, 2).await;
    let matchup = matched(&cluster, "duel", &[&ticket, &other]).await;
    let found = panic_of(&cluster, async || {
        testing::assert_queued(&user(1), "duel").await;
    })
    .await;
    assert!(
        found.ends_with(&format!(
            "their latest ticket, {}, is matched, in matchup {matchup} on team 1",
            ticket.id
        )),
        "{found}"
    );

    let unknown = panic_of(&cluster, async || {
        testing::assert_queued(&user(1), "nope").await;
    })
    .await;
    assert!(unknown.contains("No queue is named \"nope\""), "{unknown}");
}
