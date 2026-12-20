//! The whole pass on several app servers at once, as production runs it: joins, cancels and the
//! matcher racing on every server, and the results of one player's matches recorded at once.

mod common;

use std::collections::{BTreeSet, HashMap};

use common::{Cluster, Seats, cluster_of, unscoped, user};
use laravel::db::{self, col};
use laravel::str::Ulid;
use laravel_matchmaking::prelude::*;
use laravel_matchmaking::testing;
use skillratings::Outcomes;
use skillratings::glicko2::{Glicko2Config, Glicko2Rating, glicko2};

/// A duel that its hand-off places, and squads of two against two that stop at `matched`.
fn provider() -> MatchmakingServiceProvider {
    MatchmakingServiceProvider::new()
        .queue(Queue::define("duel").teams(2, 1).hand_off(Seats))
        .queue(Queue::define("squads").teams(2, 2))
}

/// The matchup ids on each row of `ticket`.
async fn rows(cluster: &Cluster, ticket: Ulid) -> Vec<Option<String>> {
    cluster
        .on(0, async move || {
            unscoped(
                db::table("matchmaking_tickets")
                    .filter(col("ticket_id").eq(ticket))
                    .pluck("matchup_id"),
            )
            .await
            .unwrap()
        })
        .await
}

#[tokio::test]
async fn joins_cancels_and_matcher_runs_on_every_server_put_each_ticket_in_one_matchup_whole() {
    let cluster = cluster_of(4, provider()).await;
    cluster.warm().await;
    let events = cluster.fakes().await;
    let mut tickets: Vec<Ticket> = Vec::new();
    for round in 0..4_u64 {
        let first = round * 100;
        // Duels alone and squads in parties of two join while every server runs the matcher.
        let joined = cluster
            .race(32, move |i| {
                let player = first + i as u64;
                Box::pin(async move {
                    match i % 4 {
                        0 | 1 => Some(Matchmaking::queue("duel").join(&user(player)).await),
                        2 => Some(
                            Matchmaking::queue("squads")
                                .join(Party::of([&user(player), &user(player + 50)]))
                                .await,
                        ),
                        _ => {
                            testing::run_matcher().await;
                            None
                        }
                    }
                })
            })
            .await;
        let joined: Vec<Ticket> = joined.into_iter().flatten().map(Result::unwrap).collect();
        // Every other ticket cancels while every server runs the matcher again.
        let cancelling: Vec<Ticket> = joined.iter().step_by(2).cloned().collect();
        let count = cancelling.len();
        let cancelled = cluster
            .race(count + 8, move |i| {
                let ticket = cancelling.get(i).cloned();
                Box::pin(async move {
                    match ticket {
                        Some(ticket) => Some(ticket.cancel().await),
                        None => {
                            testing::run_matcher().await;
                            None
                        }
                    }
                })
            })
            .await;
        for cancel in cancelled.into_iter().flatten() {
            match cancel {
                Ok(ticket) => {
                    assert_eq!(ticket.status, TicketStatus::Cancelled);
                    assert_eq!(ticket.matchup_id, None);
                }
                Err(refused) => assert!(refused.is_already_matched(), "{refused}"),
            }
        }
        tickets.extend(joined);
    }
    cluster.on(0, async || testing::run_matcher().await).await;

    let matchups = cluster
        .on(0, async || unscoped(Matchup::query().get()).await.unwrap())
        .await;
    let mut seen = BTreeSet::new();
    for matchup in &matchups {
        for ticket in matchup.tickets.iter() {
            assert!(seen.insert(*ticket), "ticket {ticket} is in two matchups");
        }
        let placed = matchup.status == MatchupStatus::Assigned;
        assert_eq!(placed, matchup.queue == "duel", "{matchup:?}");
    }
    for ticket in &tickets {
        let id = ticket.id;
        let now = cluster
            .on(0, async move || Ticket::find(id).await.unwrap().unwrap())
            .await;
        let matchup = matchups
            .iter()
            .find(|matchup| matchup.tickets.contains(&ticket.id));
        // Every row of a ticket names its one matchup, or none.
        let expected = matchup.map(|matchup| matchup.id.to_string());
        for row in rows(&cluster, ticket.id).await {
            assert_eq!(row, expected, "{now:?}");
        }
        let in_one = matches!(now.status, TicketStatus::Matched | TicketStatus::Assigned);
        assert_eq!(in_one, matchup.is_some(), "{now:?}");
        if let Some(matchup) = matchup {
            for player in &now.players {
                assert!(matchup.players.contains(player), "{player} plays");
            }
        }
    }

    // Each matchup's events went out once, from whichever server published them.
    let mut found: HashMap<Ulid, usize> = HashMap::new();
    for fake in &events {
        for event in fake.dispatched::<MatchFound>() {
            *found.entry(event.matchup.id).or_default() += 1;
        }
    }
    assert_eq!(found.len(), matchups.len());
    assert!(found.values().all(|&times| times == 1), "{found:?}");
    let assigned: usize = events
        .iter()
        .map(|fake| fake.dispatched::<MatchAssigned>().len())
        .sum();
    assert_eq!(
        assigned,
        matchups.iter().filter(|m| m.queue == "duel").count()
    );
}

#[tokio::test]
async fn results_of_two_matches_of_one_player_delivered_at_once_on_every_server_are_each_applied_once()
 {
    let cluster = cluster_of(4, provider()).await;
    let mut played = Vec::new();
    for opponent in [2, 3] {
        let ticket = cluster
            .on(0, async || {
                Matchmaking::queue("duel").join(&user(1)).await.unwrap()
            })
            .await;
        cluster
            .on(1, async || {
                Matchmaking::queue("duel")
                    .join(&user(opponent))
                    .await
                    .unwrap()
            })
            .await;
        cluster.on(2, async || testing::run_matcher().await).await;
        let matchup = cluster
            .on(3, async || {
                let ticket = Ticket::find(ticket.id).await.unwrap().unwrap();
                ticket.matchup().await.unwrap().unwrap()
            })
            .await;
        assert_eq!(matchup.status, MatchupStatus::Assigned);
        played.push((matchup.id.to_string(), opponent));
    }

    // Player 1 won both: each result delivered 8 times, all 16 at once over the servers.
    cluster.warm().await;
    let applied = cluster
        .race(16, move |i| {
            let (key, opponent) = played[i % 2].clone();
            Box::pin(async move {
                Ratings::record("duel", key)
                    .place(&user(1), 1)
                    .place(&user(opponent), 2)
                    .await
                    .unwrap()
                    .applied
            })
        })
        .await;
    assert_eq!(
        applied.iter().filter(|&&applied| applied).count(),
        2,
        "each once"
    );

    let (one, two, three) = cluster
        .on(0, async || {
            let of = async |player| Ratings::of(&user(player), "duel").await.unwrap();
            (of(1).await, of(2).await, of(3).await)
        })
        .await;
    assert_eq!((one.games, two.games, three.games), (2, 1, 1));
    // Two Glicko-2 wins over new players, one after the other, whichever came first: one loser
    // met player 1 new, the other after their first win.
    let (new, config) = (Glicko2Rating::new(), Glicko2Config::new());
    let (once, first) = glicko2(&new, &new, &Outcomes::WIN, &config);
    let (twice, second) = glicko2(&once, &new, &Outcomes::WIN, &config);
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    assert!(near(one.rating, twice.rating), "{one:?}");
    let mut losers = [two.rating, three.rating];
    losers.sort_by(f64::total_cmp);
    assert!(
        near(losers[0], first.rating) && near(losers[1], second.rating),
        "{losers:?}"
    );
}
