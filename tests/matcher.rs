//! The matcher: matchups by the queues' shapes, rules and regions, teams balanced by rating, one
//! backtrack, expiry, the queue's lease, the schedule, and runs racing cancels and joins on several
//! app servers at once.

mod common;

use std::collections::BTreeSet;

use common::{Cluster, ORGANIZATION, User, cluster, cluster_of, error, unscoped, user};
use laravel::db::{self, col, values};
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use laravel_matchmaking::prelude::*;
use laravel_matchmaking::testing;
use serde_json::{Value, json};

/// Gives `player` the rating `rating` in `queue`, as results would have.
async fn rate(cluster: &Cluster, queue: &str, player: u64, rating: f64) {
    let queue = queue.to_owned();
    cluster
        .on(0, async move || {
            let now = laravel::now().timestamp();
            unscoped(db::table("matchmaking_ratings").insert(values! {
                organization_id: ORGANIZATION, queue: queue, player_id: player.to_string(),
                rating: rating, deviation: 80.0, volatility: 0.06, games: 10, created_at: now,
                updated_at: now,
            }))
            .await
            .unwrap();
        })
        .await;
}

/// A searching 2v2 ticket of `players` at `version`.
async fn ranked(cluster: &Cluster, players: &[u64], version: &str) -> Ticket {
    let players: Vec<User> = players.iter().copied().map(user).collect();
    let version = version.to_owned();
    cluster
        .on(0, async move || {
            Matchmaking::queue("ranked-2v2")
                .join(Party::of(&players))
                .property("version", version)
                .await
                .unwrap()
        })
        .await
}

/// A searching duel ticket of `player`, in `regions`.
async fn duel(cluster: &Cluster, player: u64, regions: &[&str]) -> Ticket {
    let regions: Vec<String> = regions.iter().map(|&region| region.to_owned()).collect();
    cluster
        .on(0, async move || {
            Matchmaking::queue("duel")
                .join(&user(player))
                .regions(regions)
                .await
                .unwrap()
        })
        .await
}

/// A searching brawl ticket of `players` on `maps`.
async fn brawl(cluster: &Cluster, players: &[u64], maps: Value) -> Ticket {
    let players: Vec<User> = players.iter().copied().map(user).collect();
    cluster
        .on(0, async move || {
            Matchmaking::queue("brawl")
                .join(Party::of(&players))
                .property("maps", maps)
                .await
                .unwrap()
        })
        .await
}

/// `ticket` as it is now.
async fn find(cluster: &Cluster, ticket: &Ticket) -> Ticket {
    let id = ticket.id;
    cluster
        .on(0, async move || Ticket::find(id).await.unwrap().unwrap())
        .await
}

/// `ticket`'s matchup.
async fn matchup_of(cluster: &Cluster, ticket: &Ticket) -> Matchup {
    let ticket = find(cluster, ticket).await;
    cluster
        .on(0, async || ticket.matchup().await.unwrap())
        .await
        .unwrap_or_else(|| {
            panic!(
                "ticket {} has no matchup: it's {}",
                ticket.id, ticket.status
            )
        })
}

/// Each team's players.
fn teams(matchup: &Matchup) -> Vec<Vec<&str>> {
    matchup
        .teams
        .iter()
        .map(|team| team.players.iter().map(String::as_str).collect())
        .collect()
}

async fn run(cluster: &Cluster) {
    cluster.on(0, async || testing::run_matcher().await).await;
}

/// Asserts each ticket is in one matchup at most, and every matchup has every row of each of its
/// tickets and no other: how many matchups there are.
async fn matchups_are_whole(cluster: &Cluster) -> usize {
    cluster
        .on(0, async || {
            let matchups = unscoped(Matchup::query().get()).await.unwrap();
            let (mut seen, mut players) = (BTreeSet::new(), 0);
            for matchup in &matchups {
                for &ticket in matchup.tickets.iter() {
                    assert!(seen.insert(ticket), "ticket {ticket} is in two matchups");
                    let rows = db::table("matchmaking_tickets").filter(col("ticket_id").eq(ticket));
                    let claimed = unscoped(
                        rows.clone()
                            .filter(
                                col("matchup_id").eq(matchup.id)
                                    & col("status").is_in(["matched", "assigned"]),
                            )
                            .count(),
                    )
                    .await
                    .unwrap();
                    assert_eq!(
                        claimed,
                        unscoped(rows.count()).await.unwrap(),
                        "every row of ticket {ticket} is in matchup {}",
                        matchup.id
                    );
                }
                players += matchup.players.len() as u64;
            }
            let in_matchups = unscoped(
                db::table("matchmaking_tickets")
                    .filter(col("matchup_id").is_not_null())
                    .count(),
            )
            .await
            .unwrap();
            assert_eq!(in_matchups, players, "no row names a matchup it isn't in");
            matchups.len()
        })
        .await
}

#[tokio::test]
async fn a_duel_puts_two_tickets_in_one_matchup_a_team_each_and_its_players_may_queue_again() {
    let cluster = cluster(1).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let events = cluster.fakes().await;
    let (alice, bob) = (duel(&cluster, 1, &[]).await, duel(&cluster, 2, &[]).await);
    run(&cluster).await;

    let (alice, bob) = (find(&cluster, &alice).await, find(&cluster, &bob).await);
    assert_eq!((alice.status, alice.team), (TicketStatus::Matched, Some(1)));
    assert_eq!((bob.status, bob.team), (TicketStatus::Matched, Some(2)));
    assert_eq!(alice.matchup_id, bob.matchup_id);
    let at: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    assert_eq!(
        alice.ended_at,
        Some(at),
        "matched is final in a queue without a hand-off"
    );
    let matchup = matchup_of(&cluster, &alice).await;
    assert_eq!(matchup.status, MatchupStatus::Found);
    assert_eq!(matchup.queue, "duel");
    assert_eq!(teams(&matchup), [["1"], ["2"]]);
    assert_eq!(matchup.teams[0].rating, 1500.0);
    assert_eq!(*matchup.players, ["1", "2"]);
    assert_eq!(
        *matchup.tickets,
        [alice.id, bob.id],
        "the longest-waiting first"
    );
    assert_eq!((matchup.region.clone(), matchup.found_at), (None, at));
    assert_eq!(matchup.hand_off_until, None);
    events[0].assert_dispatched_times::<MatchFound>(1);
    assert_eq!(events[0].dispatched::<MatchFound>()[0].matchup, matchup);

    // Matched is final: they may queue again at once, and the next run finds nothing new.
    let again = duel(&cluster, 1, &[]).await;
    run(&cluster).await;
    assert_eq!(find(&cluster, &again).await.status, TicketStatus::Searching);
    events[0].assert_dispatched_times::<MatchFound>(1);
}

#[tokio::test]
async fn a_party_stays_on_one_team_and_the_teams_are_balanced_by_rating() {
    let cluster = cluster(1).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    for (player, rating) in [(1, 1550.0), (2, 1550.0), (3, 1600.0), (4, 1500.0)] {
        rate(&cluster, "ranked-2v2", player, rating).await;
    }
    let party = ranked(&cluster, &[1, 2], "1").await;
    ranked(&cluster, &[3], "1").await;
    ranked(&cluster, &[4], "1").await;
    run(&cluster).await;
    let matchup = matchup_of(&cluster, &party).await;
    assert_eq!(teams(&matchup), [["1", "2"], ["3", "4"]]);
    assert_eq!(
        matchup
            .teams
            .iter()
            .map(|team| team.rating)
            .collect::<Vec<_>>(),
        [1550.0, 1550.0],
        "each team's mean"
    );
    assert_eq!(find(&cluster, &party).await.team, Some(1));

    // Four players alone: the strongest plays with the weakest.
    for (player, rating) in [(5, 1450.0), (6, 1480.0), (7, 1520.0), (8, 1550.0)] {
        rate(&cluster, "ranked-2v2", player, rating).await;
    }
    let weakest = ranked(&cluster, &[5], "1").await;
    for player in 6..=8 {
        ranked(&cluster, &[player], "1").await;
    }
    run(&cluster).await;
    let matchup = matchup_of(&cluster, &weakest).await;
    assert_eq!(teams(&matchup), [["8", "5"], ["7", "6"]]);
    assert_eq!(
        matchup
            .teams
            .iter()
            .map(|team| team.rating)
            .collect::<Vec<_>>(),
        [1500.0, 1500.0]
    );
}

#[tokio::test]
async fn the_rating_window_widens_with_the_longest_wait_and_stops_at_its_limit() {
    let cluster = cluster(1).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    // 130 apart at version 1, 450 apart at version 2.
    for (player, rating) in [(1, 1500.0), (2, 1500.0), (3, 1630.0), (4, 1630.0)] {
        rate(&cluster, "ranked-2v2", player, rating).await;
    }
    for (player, rating) in [(5, 1500.0), (6, 1500.0), (7, 1950.0), (8, 1950.0)] {
        rate(&cluster, "ranked-2v2", player, rating).await;
    }
    let mut near = Vec::new();
    for player in 1..=4 {
        near.push(ranked(&cluster, &[player], "1").await);
    }
    let mut far = Vec::new();
    for player in 5..=8 {
        far.push(ranked(&cluster, &[player], "2").await);
    }
    let searching = async |tickets: &[Ticket]| {
        for ticket in tickets {
            if find(&cluster, ticket).await.status != TicketStatus::Searching {
                return false;
            }
        }
        true
    };

    run(&cluster).await;
    cluster.travel_to("2026-12-20T09:00:09Z");
    run(&cluster).await;
    assert!(searching(&near).await, "100 points wide for 9 s");
    cluster.travel_to("2026-12-20T09:00:10Z");
    run(&cluster).await;
    assert_eq!(
        find(&cluster, &near[0]).await.status,
        TicketStatus::Matched,
        "150 points wide after 10 s"
    );
    assert_eq!(matchup_of(&cluster, &near[0]).await.tickets.len(), 4);

    cluster.travel_to("2026-12-20T09:04:50Z");
    run(&cluster).await;
    assert!(searching(&far).await, "never past 400 points");
}

#[tokio::test]
async fn tickets_share_an_equal_property_and_an_overlap_keeps_their_shared_elements() {
    let cluster = cluster(1).await;
    let first = ranked(&cluster, &[1, 2], "1").await;
    let other = ranked(&cluster, &[3, 4], "2").await;
    run(&cluster).await;
    assert_eq!(find(&cluster, &first).await.status, TicketStatus::Searching);
    ranked(&cluster, &[5, 6], "1").await;
    run(&cluster).await;
    let matchup = matchup_of(&cluster, &first).await;
    assert_eq!(teams(&matchup), [["1", "2"], ["5", "6"]]);
    assert_eq!(matchup.properties, json!({ "version": "1" }));
    assert_eq!(find(&cluster, &other).await.status, TicketStatus::Searching);

    let anchor = brawl(&cluster, &[10], json!(["dust", "inferno"])).await;
    brawl(&cluster, &[11], json!(["nuke", "inferno", "dust"])).await;
    let apart = brawl(&cluster, &[12], json!(["mirage", "nuke"])).await;
    brawl(&cluster, &[13], json!(["inferno", "mirage", "dust"])).await;
    run(&cluster).await;
    let matchup = matchup_of(&cluster, &anchor).await;
    assert_eq!(*matchup.players, ["10", "11", "13"]);
    assert_eq!(
        matchup.properties,
        json!({ "maps": ["dust", "inferno"] }),
        "in the anchor's order"
    );
    assert_eq!(find(&cluster, &apart).await.status, TicketStatus::Searching);
}

#[tokio::test]
async fn a_rule_no_longer_applies_once_the_anchor_waited_its_optional_after() {
    let cluster = cluster_of(
        1,
        MatchmakingServiceProvider::new().queue(
            Queue::define("casual")
                .teams(2, 1)
                .rule(Equal::on("version").optional_after(30.seconds())),
        ),
    )
    .await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let join = async |player: u64, version: &str| {
        let version = version.to_owned();
        cluster
            .on(0, async || {
                Matchmaking::queue("casual")
                    .join(&user(player))
                    .property("version", version)
                    .await
                    .unwrap()
            })
            .await
    };
    let (old, new) = (join(1, "1.4").await, join(2, "1.5").await);
    run(&cluster).await;
    cluster.travel_to("2026-12-20T09:00:29Z");
    run(&cluster).await;
    assert_eq!(find(&cluster, &old).await.status, TicketStatus::Searching);
    cluster.travel_to("2026-12-20T09:00:30Z");
    run(&cluster).await;
    let matchup = matchup_of(&cluster, &new).await;
    assert_eq!(*matchup.players, ["1", "2"]);
    assert_eq!(
        matchup.properties,
        json!({}),
        "the versions weren't the same"
    );
}

#[tokio::test]
async fn a_matchup_plays_in_the_first_region_its_tickets_share() {
    let cluster = cluster(1).await;
    let region = async |a: &[&str], b: &[&str], players: (u64, u64)| {
        let first = duel(&cluster, players.0, a).await;
        duel(&cluster, players.1, b).await;
        run(&cluster).await;
        match find(&cluster, &first).await.status {
            TicketStatus::Searching => None,
            _ => Some(matchup_of(&cluster, &first).await.region),
        }
    };
    assert_eq!(
        region(&["eu", "us-east"], &["us-east", "eu"], (1, 2)).await,
        Some(Some("eu".to_owned())),
        "in the longest-waiting ticket's order"
    );
    assert_eq!(
        region(&["ap"], &[], (3, 4)).await,
        Some(Some("ap".to_owned())),
        "a ticket without regions takes any"
    );
    assert_eq!(
        region(&[], &["sa", "ap"], (5, 6)).await,
        Some(Some("sa".to_owned()))
    );
    assert_eq!(region(&[], &[], (7, 8)).await, Some(None), "none named one");
    assert_eq!(
        region(&["eu"], &["us-east"], (9, 10)).await,
        None,
        "none shared"
    );
}

#[tokio::test]
async fn a_free_for_all_fills_up_to_its_most_players_and_takes_its_least_once_no_one_else_fits() {
    let cluster = cluster(1).await;
    let maps = || json!(["dust"]);
    let mut tickets = Vec::new();
    for player in 1..=7 {
        tickets.push(brawl(&cluster, &[player], maps()).await);
    }
    run(&cluster).await;
    let full = matchup_of(&cluster, &tickets[0]).await;
    assert_eq!(*full.players, ["1", "2", "3", "4", "5", "6"]);
    assert_eq!(teams(&full).len(), 6, "a team per ticket");
    assert_eq!(
        find(&cluster, &tickets[6]).await.status,
        TicketStatus::Searching
    );

    let few = brawl(&cluster, &[8], maps()).await;
    run(&cluster).await;
    assert_eq!(
        find(&cluster, &few).await.status,
        TicketStatus::Searching,
        "2 of 3"
    );
    brawl(&cluster, &[9, 10], maps()).await;
    run(&cluster).await;
    let least = matchup_of(&cluster, &few).await;
    assert_eq!(
        teams(&least),
        [vec!["7"], vec!["8"], vec!["10", "9"]],
        "a party is one team of its own, its players in id order"
    );
}

#[tokio::test]
async fn a_fill_that_stalls_takes_its_last_ticket_out_once_and_goes_on() {
    let cluster = cluster(1).await;
    let first = ranked(&cluster, &[1], "1").await;
    ranked(&cluster, &[2], "1").await;
    let third = ranked(&cluster, &[3], "1").await;
    ranked(&cluster, &[4, 5], "1").await;
    run(&cluster).await;
    let matchup = matchup_of(&cluster, &first).await;
    assert_eq!(
        teams(&matchup),
        [vec!["4", "5"], vec!["1", "2"]],
        "1, 2 and 3 left no room for the party"
    );
    assert_eq!(find(&cluster, &third).await.status, TicketStatus::Searching);
}

#[tokio::test]
async fn a_run_expires_the_tickets_whose_ttl_ran_out() {
    let cluster = cluster(1).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let alone = duel(&cluster, 1, &[]).await;
    cluster.travel_to("2026-12-20T09:00:59Z");
    run(&cluster).await;
    assert_eq!(find(&cluster, &alone).await.status, TicketStatus::Searching);
    cluster.travel_to("2026-12-20T09:01:00Z");
    run(&cluster).await;
    let expired = find(&cluster, &alone).await;
    assert_eq!(
        (expired.status, expired.reason),
        (TicketStatus::Expired, Some(TicketReason::NoMatch))
    );
    duel(&cluster, 1, &[]).await;
}

#[tokio::test]
async fn a_run_skips_a_queue_another_run_holds_and_takes_it_once_the_lease_ran_out() {
    let cluster = cluster(1).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    cluster
        .on(0, async || {
            let held: Timestamp = "2026-12-20T09:00:30Z".parse().unwrap();
            db::table("matchmaking_queues")
                .insert(values! {
                    organization_id: ORGANIZATION, queue: "duel", runner: "another-run",
                    locked_until: held, runs: 1,
                })
                .await
                .unwrap();
        })
        .await;
    let alice = duel(&cluster, 1, &[]).await;
    duel(&cluster, 2, &[]).await;
    run(&cluster).await;
    cluster.travel_to("2026-12-20T09:00:29Z");
    run(&cluster).await;
    assert_eq!(find(&cluster, &alice).await.status, TicketStatus::Searching);
    cluster.travel_to("2026-12-20T09:00:30Z");
    run(&cluster).await;
    assert_eq!(find(&cluster, &alice).await.status, TicketStatus::Matched);

    // Given back at the end of the run: the next run at the same moment takes it again.
    let carol = duel(&cluster, 3, &[]).await;
    duel(&cluster, 4, &[]).await;
    run(&cluster).await;
    assert_eq!(find(&cluster, &carol).await.status, TicketStatus::Matched);
    let lease: Vec<(i64, Option<Timestamp>, Option<Timestamp>)> = cluster
        .on(0, async || {
            db::table("matchmaking_queues")
                .filter(col("queue").eq("duel"))
                .select(("runs", "locked_until", "last_run_at"))
                .get()
                .await
                .unwrap()
        })
        .await;
    let at: Timestamp = "2026-12-20T09:00:30Z".parse().unwrap();
    assert_eq!(lease, [(3, None, Some(at))]);
}

#[tokio::test]
async fn matchmaking_match_runs_every_second_on_every_server() {
    let cluster = cluster(1).await;
    let listed = cluster.app().command("schedule:list --json").await;
    listed.assert_successful();
    let tasks: Value = serde_json::from_str(listed.output()).unwrap();
    let task = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|task| {
            task["command"]
                .as_str()
                .unwrap_or("")
                .ends_with("matchmaking:match")
        })
        .unwrap_or_else(|| panic!("matchmaking:match isn't scheduled: {tasks}"));
    assert_eq!(task["repeat_seconds"], 1);
    assert_eq!(task["on_one_server"], false, "{task}");

    let alice = duel(&cluster, 1, &[]).await;
    duel(&cluster, 2, &[]).await;
    cluster
        .app()
        .command("matchmaking:match")
        .await
        .assert_successful()
        .assert_error_output_contains("Matchups found: 1;");
    assert_eq!(find(&cluster, &alice).await.status, TicketStatus::Matched);
}

#[tokio::test]
async fn the_matcher_on_several_app_servers_at_once_puts_each_ticket_in_one_matchup_whole() {
    let cluster = cluster(4).await;
    let events = cluster.fakes().await;
    for round in 0..4_u64 {
        let players = round * 100;
        cluster
            .race(24, move |i| {
                let player = players + i as u64;
                Box::pin(async move {
                    match i % 3 {
                        0 => Matchmaking::queue("duel").join(&user(player)).await,
                        1 => {
                            Matchmaking::queue("ranked-2v2")
                                .join(&user(player))
                                .property("version", "1")
                                .await
                        }
                        _ => {
                            Matchmaking::queue("ranked-2v2")
                                .join(Party::of([&user(player), &user(player + 50)]))
                                .property("version", "1")
                                .await
                        }
                    }
                    .unwrap();
                })
            })
            .await;
        cluster.race(8, |_| Box::pin(testing::run_matcher())).await;
    }
    run(&cluster).await;
    let matchups = matchups_are_whole(&cluster).await;
    assert!(matchups >= 30, "{matchups} matchups");
    let found: usize = events
        .iter()
        .map(|events| events.dispatched::<MatchFound>().len())
        .sum();
    assert_eq!(found, matchups, "MatchFound once per matchup");
}

#[tokio::test]
async fn cancels_and_joins_racing_the_matcher_end_one_way_or_the_other() {
    let cluster = cluster(4).await;
    // A connection open on every server, so no run waits for its first one.
    for server in 0..4 {
        cluster
            .on(server, async || {
                unscoped(Matchup::query().first()).await.unwrap()
            })
            .await;
    }
    let (mut cancelled, mut too_late) = (0, 0);
    for round in 0..4_u64 {
        let players = round * 1_000;
        let mut tickets = Vec::new();
        for i in 0..16 {
            tickets.push(if i % 2 == 0 {
                duel(&cluster, players + i, &[]).await
            } else {
                ranked(&cluster, &[players + i, players + 500 + i], "1").await
            });
        }
        let racing = tickets.clone();
        let results = cluster
            .race(36, move |i| {
                let ticket = racing.get(i / 2).cloned();
                Box::pin(async move {
                    match (i % 2, ticket) {
                        (0, Some(ticket)) => {
                            // Some cancels wait, up to longer than a run, so the matcher wins
                            // some of the races.
                            let wait = (i / 2 % 4) as u64 * 100;
                            tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
                            Some(ticket.cancel().await)
                        }
                        (_, Some(_)) => {
                            testing::run_matcher().await;
                            None
                        }
                        _ => Some(
                            Matchmaking::queue("duel")
                                .join(&user(players + 900 + i as u64))
                                .await,
                        ),
                    }
                })
            })
            .await;
        for (i, result) in results.into_iter().enumerate() {
            let Some(result) = result else { continue };
            let Some(ticket) = tickets.get(i / 2) else {
                assert_eq!(result.unwrap().status, TicketStatus::Searching, "a join");
                continue;
            };
            let now = find(&cluster, ticket).await;
            match result {
                Ok(answer) => {
                    assert_eq!(answer.status, TicketStatus::Cancelled);
                    assert_eq!(
                        (now.status, now.matchup_id),
                        (TicketStatus::Cancelled, None)
                    );
                    cancelled += 1;
                }
                Err(refused) => {
                    assert!(
                        matches!(error(&refused), Error::AlreadyMatched { .. }),
                        "{refused}"
                    );
                    assert_eq!(now.status, TicketStatus::Matched);
                    too_late += 1;
                }
            }
        }
    }
    run(&cluster).await;
    matchups_are_whole(&cluster).await;
    assert!(
        cancelled > 0 && too_late > 0,
        "{cancelled} cancelled, {too_late} too late"
    );
}

#[tokio::test]
async fn a_ticket_whose_rows_the_runs_limit_cut_waits_for_the_next_run() {
    let cluster = cluster(1).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    cluster
        .on(0, async || {
            let now = laravel::now().timestamp();
            let expires_at = now + 60.seconds();
            // 995 rows of tickets that match no one: a map each.
            let rows: Vec<_> = (0..995_u64)
                .map(|player| {
                    values! {
                        ticket_id: laravel::str::ulid(), organization_id: ORGANIZATION, queue: "brawl",
                        player_id: player.to_string(), queued: true, status: TicketStatus::Searching,
                        size: 1, player_rating: 1500.0, rating: 1500.0,
                        regions: db::Json(Vec::<String>::new()),
                        properties: db::Json(json!({ "maps": [format!("map-{player}")] })),
                        expires_at: expires_at, created_at: now, updated_at: now,
                    }
                })
                .collect();
            unscoped(db::table("matchmaking_tickets").insert(rows))
                .await
                .unwrap();
        })
        .await;
    let mut alone = Vec::new();
    for player in 1_000..1_003 {
        alone.push(brawl(&cluster, &[player], json!(["dust"])).await);
    }
    // Rows 999 and 1,000 of the run's 1,000, and the 1,001st.
    let party = brawl(&cluster, &[2_000, 2_001, 2_002], json!(["dust"])).await;
    run(&cluster).await;
    let matchup = matchup_of(&cluster, &alone[0]).await;
    assert_eq!(
        *matchup.players,
        ["1000", "1001", "1002"],
        "without the party's two rows"
    );
    assert_eq!(find(&cluster, &party).await.status, TicketStatus::Searching);
}
