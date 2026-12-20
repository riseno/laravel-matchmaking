//! The security review's regression tests: a queue's hand-off added or removed between deploys, a
//! queue whose run fails, ticket properties the matcher can't afford, the route's caching and
//! ratings, a result's size, and ids that differ only in case on MySQL.

mod common;

use common::{
    Busy, Cluster, ORGANIZATION, Tokens, User, application, cluster, cluster_with, duel, matched,
    queues, signing_in, unscoped, user,
};
use laravel::db::{self, col, values};
use laravel::model::model;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_matchmaking::prelude::*;
use laravel_matchmaking::testing;
use serde_json::{Value, json};

/// Two deploys of one app on one database: instance 0's duel has a hand-off that never finds a
/// server, instance 1's has none.
async fn deploys() -> Cluster {
    cluster_with(2, |url, i| {
        let duel = Queue::define("duel")
            .teams(2, 1)
            .ticket_ttl(60.seconds())
            .hand_off_timeout(10.seconds());
        let duel = if i == 0 { duel.hand_off(Busy) } else { duel };
        application(url).with_providers(move |providers| {
            providers.add(MatchmakingServiceProvider::new().queue(duel));
        })
    })
    .await
}

/// `player`'s duel ticket, joined on instance `i`.
async fn join(cluster: &Cluster, i: usize, player: u64) -> laravel::Result<Ticket> {
    cluster
        .on(i, async || {
            Matchmaking::queue("duel").join(&user(player)).await
        })
        .await
}

async fn find(cluster: &Cluster, id: laravel::str::Ulid) -> Ticket {
    cluster
        .on(0, async move || Ticket::find(id).await.unwrap().unwrap())
        .await
}

#[tokio::test]
async fn players_matched_for_a_hand_off_the_queue_no_longer_has_can_queue_again() {
    let cluster = deploys().await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let (one, _) = (
        join(&cluster, 0, 1).await.unwrap(),
        join(&cluster, 0, 2).await.unwrap(),
    );
    let (three, _) = (
        join(&cluster, 0, 3).await.unwrap(),
        join(&cluster, 0, 4).await.unwrap(),
    );
    cluster.on(0, async || testing::run_matcher().await).await;
    let matchup = find(&cluster, one.id).await.matchup_id.unwrap();
    let pruned = find(&cluster, three.id).await.matchup_id.unwrap();
    cluster
        .on(0, async || {
            unscoped(Matchup::query().filter(Matchup::id.eq(pruned)).delete())
                .await
                .unwrap();
        })
        .await;

    // The next deploy has no hand-off: the matchup waiting for one fails, its tickets back at
    // the front, so player 1 is told about the ticket they have.
    cluster.travel_to("2026-12-20T09:00:30Z");
    let refused = join(&cluster, 1, 1).await.unwrap_err();
    assert!(
        matches!(common::error(&refused), Error::AlreadyQueued { ticket_id, .. } if ticket_id == one.id.to_string()),
        "{refused}"
    );
    let back = find(&cluster, one.id).await;
    assert_eq!(
        (back.status, back.reason, back.matchup_id),
        (
            TicketStatus::Searching,
            Some(TicketReason::HandOffFailed),
            None
        )
    );
    let failed = cluster
        .on(0, async || {
            unscoped(Matchup::query().find(matchup))
                .await
                .unwrap()
                .unwrap()
                .status
        })
        .await;
    assert_eq!(failed, MatchupStatus::Failed);
    cluster.on(1, async || testing::run_matcher().await).await;
    assert_eq!(find(&cluster, one.id).await.status, TicketStatus::Matched);
    join(&cluster, 1, 1).await.unwrap();

    // A matchup pruned since: its tickets are long past their TTL, and expire.
    cluster.travel_to("2026-12-28T09:00:00Z");
    join(&cluster, 1, 3).await.unwrap();
    let expired = find(&cluster, three.id).await;
    assert_eq!(
        (expired.status, expired.reason),
        (TicketStatus::Expired, Some(TicketReason::HandOffFailed))
    );
}

#[tokio::test]
async fn a_queue_given_a_hand_off_never_reopens_a_ticket_whose_matchup_was_final() {
    let cluster = deploys().await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    join(&cluster, 1, 1).await.unwrap();
    cluster.travel_to("2026-12-20T09:00:30Z");
    let two = join(&cluster, 1, 2).await.unwrap();
    cluster.on(1, async || testing::run_matcher().await).await;
    let first = find(&cluster, two.id).await.matchup_id.unwrap();
    // Matched is final without a hand-off, so player 2 queues again at once.
    cluster.travel_to("2026-12-20T09:00:31Z");
    join(&cluster, 1, 2).await.unwrap();

    // The next deploy has a hand-off: player 1's ticket is past its TTL, player 2's old one isn't.
    cluster.travel_to("2026-12-20T09:01:00Z");
    join(&cluster, 0, 3).await.unwrap();
    cluster.on(0, async || testing::run_matcher().await).await;
    let (old, statuses) = cluster
        .on(0, async || {
            let old = unscoped(Matchup::query().find(first))
                .await
                .unwrap()
                .unwrap()
                .status;
            let statuses: Vec<String> = unscoped(
                db::table("matchmaking_tickets")
                    .filter(col("player_id").eq("2"))
                    .order_by(col("id").asc())
                    .pluck("status"),
            )
            .await
            .unwrap();
            (old, statuses)
        })
        .await;
    assert_eq!(old, MatchupStatus::Found, "final, as it was made");
    assert_eq!(
        statuses,
        ["matched", "matched"],
        "the old ticket stays closed"
    );
    for matchup in cluster
        .on(0, async || unscoped(Matchup::query().get()).await.unwrap())
        .await
    {
        let mut players = matchup.players.0.clone();
        players.dedup();
        assert_eq!(players, *matchup.players, "a player against themselves");
    }
}

#[tokio::test]
async fn a_queue_whose_run_fails_doesnt_keep_the_other_queues_from_theirs() {
    let cluster = cluster(1).await;
    // A ticket no read can decode, as one nested past serde_json's 128 levels was on SQLite and
    // PostgreSQL before the join refused them (MySQL refuses them itself): every run of its queue
    // fails. Here it's a reason the crate never writes, which every database stores.
    cluster
        .on(0, async || {
            let now = laravel::now().timestamp();
            unscoped(db::table("matchmaking_tickets").insert(values! {
                ticket_id: laravel::str::ulid(), organization_id: ORGANIZATION, queue: "brawl",
                player_id: "1", queued: true, status: TicketStatus::Searching,
                reason: "unreadable", size: 1, player_rating: 1500.0, rating: 1500.0,
                regions: db::Json(Vec::<String>::new()),
                properties: db::Json(json!({ "maps": ["dust"] })),
                expires_at: now + 60.seconds(), created_at: now, updated_at: now,
            }))
            .await
            .unwrap();
        })
        .await;
    let (a, _) = (duel(&cluster, 2).await, duel(&cluster, 3).await);
    cluster
        .app()
        .command("matchmaking:match")
        .await
        .assert_failed();
    assert_eq!(
        find(&cluster, a.id).await.status,
        TicketStatus::Matched,
        "duel, after brawl"
    );
}

#[tokio::test]
async fn a_property_nested_too_deep_or_an_overlap_list_too_long_is_refused() {
    let cluster = cluster(1).await;
    let refused = |error: laravel::Error| match common::error(&error) {
        Error::Invalid { reason, message } => (reason, message),
        other => panic!("{other:?}"),
    };
    let nested = |levels: usize| {
        let mut value = json!("x");
        for _ in 0..levels {
            value = json!([value]);
        }
        value
    };
    let maps = |n: usize| json!((0..n).map(|i| format!("map-{i}")).collect::<Vec<_>>());
    cluster
        .on(0, async || {
            let brawl = |player: u64, maps: Value, loadout: Value| {
                Matchmaking::queue("brawl")
                    .join(&user(player))
                    .property("maps", maps)
                    .property("loadout", loadout)
            };
            assert_eq!(
                refused(brawl(1, json!(["dust"]), nested(33)).await.unwrap_err()),
                (
                    "That ticket's loadout is nested too deeply.".to_owned(),
                    "Matchmaking::queue(\"brawl\").join(..).property(\"loadout\", ..) nests lists and objects more than 32 deep: give a flatter value".to_owned()
                )
            );
            assert_eq!(
                refused(brawl(2, maps(33), json!(null)).await.unwrap_err()),
                (
                    "That ticket's maps is too long a list.".to_owned(),
                    "Matchmaking::queue(\"brawl\").join(..).property(\"maps\", ..) has 33 elements: the queue's Overlap::on(\"maps\") compares lists of 32 at most".to_owned()
                )
            );
            brawl(3, maps(32), nested(32)).await.unwrap();
            // Only a rule's list is compared element by element.
            brawl(4, json!(["dust"]), maps(100)).await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn the_route_keeps_a_seat_out_of_every_cache_and_shows_no_teams_rating() {
    let cluster = cluster_with(1, |url, _| {
        signing_in(application(url)).with_providers(|providers| {
            providers.add(queues().routes::<User>().tokens::<Tokens>());
        })
    })
    .await;
    let (a, b) = (duel(&cluster, 1).await, duel(&cluster, 2).await);
    let matchup = matched(&cluster, "duel", &[&a, &b]).await;
    common::assigned(
        &cluster,
        matchup,
        json!({ "address": "203.0.113.7" }),
        &[("1", json!({ "token": "secret-1" }))],
    )
    .await;
    let uri = format!("/matchmaking/tickets/{}", a.id);
    let web = cluster
        .app()
        .get(&uri)
        .acting_as(&user(1))
        .header("accept", "application/json")
        .await;
    let token = cluster
        .app()
        .get(format!("/api{uri}"))
        .header("authorization", "Bearer player-1")
        .header("accept", "application/json")
        .await;
    for response in [web, token] {
        response
            .assert_ok()
            .assert_header("cache-control", "no-store");
        let body: Value = response.json();
        assert_eq!(
            body["data"]["matchup"]["seat"],
            json!({ "token": "secret-1" })
        );
        assert_eq!(
            body["data"]["matchup"]["teams"],
            json!([{ "players": ["1"] }, { "players": ["2"] }]),
            "the opponent's rating stays the app's"
        );
    }
}

#[tokio::test]
async fn a_result_has_a_matchups_players_at_most() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let players: Vec<User> = (1..=101).map(user).collect();
            let result = |key: &str, players: &[User]| {
                players
                    .iter()
                    .zip(1..)
                    .fold(Ratings::record("brawl", key), |result, (player, place)| {
                        result.place(player, place)
                    })
            };
            let refused = result("big", &players).await.unwrap_err();
            assert_eq!(
                common::error(&refused),
                Error::Invalid {
                    reason: "That result has too many players.".into(),
                    message: "Ratings::record(\"brawl\", \"big\") has 101 players: a result has 100 at most, as a matchup does".into(),
                }
            );
            assert_eq!(db::table("matchmaking_results").count().await.unwrap(), 0);
            assert!(result("full", &players[..100]).await.unwrap().applied);
        })
        .await;
}

/// A player whose key is a name, as in an app whose users' keys are strings.
#[model(table = "named_players")]
#[derive(serde::Deserialize)]
struct Named {
    id: String,
}

impl Matchable for Named {}

fn named(id: &str) -> Named {
    serde_json::from_value(json!({ "id": id })).expect("a player")
}

#[tokio::test]
async fn ids_and_result_keys_that_differ_only_in_case_or_accents_are_apart_on_every_database() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let players = [named("Bob"), named("bob"), named("José"), named("Jose")];
            for player in &players {
                Matchmaking::queue("duel").join(player).await.unwrap();
            }
            for player in &players {
                let ticket = Matchmaking::queue("duel").ticket_of(player).await.unwrap();
                assert_eq!(ticket.unwrap().players, std::slice::from_ref(&player.id));
            }
            let [bob, lower, accent, plain] = &players;
            let first = Ratings::record("duel", "Match-1")
                .place(bob, 1)
                .place(accent, 2);
            assert!(first.await.unwrap().applied);
            let second = Ratings::record("duel", "match-1")
                .place(lower, 1)
                .place(plain, 2);
            assert!(second.await.unwrap().applied, "another result");
            let both = Ratings::record("duel", "match-2")
                .place(bob, 1)
                .place(lower, 2);
            let both = both.await.unwrap();
            assert!(both.ratings[0].rating > both.ratings[1].rating);
            for player in &players {
                let games = Ratings::of(player, "duel").await.unwrap().games;
                assert_eq!(
                    games,
                    if player.id.starts_with(['B', 'b']) {
                        2
                    } else {
                        1
                    }
                );
            }
        })
        .await;
}
