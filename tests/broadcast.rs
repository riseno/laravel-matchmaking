//! The broadcast, `.broadcast()`: `TicketUpdated` on `private-matchmaking.{player}`, the channel
//! authorised for that player alone, with the route's body without the seat.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use common::{
    Cluster, User, application, assigned, cluster_with, duel, matched, queues, signing_in, user,
};
use laravel::broadcast::{self, BroadcastFake};
use laravel::db::{self, col, values};
use laravel::event::Event;
use laravel::str::Ulid;
use laravel::testing::prelude::*;
use laravel_matchmaking::prelude::*;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// How many times the app's own `MatchFound` listener ran, in [`app`]'s apps.
static FOUND: AtomicUsize = AtomicUsize::new(0);

/// One app with the ticket route, its own channels file with the crate's channel, Reverb's
/// credentials to sign subscriptions, a `MatchFound` listener of its own, and `provider`.
async fn app(provider: MatchmakingServiceProvider) -> Cluster {
    cluster_with(1, |url, _| {
        let provider = provider.clone();
        signing_in(application(url).with_envs([
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "matchmaking"),
            ("REVERB_APP_KEY", "key"),
            ("REVERB_APP_SECRET", "not-a-secret"),
        ]))
        .with_providers(move |providers| {
            providers.add(provider.routes::<User>());
        })
        .with_routing(|routing, _| {
            routing.channels(Matchmaking::channels::<User>);
        })
        .with_events(|events, _| {
            events.listen(async |_: Event<MatchFound>| {
                FOUND.fetch_add(1, Ordering::Relaxed);
            });
        })
    })
    .await
}

/// Dispatches the matchup `id`'s event `E` (`MatchFound` or `MatchAssigned`), with the matchup as
/// it is, as the outbox does.
async fn publish<E: DeserializeOwned + Send + Sync + 'static>(cluster: &Cluster, id: Ulid) {
    cluster
        .on(0, async || {
            let matchup = Matchup::query().find(id).await.unwrap().unwrap();
            let event: E = serde_json::from_value(json!({ "matchup": matchup })).unwrap();
            laravel::event::dispatch(event).await.unwrap();
        })
        .await;
}

/// The `TicketUpdated` payloads `fake` recorded, with their channels, in the channels' order: a
/// matchup's tickets go out in their ids' order, which two ULIDs of one millisecond don't keep.
fn sent(fake: &BroadcastFake) -> Vec<(String, Value)> {
    let mut sent: Vec<(String, Value)> = fake
        .broadcast_named("TicketUpdated")
        .into_iter()
        .map(|sent| {
            assert!(sent.queued, "through the queue, as every broadcast");
            (sent.channels.join(" "), sent.payload)
        })
        .collect();
    sent.sort_by(|a, b| a.0.cmp(&b.0));
    sent
}

/// The route's body of `ticket` for `player`, without the seat.
async fn route(cluster: &Cluster, ticket: Ulid, player: u64) -> Value {
    let response = cluster
        .app()
        .get(format!("/matchmaking/tickets/{ticket}"))
        .acting_as(&user(player))
        .await;
    response.assert_ok();
    let mut data = response.json()["data"].take();
    if let Some(matchup) = data["matchup"].as_object_mut() {
        matchup.remove("seat");
    }
    data
}

#[tokio::test]
async fn a_player_may_subscribe_to_their_own_channel_alone() {
    let cluster = app(queues().broadcast()).await;
    let subscribe = |channel: &str| {
        cluster
            .app()
            .post("/broadcasting/auth")
            .json(json!({ "socket_id": "1234.5678", "channel_name": channel }))
    };
    let granted = subscribe("private-matchmaking.7").acting_as(&user(7)).await;
    granted.assert_ok();
    assert!(
        granted.json()["auth"]
            .as_str()
            .is_some_and(|auth| auth.starts_with("key:")),
        "{}",
        granted.text()
    );
    subscribe("private-matchmaking.8")
        .acting_as(&user(7))
        .await
        .assert_forbidden();
    subscribe("private-matchmaking.7").await.assert_forbidden();
}

#[tokio::test]
async fn a_matchup_found_then_assigned_sends_each_player_their_ticket_without_a_seat() {
    let cluster = app(queues().broadcast()).await;
    let (a, b) = (duel(&cluster, 1).await, duel(&cluster, 2).await);
    let fake = cluster.on(0, async || broadcast::fake()).await;
    let matchup = matched(&cluster, "duel", &[&a, &b]).await;
    publish::<MatchFound>(&cluster, matchup).await;
    let shown = sent(&fake);
    assert_eq!(
        shown,
        [
            (
                "private-matchmaking.1".to_owned(),
                json!({ "player": "1", "ticket": route(&cluster, a.id, 1).await })
            ),
            (
                "private-matchmaking.2".to_owned(),
                json!({ "player": "2", "ticket": route(&cluster, b.id, 2).await })
            ),
        ]
    );
    assert_eq!(shown[0].1["ticket"]["status"], "matched");
    assert_eq!(shown[0].1["ticket"]["matchup"]["id"], json!(matchup));

    assigned(
        &cluster,
        matchup,
        json!({ "address": "203.0.113.7" }),
        &[
            ("1", json!({ "token": "seat-of-1" })),
            ("2", json!({ "token": "seat-of-2" })),
        ],
    )
    .await;
    let fake = cluster.on(0, async || broadcast::fake()).await;
    publish::<MatchAssigned>(&cluster, matchup).await;
    let shown = sent(&fake);
    assert_eq!(shown.len(), 2);
    let ticket = &shown[0].1["ticket"];
    assert_eq!(ticket["status"], "assigned");
    assert_eq!(
        ticket["matchup"]["connection"],
        json!({ "address": "203.0.113.7" })
    );
    assert_eq!(*ticket, route(&cluster, a.id, 1).await);
    assert!(ticket["matchup"].get("seat").is_none(), "the route has it");
    assert!(
        !format!("{shown:?}").contains("seat-of-"),
        "no seat in any broadcast"
    );
}

#[tokio::test]
async fn a_broadcast_that_fails_skips_its_player_and_the_apps_listeners_still_run() {
    let cluster = app(queues().broadcast()).await;
    let (a, b) = (duel(&cluster, 1).await, duel(&cluster, 2).await);
    // A player id a channel name can't hold.
    let id = a.id;
    cluster
        .on(0, async || {
            db::table("matchmaking_tickets")
                .filter(col("ticket_id").eq(id))
                .update(values! { player_id: "player one" })
                .await
                .unwrap();
        })
        .await;
    let matchup = matched(&cluster, "duel", &[&a, &b]).await;
    let fake = cluster.on(0, async || broadcast::fake()).await;
    let before = FOUND.load(Ordering::Relaxed);
    publish::<MatchFound>(&cluster, matchup).await;
    let shown = sent(&fake);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].0, "private-matchmaking.2");
    assert!(
        FOUND.load(Ordering::Relaxed) > before,
        "the app's listener ran"
    );
}

#[tokio::test]
async fn without_broadcast_nothing_is_sent() {
    let cluster = app(queues()).await;
    let (a, b) = (duel(&cluster, 1).await, duel(&cluster, 2).await);
    let fake = cluster.on(0, async || broadcast::fake()).await;
    let matchup = matched(&cluster, "duel", &[&a, &b]).await;
    publish::<MatchFound>(&cluster, matchup).await;
    fake.assert_nothing_broadcasted();
}
