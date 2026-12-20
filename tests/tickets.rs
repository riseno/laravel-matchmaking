//! Tickets: joining a queue as a player or a party, one open ticket per player per queue,
//! cancelling, reading a ticket, and the races of all of them on several app servers at once.

mod common;

use std::collections::BTreeSet;

use common::{Cluster, ORGANIZATION, User, cluster, error, unscoped, user};
use laravel::db::{self, col, values};
use laravel::str::Ulid;
use laravel::time::Timestamp;
use laravel_matchmaking::PendingJoin;
use laravel_matchmaking::prelude::*;
use serde_json::json;

/// A searching ticket of `players` in the 2v2, which needs a version.
async fn ranked(players: &[u64]) -> laravel::Result<Ticket> {
    let players: Vec<User> = players.iter().copied().map(user).collect();
    Matchmaking::queue("ranked-2v2")
        .join(Party::of(&players))
        .property("version", "1.4.2")
        .await
}

/// How many open rows the tickets table has for `player`.
async fn open_rows(cluster: &Cluster, player: &str) -> u64 {
    let player = player.to_owned();
    cluster
        .on(0, async move || {
            unscoped(
                db::table("matchmaking_tickets")
                    .filter(col("player_id").eq(player) & col("queued").eq(true))
                    .count(),
            )
            .await
            .unwrap()
        })
        .await
}

/// Moves `ticket` into a matchup, as the matcher's claim leaves it.
async fn matched(cluster: &Cluster, ticket: &Ticket) -> Ulid {
    let (id, matchup) = (ticket.id, laravel::str::ulid());
    cluster
        .on(0, async move || {
            unscoped(
                db::table("matchmaking_tickets")
                    .filter(col("ticket_id").eq(id))
                    .update(
                        values! { status: TicketStatus::Matched, matchup_id: matchup, team: 1 },
                    ),
            )
            .await
            .unwrap();
        })
        .await;
    matchup
}

#[tokio::test]
async fn a_player_joins_a_queue_and_finds_their_ticket_again() {
    let cluster = cluster(2).await;
    // Nanoseconds, as Linux's clock has: the ticket keeps the microseconds every database keeps.
    cluster.travel_to("2026-12-20T09:00:00.123456789Z");
    let ticket = cluster
        .on(0, async || {
            Matchmaking::queue("duel")
                .join(&user(7))
                .regions(["eu", "us-east", "eu"])
                .property("mode", "ranked")
                .await
                .unwrap()
        })
        .await;
    assert_eq!(ticket.queue, "duel");
    assert_eq!(ticket.status, TicketStatus::Searching);
    assert_eq!(ticket.players, ["7"]);
    assert_eq!(ticket.rating, 1500.0, "Glicko-2's start");
    assert_eq!(ticket.regions, ["eu", "us-east"], "each once, in order");
    assert_eq!(ticket.properties["mode"], "ranked");
    assert_eq!(ticket.reason, None);
    assert_eq!(ticket.matchup_id, None);
    let at: Timestamp = "2026-12-20T09:00:00.123456Z".parse().unwrap();
    assert_eq!(ticket.created_at, at);
    let expires: Timestamp = "2026-12-20T09:01:00Z".parse().unwrap();
    assert_eq!(
        ticket.expires_at, expires,
        "the duel's TTL, from the second"
    );

    let again = cluster
        .on(1, async || Ticket::find(ticket.id).await.unwrap().unwrap())
        .await;
    assert_eq!(
        again, ticket,
        "another app server reads it as it was written"
    );
    let latest = cluster
        .on(1, async || {
            Matchmaking::queue("duel")
                .ticket_of(&user(7))
                .await
                .unwrap()
        })
        .await;
    assert_eq!(latest, Some(ticket.clone()));
    let none = cluster
        .on(1, async || {
            Matchmaking::queue("duel")
                .ticket_of(&user(8))
                .await
                .unwrap()
        })
        .await;
    assert_eq!(none, None);
    assert_eq!(
        cluster
            .on(1, async || Ticket::find(laravel::str::ulid())
                .await
                .unwrap())
            .await,
        None
    );
    assert_eq!(
        serde_json::to_value(&ticket).unwrap()["status"],
        "searching"
    );
}

#[tokio::test]
async fn a_party_is_one_ticket_with_a_row_for_each_player_and_their_mean_rating() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let now = laravel::now().timestamp();
            unscoped(db::table("matchmaking_ratings").insert(values! {
                organization_id: ORGANIZATION, queue: "ranked-2v2", player_id: "9",
                rating: 1600.0, deviation: 80.0, volatility: 0.06, games: 12, created_at: now,
                updated_at: now,
            }))
            .await
            .unwrap();
        })
        .await;
    let ticket = cluster.on(0, async || ranked(&[9, 7]).await.unwrap()).await;
    assert_eq!(ticket.players, ["7", "9"], "in id order");
    assert_eq!(ticket.rating, 1550.0, "the mean of 1,500 and 1,600");
    assert_eq!(
        cluster
            .count("matchmaking_tickets", "ticket_id", &ticket.id.to_string())
            .await,
        2
    );
    let ratings: Vec<(String, f64)> = cluster
        .on(0, async || {
            unscoped(
                db::table("matchmaking_tickets")
                    .order_by(col("player_id").asc())
                    .select(("player_id", "player_rating"))
                    .get(),
            )
            .await
            .unwrap()
        })
        .await;
    assert_eq!(
        ratings,
        [("7".to_owned(), 1500.0), ("9".to_owned(), 1600.0)]
    );
}

#[tokio::test]
async fn a_player_with_an_open_ticket_cant_join_the_queue_again() {
    let cluster = cluster(2).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let first = cluster.on(0, async || ranked(&[7]).await.unwrap()).await;

    let again = cluster
        .on(1, async || ranked(&[7]).await.unwrap_err())
        .await;
    assert_eq!(
        error(&again),
        Error::AlreadyQueued {
            queue: "ranked-2v2".into(),
            player: "7".into(),
            ticket_id: first.id.to_string(),
        }
    );
    assert!(again.is_already_queued());
    let party = cluster
        .on(1, async || ranked(&[3, 7]).await.unwrap_err())
        .await;
    assert!(
        matches!(error(&party), Error::AlreadyQueued { player, .. } if player == "7"),
        "a party with a queued player"
    );
    assert_eq!(open_rows(&cluster, "3").await, 0, "the party wrote nothing");
    cluster
        .on(1, async || {
            Matchmaking::queue("duel").join(&user(7)).await.unwrap()
        })
        .await;

    let cancelled = cluster.on(1, async || first.cancel().await.unwrap()).await;
    assert_eq!(cancelled.status, TicketStatus::Cancelled);
    let second = cluster.on(0, async || ranked(&[7]).await.unwrap()).await;
    assert_ne!(second.id, first.id);

    // A ticket past its TTL that the matcher hasn't expired yet doesn't block the next.
    cluster.travel_to("2026-12-20T09:05:00Z");
    let third = cluster.on(1, async || ranked(&[3, 7]).await.unwrap()).await;
    let expired = cluster
        .on(0, async || Ticket::find(second.id).await.unwrap().unwrap())
        .await;
    assert_eq!(expired.status, TicketStatus::Expired);
    assert_eq!(expired.reason, Some(TicketReason::NoMatch));
    assert_eq!(
        expired.ended_at,
        Some("2026-12-20T09:05:00Z".parse().unwrap())
    );
    assert_eq!(third.players, ["3", "7"]);
    assert_eq!(
        open_rows(&cluster, "7").await,
        2,
        "the 2v2's and the duel's"
    );
}

#[tokio::test]
async fn a_join_the_queue_cant_take_is_refused_before_anything_is_written() {
    let cluster = cluster(1).await;
    let refused = |join: PendingJoin| async move { error(&join.await.unwrap_err()) };
    let reason = |error: Error| match error {
        Error::Invalid { reason, message } => (reason, message),
        other => panic!("not Invalid: {other:?}"),
    };
    let (users, too_many) = (
        [user(7), user(9), user(11)],
        vec![user(1), user(2), user(3)],
    );
    let cases: Vec<(PendingJoin, &str, &str)> = vec![
        (
            Matchmaking::queue("ranked-2v2").join(Party::of(&[] as &[User])),
            "That party has no players.",
            "has no players",
        ),
        (
            Matchmaking::queue("ranked-2v2")
                .join(Party::of([&users[0], &users[0]]))
                .property("version", "1"),
            "That party has a player twice.",
            "the player Some(\"7\") twice",
        ),
        (
            Matchmaking::queue("ranked-2v2")
                .join(Party::of(&too_many))
                .property("version", "1"),
            "That party is too big for this queue.",
            "has 3 players: a party is on one team, of 2 at most",
        ),
        (
            Matchmaking::queue("duel").join(&users[0]).regions(["EU"]),
            "That region isn't valid.",
            ".regions(..) has \"EU\"",
        ),
        (
            Matchmaking::queue("duel")
                .join(&users[0])
                .regions((0..17).map(|i| format!("r{i}"))),
            "That's too many regions.",
            "has 17: give 16 at most",
        ),
        (
            Matchmaking::queue("duel")
                .join(&users[0])
                .property("Mode", 1),
            "That property isn't valid.",
            ".property(\"Mode\", ..)",
        ),
        (
            (0..33).fold(Matchmaking::queue("duel").join(&users[0]), |join, i| {
                join.property(format!("p{i}"), i)
            }),
            "That ticket has too many properties.",
            "has 33 properties",
        ),
        (
            Matchmaking::queue("duel")
                .join(&users[0])
                .property("note", "x".repeat(4_100)),
            "That ticket has too many properties.",
            "give 32 at most, in 4 KB",
        ),
        (
            Matchmaking::queue("ranked-2v2").join(&users[0]),
            "That ticket needs its version.",
            "has no property \"version\", which the queue's Equal::on(\"version\") reads",
        ),
        (
            Matchmaking::queue("ranked-2v2")
                .join(&users[0])
                .property("version", serde_json::Value::Null),
            "That ticket needs its version.",
            "add .property(\"version\", ..)",
        ),
        (
            Matchmaking::queue("brawl")
                .join(&users[0])
                .property("maps", "dust"),
            "That ticket's maps isn't a list.",
            "needs a list of strings or numbers",
        ),
        (
            Matchmaking::queue("brawl")
                .join(&users[0])
                .property("maps", json!([])),
            "That ticket's maps isn't a list.",
            "Overlap::on(\"maps\")",
        ),
        (
            Matchmaking::queue("brawl")
                .join(&users[0])
                .property("maps", json!([{ "name": "dust" }])),
            "That ticket's maps isn't a list.",
            "[{\"name\":\"dust\"}]",
        ),
    ];
    for (join, plain, developer) in cases {
        let (got, message) = reason(cluster.on(0, async || refused(join).await).await);
        assert_eq!(got, plain);
        assert!(
            message.contains(developer),
            "{message:?} names {developer:?}"
        );
    }
    let unknown = cluster
        .on(0, async || {
            refused(Matchmaking::queue("ranked").join(&users[0])).await
        })
        .await;
    assert_eq!(
        unknown,
        Error::UnknownQueue {
            queue: "ranked".into()
        }
    );
    assert_eq!(
        cluster
            .count("matchmaking_tickets", "queue", "ranked-2v2")
            .await,
        0
    );
    assert_eq!(
        cluster.count("matchmaking_tickets", "queue", "duel").await,
        0
    );
    assert_eq!(
        cluster.count("matchmaking_tickets", "queue", "brawl").await,
        0
    );

    // Each limit itself is a ticket.
    cluster
        .on(0, async || {
            (0..32)
                .fold(
                    Matchmaking::queue("duel")
                        .join(&users[1])
                        .regions((0..16).map(|i| format!("r{i}"))),
                    |join, i| join.property(format!("p{i}"), i),
                )
                .await
                .unwrap();
            Matchmaking::queue("ranked-2v2")
                .join(Party::of([&users[1], &users[2]]))
                .property("version", 2)
                .await
                .unwrap();
            Matchmaking::queue("brawl")
                .join(&users[2])
                .property("maps", json!(["dust", 2]))
                .await
                .unwrap();
        })
        .await;
}

#[tokio::test]
async fn cancel_takes_a_searching_ticket_out_and_answers_an_ended_one_as_it_is() {
    let cluster = cluster(2).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let ticket = cluster.on(0, async || ranked(&[7, 9]).await.unwrap()).await;
    let cancelled = cluster.on(1, async || ticket.cancel().await.unwrap()).await;
    assert_eq!(cancelled.status, TicketStatus::Cancelled);
    assert_eq!(
        cancelled.ended_at,
        Some("2026-12-20T09:00:00Z".parse().unwrap())
    );
    assert_eq!(
        open_rows(&cluster, "7").await + open_rows(&cluster, "9").await,
        0
    );
    let again = cluster.on(0, async || ticket.cancel().await.unwrap()).await;
    assert_eq!(again, cancelled, "a retry answers it as it is");

    let expiring = cluster.on(0, async || ranked(&[7]).await.unwrap()).await;
    cluster.travel_to("2026-12-20T09:10:00Z");
    cluster.on(0, async || ranked(&[7]).await.unwrap()).await;
    let expired = cluster
        .on(1, async || expiring.cancel().await.unwrap())
        .await;
    assert_eq!(
        expired.status,
        TicketStatus::Expired,
        "the TTL won the race"
    );

    let playing = cluster.on(0, async || ranked(&[11]).await.unwrap()).await;
    let matchup = matched(&cluster, &playing).await;
    let refused = cluster
        .on(1, async || playing.cancel().await.unwrap_err())
        .await;
    assert_eq!(
        error(&refused),
        Error::AlreadyMatched {
            ticket_id: playing.id.to_string(),
            matchup_id: matchup.to_string(),
        }
    );
    assert_eq!(open_rows(&cluster, "11").await, 1, "the matcher has it");
}

#[tokio::test]
async fn one_player_joining_many_times_at_once_on_several_app_servers_gets_one_ticket() {
    let cluster = cluster(4).await;
    let results = cluster
        .race(24, |_| Box::pin(async { ranked(&[7]).await }))
        .await;
    let tickets: Vec<&Ticket> = results
        .iter()
        .filter_map(|result| result.as_ref().ok())
        .collect();
    assert_eq!(tickets.len(), 1, "one ticket");
    for refused in results.iter().filter_map(|result| result.as_ref().err()) {
        assert_eq!(
            error(refused),
            Error::AlreadyQueued {
                queue: "ranked-2v2".into(),
                player: "7".into(),
                ticket_id: tickets[0].id.to_string(),
            }
        );
    }
    assert_eq!(open_rows(&cluster, "7").await, 1);
}

#[tokio::test]
async fn parties_that_share_players_joining_at_once_queue_each_player_once() {
    let cluster = cluster(4).await;
    let pairs: Vec<[u64; 2]> = (1..=6)
        .flat_map(|a| (1..=6).filter(move |&b| b != a).map(move |b| [a, b]))
        .collect();
    let count = pairs.len();
    let results = cluster
        .race(count, move |i| {
            let pair = pairs[i];
            Box::pin(async move { ranked(&pair).await })
        })
        .await;
    let mut queued = BTreeSet::new();
    for result in &results {
        match result {
            Ok(ticket) => {
                for player in &ticket.players {
                    assert!(
                        queued.insert(player.clone()),
                        "{player} on two open tickets"
                    );
                }
            }
            Err(refused) => assert!(refused.is_already_queued(), "{refused}"),
        }
    }
    assert!(!queued.is_empty());
    for player in 1..=6 {
        let rows = open_rows(&cluster, &player.to_string()).await;
        assert_eq!(rows, u64::from(queued.contains(&player.to_string())));
    }
}

#[tokio::test]
async fn many_players_joining_at_once_on_several_app_servers_each_get_a_ticket() {
    let cluster = cluster(4).await;
    let results = cluster
        .race(40, |i| {
            Box::pin(async move { ranked(&[i as u64 + 1]).await })
        })
        .await;
    let ids: BTreeSet<Ulid> = results
        .into_iter()
        .map(|result| result.unwrap().id)
        .collect();
    assert_eq!(ids.len(), 40);
    assert_eq!(
        cluster
            .count("matchmaking_tickets", "queue", "ranked-2v2")
            .await,
        40
    );
}

#[tokio::test]
async fn joins_at_once_past_a_stale_ticket_expire_it_once_and_make_one_ticket_each() {
    let cluster = cluster(4).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let party: Vec<User> = (1..=6).map(user).collect();
    let stale = cluster
        .on(0, async || {
            Matchmaking::queue("brawl")
                .join(Party::of(&party))
                .property("maps", ["dust"])
                .await
                .unwrap()
        })
        .await;
    cluster.warm().await;
    cluster.travel_to("2026-12-20T09:10:00Z");
    // Each player of the stale party joins 8 times: every join reads the stale ticket at once.
    let results = cluster
        .race(48, |i| {
            Box::pin(async move {
                Matchmaking::queue("brawl")
                    .join(&user(1 + i as u64 % 6))
                    .property("maps", ["dust"])
                    .await
            })
        })
        .await;
    for refused in results.iter().filter_map(|result| result.as_ref().err()) {
        assert!(refused.is_already_queued(), "{refused}");
    }
    let tickets: Vec<&Ticket> = results
        .iter()
        .filter_map(|result| result.as_ref().ok())
        .collect();
    assert_eq!(tickets.len(), 6, "one each for players 1 to 6");
    let stale = cluster
        .on(0, async || Ticket::find(stale.id).await.unwrap().unwrap())
        .await;
    assert_eq!(stale.status, TicketStatus::Expired);
    assert_eq!(stale.reason, Some(TicketReason::NoMatch));
    for player in 1..=6 {
        assert_eq!(open_rows(&cluster, &player.to_string()).await, 1);
    }
}
