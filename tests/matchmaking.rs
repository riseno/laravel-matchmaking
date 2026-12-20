//! The whole pass through its public API, as an app uses it: players and a party join, the rating
//! window widens until the matcher finds them a matchup, the hand-off places it, the players read
//! it from the route and hear of it on their channels, the result moves their ratings, a ticket
//! nobody matched expires, and the prune clears what ended.

mod common;

use common::{
    Busy, Cluster, Seats, Tokens, User, application, channel, cluster_with, signing_in, unscoped,
    user,
};
use laravel::broadcast::{self, BroadcastFake};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_matchmaking::prelude::*;
use laravel_matchmaking::testing;
use serde_json::{Value, json};

/// One app server with the README's 2v2 placed by `hand_off`, the ticket route for the web and
/// for tokens, and the broadcast with the app's own channels file.
async fn app(hand_off: impl HandOff + Clone) -> Cluster {
    cluster_with(1, move |url, _| {
        let hand_off = hand_off.clone();
        signing_in(application(url).with_envs([
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "matchmaking"),
            ("REVERB_APP_KEY", "key"),
            ("REVERB_APP_SECRET", "not-a-secret"),
        ]))
        .with_providers(move |providers| {
            providers.add(
                MatchmakingServiceProvider::new()
                    .queue(
                        Queue::define("ranked-2v2")
                            .teams(2, 2)
                            .rule(
                                Rating::within(100)
                                    .widen_by(50)
                                    .every(10.seconds())
                                    .up_to(400),
                            )
                            .rule(Equal::on("version"))
                            .hand_off_timeout(10.seconds())
                            .hand_off(hand_off),
                    )
                    .routes::<User>()
                    .tokens::<Tokens>()
                    .broadcast(),
            );
        })
        .with_routing(|routing, _| {
            routing.channels(Matchmaking::channels::<User>);
        })
    })
    .await
}

/// A ticket of the players `party` (one alone, or a party) in the 2v2 on `version`, in `regions`.
async fn join(cluster: &Cluster, party: &[u64], regions: &[&str], version: &str) -> Ticket {
    let players: Vec<User> = party.iter().copied().map(user).collect();
    let (regions, version) = (regions.to_vec(), version.to_owned());
    cluster
        .on(0, async move || {
            Matchmaking::queue("ranked-2v2")
                .join(Party::of(&players))
                .regions(regions)
                .property("version", version)
                .await
                .unwrap()
        })
        .await
}

/// Each `TicketUpdated` sent, as `(player, status, reason)`, in order.
fn updates(fake: &BroadcastFake) -> Vec<(String, Value, Value)> {
    fake.broadcast_named("TicketUpdated")
        .into_iter()
        .map(|sent| {
            let player = sent.payload["player"].as_str().unwrap().to_owned();
            assert_eq!(sent.channels, [channel(&player)]);
            let ticket = &sent.payload["ticket"];
            (player, ticket["status"].clone(), ticket["reason"].clone())
        })
        .collect()
}

async fn rating(cluster: &Cluster, player: u64) -> PlayerRating {
    cluster
        .on(0, async || {
            Ratings::of(&user(player), "ranked-2v2").await.unwrap()
        })
        .await
}

#[tokio::test]
async fn players_and_a_party_are_matched_as_they_wait_placed_told_rated_and_pruned() {
    let cluster = app(Seats).await;
    cluster.travel_to("2026-12-20T08:00:00Z");
    // Player 1 won a game before: a Glicko-2 rating 150 to 200 above everyone else's start.
    let warm_up = cluster
        .on(0, async || {
            Ratings::record("ranked-2v2", "warm-up")
                .place(&user(1), 1)
                .place(&user(9), 2)
                .await
                .unwrap()
        })
        .await;
    assert!(warm_up.applied);
    let ahead = rating(&cluster, 1).await.rating - 1_500.0;
    assert!((150.0..200.0).contains(&ahead), "{ahead}");

    cluster.travel_to("2026-12-20T09:00:00Z");
    let party = join(&cluster, &[2, 3], &["eu"], "1.4.2").await;
    let one = join(&cluster, &[1], &["us-east", "eu"], "1.4.2").await;
    let four = join(&cluster, &[4], &[], "1.4.2").await;
    let other_version = join(&cluster, &[5], &["eu"], "2.0.0").await;
    let fake = cluster.on(0, async || broadcast::fake()).await;

    // The spread is player 1's lead: past the window of 100, then 150 after 10 s, inside the
    // 200 of 20 s.
    for at in ["2026-12-20T09:00:00Z", "2026-12-20T09:00:10Z"] {
        cluster.travel_to(at);
        cluster.on(0, async || testing::run_matcher().await).await;
        cluster
            .on(0, async || {
                testing::assert_queued(&user(1), "ranked-2v2").await
            })
            .await;
    }
    cluster.travel_to("2026-12-20T09:00:20Z");
    cluster.on(0, async || testing::run_matcher().await).await;
    for player in 1..=4 {
        cluster
            .on(0, async || {
                testing::assert_matched(&user(player), "ranked-2v2").await
            })
            .await;
    }
    cluster
        .on(0, async || {
            testing::assert_queued(&user(5), "ranked-2v2").await
        })
        .await;

    let matchup = cluster
        .on(0, async || {
            let one = Ticket::find(one.id).await.unwrap().unwrap();
            one.matchup().await.unwrap().unwrap()
        })
        .await;
    assert_eq!(matchup.status, MatchupStatus::Assigned);
    assert_eq!(
        matchup.region.as_deref(),
        Some("eu"),
        "the first region all share"
    );
    assert_eq!(matchup.properties, json!({ "version": "1.4.2" }));
    let teams: Vec<&[String]> = matchup.teams.iter().map(|team| &team.players[..]).collect();
    assert_eq!(
        teams,
        [&["2", "3"][..], &["1", "4"]],
        "the party on one team"
    );
    assert_eq!(matchup.seat("1"), Some(&json!({ "token": "secret-1" })));

    // Each player heard of it twice, matched then assigned, and never of a seat.
    let heard = updates(&fake);
    let (found, placed) = heard.split_at(4);
    for (status, sent) in [("matched", found), ("assigned", placed)] {
        let mut players: Vec<&str> = sent.iter().map(|(player, ..)| player.as_str()).collect();
        players.sort_unstable();
        assert_eq!(players, ["1", "2", "3", "4"]);
        assert!(
            sent.iter().all(|(_, shown, _)| *shown == status),
            "{sent:?}"
        );
    }
    let payloads: String = fake
        .broadcast_named("TicketUpdated")
        .iter()
        .map(|sent| sent.payload.to_string())
        .collect();
    assert!(!payloads.contains("secret-"), "no seat in a broadcast");

    // The route answers each player their ticket with their own seat alone, on the web and with
    // a token.
    for (ticket, player) in [(&party, 3), (&one, 1), (&four, 4)] {
        let response = cluster
            .app()
            .get(format!("/matchmaking/tickets/{}", ticket.id))
            .acting_as(&user(player))
            .await;
        response.assert_ok();
        let shown = &response.json()["data"];
        assert_eq!(shown["status"], "assigned");
        assert_eq!(shown["matchup"]["id"], json!(matchup.id));
        assert_eq!(
            shown["matchup"]["connection"],
            json!({ "address": "203.0.113.7" })
        );
        assert_eq!(
            shown["matchup"]["seat"],
            json!({ "token": format!("secret-{player}") })
        );
        assert_eq!(
            response.text().matches("secret-").count(),
            1,
            "their own seat alone"
        );
    }
    let by_token = cluster
        .app()
        .get(format!("/api/matchmaking/tickets/{}", one.id))
        .token("player-1")
        .await;
    by_token.assert_ok().assert_header_missing("set-cookie");
    assert_eq!(
        by_token.json()["data"]["matchup"]["seat"],
        json!({ "token": "secret-1" })
    );

    // The game's result, keyed by the matchup, moves the winners up and the losers down once.
    let mut before = Vec::new();
    for player in [2, 3, 1, 4] {
        before.push(rating(&cluster, player).await.rating);
    }
    let key = matchup.id.to_string();
    let result = || {
        let key = key.clone();
        async move || {
            Ratings::record("ranked-2v2", key)
                .team([&user(2), &user(3)], 1)
                .team([&user(1), &user(4)], 2)
                .await
                .unwrap()
        }
    };
    let recorded = cluster.on(0, result()).await;
    assert!(recorded.applied);
    let named: Vec<&str> = recorded
        .ratings
        .iter()
        .map(|rating| rating.player_id.as_str())
        .collect();
    assert_eq!(
        named,
        ["2", "3", "1", "4"],
        "in the order the result named them"
    );
    for (rating, before) in recorded.ratings.iter().zip(before) {
        let won = ["2", "3"].contains(&rating.player_id.as_str());
        assert_eq!(rating.rating > before, won, "{rating:?}");
    }
    assert_eq!(
        (
            rating(&cluster, 2).await.games,
            rating(&cluster, 1).await.games
        ),
        (1, 2)
    );
    let again = cluster.on(0, result()).await;
    assert!(!again.applied);
    assert_eq!(again.ratings, recorded.ratings);

    // Nobody plays version 2.0.0: its ticket expires with the TTL, and its player hears of it.
    cluster.travel_to("2026-12-20T09:05:00Z");
    let fake = cluster.on(0, async || broadcast::fake()).await;
    cluster.on(0, async || testing::run_matcher().await).await;
    assert_eq!(
        updates(&fake),
        [("5".to_owned(), json!("expired"), json!("no_match"))]
    );
    cluster
        .on(0, async || {
            testing::assert_not_queued(&user(5), "ranked-2v2").await
        })
        .await;
    let expired = cluster
        .on(0, async || {
            Ticket::find(other_version.id).await.unwrap().unwrap()
        })
        .await;
    assert_eq!(
        expired.reason.map(|reason| reason.message()),
        Some("No match was found in time.")
    );

    // A week on, the prune clears the tickets that ended, the matchup, its events and the result
    // keys, and keeps the ratings.
    cluster.travel_to("2026-12-28T09:00:00Z");
    cluster
        .app()
        .command("matchmaking:prune")
        .await
        .assert_successful()
        .assert_error_output_contains(
            "Pruned 5 ticket rows, 1 matchup, 2 published events and 2 result keys older than 7 days.",
        );
    let matchups = cluster
        .on(0, async || {
            unscoped(Matchup::query().count()).await.unwrap()
        })
        .await;
    assert_eq!(matchups, 0);
    assert_eq!(rating(&cluster, 2).await.games, 1, "ratings stay");
}

#[tokio::test]
async fn players_whose_hand_off_fails_hear_they_are_back_at_the_front() {
    let cluster = app(Busy).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    for party in [[1, 2], [3, 4]] {
        join(&cluster, &party, &["eu"], "1.4.2").await;
    }
    cluster.on(0, async || testing::run_matcher().await).await;
    cluster
        .on(0, async || {
            testing::assert_matched(&user(1), "ranked-2v2").await
        })
        .await;

    // Past the hand-off's 10 s, the matchup fails and its tickets search again, keeping their wait.
    cluster.travel_to("2026-12-20T09:00:10Z");
    let fake = cluster.on(0, async || broadcast::fake()).await;
    cluster.on(0, async || testing::run_matcher().await).await;
    let heard = updates(&fake);
    let back = heard
        .iter()
        .filter(|(_, status, reason)| *status == "searching" && *reason == "hand_off_failed")
        .count();
    assert_eq!(back, 4, "{heard:?}");
}
