//! Ratings: a player's rating in a queue, a result applied to it once with each system's maths,
//! and the races of results on several app servers at once.

mod common;

use common::{Cluster, ORGANIZATION, User, cluster, cluster_of, error, queues, unscoped, user};
use laravel::db::{self, values};
use laravel::time::Timestamp;
use laravel_matchmaking::prelude::*;
use laravel_matchmaking::{PendingRatings, Recorded};
use skillratings::elo::{EloConfig, EloRating, elo};
use skillratings::glicko2::{Glicko2Config, Glicko2Rating, glicko2, glicko2_rating_period};
use skillratings::weng_lin::{WengLinConfig, WengLinRating, weng_lin_multi_team};
use skillratings::{MultiTeamOutcome, Outcomes};

/// The harness's queues, which rate with Glicko-2, and one queue for each other system, with a
/// setting of its own so the tests show it's used.
fn systems() -> MatchmakingServiceProvider {
    queues()
        .queue(
            Queue::define("ladder")
                .players(2, 8)
                .ratings(Elo::new().k(24)),
        )
        .queue(
            Queue::define("arena")
                .players(2, 8)
                .ratings(WengLin::new().beta(4)),
        )
}

/// Records `result` on app server `i`.
async fn record(cluster: &Cluster, i: usize, result: PendingRatings) -> laravel::Result<Recorded> {
    cluster.on(i, async move || result.await).await
}

/// `player`'s rating in `queue`, read on app server `i`.
async fn rating_of(cluster: &Cluster, i: usize, player: u64, queue: &str) -> PlayerRating {
    let queue = queue.to_owned();
    cluster
        .on(i, async move || {
            Ratings::of(&user(player), &queue).await.unwrap()
        })
        .await
}

/// Writes each `(player, rating, deviation, volatility)` row of `queue`, as earlier results left
/// them.
async fn seed(cluster: &Cluster, queue: &str, ratings: &[(u64, f64, f64, f64)]) {
    let (queue, ratings) = (queue.to_owned(), ratings.to_vec());
    cluster
        .on(0, async move || {
            let now = laravel::now().timestamp();
            for (player, rating, deviation, volatility) in ratings {
                unscoped(db::table("matchmaking_ratings").insert(values! {
                    organization_id: ORGANIZATION, queue: queue.as_str(),
                    player_id: player.to_string(), rating: rating, deviation: deviation,
                    volatility: volatility, games: 3, created_at: now, updated_at: now,
                }))
                .await
                .unwrap();
            }
        })
        .await;
}

/// How many rows `table` has.
async fn rows(cluster: &Cluster, table: &'static str) -> u64 {
    cluster
        .on(0, async || {
            unscoped(db::table(table).count()).await.unwrap()
        })
        .await
}

/// `got` is `want`, to 1e-9.
#[track_caller]
fn close(got: f64, want: f64) {
    assert!((got - want).abs() < 1e-9, "{got} isn't {want}");
}

/// `rating` is Glicko-2's `want`.
#[track_caller]
fn is_glicko(rating: &PlayerRating, want: Glicko2Rating) {
    close(rating.rating, want.rating);
    close(rating.deviation, want.deviation);
    close(rating.volatility, want.volatility);
}

#[tokio::test]
async fn a_player_with_no_result_has_the_start_of_the_queues_system_not_saved() {
    let cluster = cluster_of(2, systems()).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let at: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();

    let glicko2 = rating_of(&cluster, 0, 7, "duel").await;
    assert_eq!(
        (glicko2.rating, glicko2.deviation, glicko2.volatility),
        (1500.0, 350.0, 0.06)
    );
    assert_eq!((glicko2.id, glicko2.games), (0, 0), "not saved");
    assert_eq!(
        (
            glicko2.organization_id,
            glicko2.queue.as_str(),
            glicko2.player_id.as_str()
        ),
        (ORGANIZATION, "duel", "7")
    );
    assert_eq!((glicko2.created_at, glicko2.updated_at), (at, at));
    let elo = rating_of(&cluster, 1, 7, "ladder").await;
    assert_eq!(
        (elo.rating, elo.deviation, elo.volatility),
        (1000.0, 0.0, 0.0)
    );
    let weng_lin = rating_of(&cluster, 1, 7, "arena").await;
    assert_eq!((weng_lin.rating, weng_lin.volatility), (25.0, 0.0));
    close(weng_lin.deviation, 25.0 / 3.0);
    assert_eq!(
        cluster.count("matchmaking_ratings", "player_id", "7").await,
        0
    );

    seed(&cluster, "ranked-2v2", &[(9, 1600.0, 80.0, 0.05)]).await;
    let saved = rating_of(&cluster, 1, 9, "ranked-2v2").await;
    assert_eq!(
        (saved.rating, saved.deviation, saved.games),
        (1600.0, 80.0, 3)
    );
    assert_ne!(saved.id, 0);
    assert_eq!(
        rating_of(&cluster, 0, 9, "duel").await.rating,
        1500.0,
        "a rating is the queue's"
    );

    let unknown = cluster
        .on(0, async || {
            Ratings::of(&user(7), "ranked").await.unwrap_err()
        })
        .await;
    assert_eq!(
        error(&unknown),
        Error::UnknownQueue {
            queue: "ranked".into()
        }
    );
}

#[tokio::test]
async fn a_duel_moves_the_winner_up_and_the_loser_down_as_glicko2_does() {
    let cluster = cluster(2).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let recorded = record(
        &cluster,
        0,
        Ratings::record("duel", "match-1")
            .place(&user(8), 2)
            .place(&user(7), 1),
    )
    .await
    .unwrap();
    assert!(recorded.applied);
    let [loser, winner] = &recorded.ratings[..] else {
        panic!("two ratings: {recorded:?}");
    };
    assert_eq!(
        (loser.player_id.as_str(), winner.player_id.as_str()),
        ("8", "7"),
        "as named"
    );
    let (won, lost) = glicko2(
        &Glicko2Rating::new(),
        &Glicko2Rating::new(),
        &Outcomes::WIN,
        &Glicko2Config::new(),
    );
    is_glicko(winner, won);
    is_glicko(loser, lost);
    assert!(winner.rating > 1500.0 && loser.rating < 1500.0);
    assert_eq!((winner.games, loser.games), (1, 1));
    assert_eq!(winner.updated_at, "2026-12-20T09:00:00Z".parse().unwrap());
    assert_ne!(winner.id, 0);
    assert_eq!(
        &rating_of(&cluster, 1, 7, "duel").await,
        winner,
        "another app server reads it as it was written"
    );
    assert_eq!(&rating_of(&cluster, 1, 8, "duel").await, loser);

    cluster.travel_to("2026-12-20T09:05:00Z");
    let rematch = record(
        &cluster,
        1,
        Ratings::record("duel", "match-2")
            .place(&user(7), 2)
            .place(&user(8), 1),
    )
    .await
    .unwrap();
    let (lost, won) = glicko2(&won, &lost, &Outcomes::LOSS, &Glicko2Config::new());
    is_glicko(&rematch.ratings[0], lost);
    is_glicko(&rematch.ratings[1], won);
    assert_eq!((rematch.ratings[0].games, rematch.ratings[1].games), (2, 2));
    assert_eq!(
        cluster.count("matchmaking_results", "queue", "duel").await,
        2
    );
}

#[tokio::test]
async fn glicko2_rates_each_player_against_every_other_team_in_one_rating_period() {
    let cluster = cluster(1).await;
    let players = [
        (1, 1600.0, 80.0, 0.06),
        (2, 1400.0, 200.0, 0.07),
        (3, 1500.0, 350.0, 0.06),
        (4, 1550.0, 120.0, 0.05),
    ];
    seed(&cluster, "ranked-2v2", &players).await;
    let [p1, p2, p3, p4] = players.map(|(_, rating, deviation, volatility)| Glicko2Rating {
        rating,
        deviation,
        volatility,
    });
    let team = |a: Glicko2Rating, b: Glicko2Rating| Glicko2Rating {
        rating: (a.rating + b.rating) / 2.0,
        deviation: ((a.deviation.powi(2) + b.deviation.powi(2)) / 2.0).sqrt(),
        volatility: (a.volatility + b.volatility) / 2.0,
    };
    let (first, second) = (team(p1, p2), team(p3, p4));
    let config = Glicko2Config::new();
    let recorded = record(
        &cluster,
        0,
        Ratings::record("ranked-2v2", "match-1")
            .team([&user(1), &user(2)], 1)
            .team([&user(3), &user(4)], 2),
    )
    .await
    .unwrap();
    let want = [
        glicko2_rating_period(&p1, &[(second, Outcomes::WIN)], &config),
        glicko2_rating_period(&p2, &[(second, Outcomes::WIN)], &config),
        glicko2_rating_period(&p3, &[(first, Outcomes::LOSS)], &config),
        glicko2_rating_period(&p4, &[(first, Outcomes::LOSS)], &config),
    ];
    for (rating, want) in recorded.ratings.iter().zip(want) {
        is_glicko(rating, want);
        assert_eq!(rating.games, 4);
    }

    // A free-for-all with a tie: first beats both, the two seconds draw.
    let recorded = record(
        &cluster,
        0,
        Ratings::record("brawl", "match-2")
            .place(&user(1), 1)
            .place(&user(2), 2)
            .place(&user(3), 2),
    )
    .await
    .unwrap();
    let start = Glicko2Rating::new();
    let want = [
        glicko2_rating_period(
            &start,
            &[(start, Outcomes::WIN), (start, Outcomes::WIN)],
            &config,
        ),
        glicko2_rating_period(
            &start,
            &[(start, Outcomes::LOSS), (start, Outcomes::DRAW)],
            &config,
        ),
    ];
    is_glicko(&recorded.ratings[0], want[0]);
    is_glicko(&recorded.ratings[1], want[1]);
    is_glicko(&recorded.ratings[2], want[1]);
}

#[tokio::test]
async fn elo_rates_each_player_with_the_sum_of_their_changes_against_every_other_team() {
    let cluster = cluster_of(1, systems()).await;
    let players = [(1, 1100.0), (2, 900.0), (3, 1000.0), (4, 1200.0)];
    let seeded: Vec<(u64, f64, f64, f64)> = players
        .iter()
        .map(|&(id, rating)| (id, rating, 0.0, 0.0))
        .collect();
    seed(&cluster, "ladder", &seeded).await;
    let config = EloConfig { k: 24.0 };
    let [p1, p2, p3, p4] = players.map(|(_, rating)| EloRating { rating });
    let (first, second) = (
        EloRating {
            rating: (p1.rating + p2.rating) / 2.0,
        },
        EloRating {
            rating: (p3.rating + p4.rating) / 2.0,
        },
    );
    let recorded = record(
        &cluster,
        0,
        Ratings::record("ladder", "match-1")
            .team([&user(1), &user(2)], 2)
            .team([&user(3), &user(4)], 1),
    )
    .await
    .unwrap();
    let want = [
        elo(&p1, &second, &Outcomes::LOSS, &config).0,
        elo(&p2, &second, &Outcomes::LOSS, &config).0,
        elo(&p3, &first, &Outcomes::WIN, &config).0,
        elo(&p4, &first, &Outcomes::WIN, &config).0,
    ];
    for (rating, want) in recorded.ratings.iter().zip(want) {
        close(rating.rating, want.rating);
        assert_eq!(
            (rating.deviation, rating.volatility, rating.games),
            (0.0, 0.0, 4)
        );
    }

    // A free-for-all with a tie, of players whose ratings differ: each pair's change, summed.
    let [a, b, c] = [
        &recorded.ratings[0],
        &recorded.ratings[1],
        &recorded.ratings[2],
    ]
    .map(|rating| EloRating {
        rating: rating.rating,
    });
    let change = |player: EloRating, other: EloRating, outcome: Outcomes| {
        elo(&player, &other, &outcome, &config).0.rating - player.rating
    };
    let recorded = record(
        &cluster,
        0,
        Ratings::record("ladder", "match-2")
            .place(&user(1), 1)
            .place(&user(2), 2)
            .place(&user(3), 2),
    )
    .await
    .unwrap();
    close(
        recorded.ratings[0].rating,
        a.rating + change(a, b, Outcomes::WIN) + change(a, c, Outcomes::WIN),
    );
    close(
        recorded.ratings[1].rating,
        b.rating + change(b, a, Outcomes::LOSS) + change(b, c, Outcomes::DRAW),
    );
    close(
        recorded.ratings[2].rating,
        c.rating + change(c, a, Outcomes::LOSS) + change(c, b, Outcomes::DRAW),
    );
}

#[tokio::test]
async fn weng_lin_rates_every_team_at_once() {
    let cluster = cluster_of(1, systems()).await;
    let players = [
        (1, 28.0, 4.0),
        (2, 22.0, 6.0),
        (3, 25.0, 25.0 / 3.0),
        (4, 30.0, 2.5),
    ];
    let seeded: Vec<(u64, f64, f64, f64)> = players
        .iter()
        .map(|&(id, rating, uncertainty)| (id, rating, uncertainty, 0.0))
        .collect();
    seed(&cluster, "arena", &seeded).await;
    let config = WengLinConfig {
        beta: 4.0,
        ..WengLinConfig::new()
    };
    let [p1, p2, p3, p4] = players.map(|(_, rating, uncertainty)| WengLinRating {
        rating,
        uncertainty,
    });
    let recorded = record(
        &cluster,
        0,
        Ratings::record("arena", "match-1")
            .team([&user(1), &user(2)], 2)
            .team([&user(3)], 1)
            .team([&user(4)], 2),
    )
    .await
    .unwrap();
    let want = weng_lin_multi_team(
        &[
            (&[p1, p2][..], MultiTeamOutcome::new(2)),
            (&[p3][..], MultiTeamOutcome::new(1)),
            (&[p4][..], MultiTeamOutcome::new(2)),
        ],
        &config,
    );
    for (rating, want) in recorded.ratings.iter().zip(want.concat()) {
        close(rating.rating, want.rating);
        close(rating.deviation, want.uncertainty);
        assert_eq!((rating.volatility, rating.games), (0.0, 4));
    }
    assert!(recorded.ratings[2].rating > 25.0, "the winner went up");
}

#[tokio::test]
async fn a_result_recorded_again_changes_nothing_and_answers_the_ratings_as_they_are() {
    let cluster = cluster(2).await;
    // A clock finer than the database's microseconds, as Linux's is.
    cluster.travel_to("2026-12-20T09:00:00.123456789Z");
    let first = record(
        &cluster,
        0,
        Ratings::record("duel", "match-1")
            .place(&user(7), 1)
            .place(&user(8), 2),
    )
    .await
    .unwrap();
    let again = record(
        &cluster,
        1,
        Ratings::record("duel", "match-1")
            .place(&user(7), 1)
            .place(&user(8), 2),
    )
    .await
    .unwrap();
    assert!(!again.applied);
    assert_eq!(again.ratings, first.ratings);

    // The key decides, whatever the result says: a player it didn't name has their start.
    let other = record(
        &cluster,
        1,
        Ratings::record("duel", "match-1")
            .place(&user(9), 1)
            .place(&user(7), 2),
    )
    .await
    .unwrap();
    assert!(!other.applied);
    assert_eq!((other.ratings[0].rating, other.ratings[0].id), (1500.0, 0));
    assert_eq!(other.ratings[1], first.ratings[0]);
    assert_eq!(rating_of(&cluster, 0, 7, "duel").await.games, 1);
    assert_eq!(
        cluster.count("matchmaking_ratings", "player_id", "9").await,
        0
    );

    // A key is the queue's.
    let brawl = record(
        &cluster,
        0,
        Ratings::record("brawl", "match-1")
            .place(&user(7), 1)
            .place(&user(8), 2),
    )
    .await
    .unwrap();
    assert!(brawl.applied);
    assert_eq!(
        cluster
            .count("matchmaking_results", "result_key", "match-1")
            .await,
        2
    );
}

#[tokio::test]
async fn one_result_recorded_many_times_at_once_on_several_app_servers_is_applied_once() {
    let cluster = cluster(4).await;
    let results = cluster
        .race(24, |_| {
            Box::pin(async {
                Ratings::record("duel", "match-1")
                    .place(&user(7), 1)
                    .place(&user(8), 2)
                    .await
            })
        })
        .await;
    let results: Vec<Recorded> = results.into_iter().map(Result::unwrap).collect();
    let applied: Vec<&Recorded> = results.iter().filter(|result| result.applied).collect();
    assert_eq!(applied.len(), 1, "applied once");
    for result in &results {
        assert_eq!(
            result.ratings, applied[0].ratings,
            "each answers the ratings after it"
        );
    }
    assert_eq!(rating_of(&cluster, 0, 7, "duel").await.games, 1);
    assert_eq!(rating_of(&cluster, 0, 8, "duel").await.games, 1);
    assert_eq!(
        cluster
            .count("matchmaking_results", "result_key", "match-1")
            .await,
        1
    );
}

#[tokio::test]
async fn results_that_share_a_player_at_once_on_several_app_servers_are_all_applied() {
    let cluster = cluster(4).await;
    let results = cluster
        .race(16, |i| {
            Box::pin(async move {
                Ratings::record("duel", format!("match-{i}"))
                    .place(&user(1), 1)
                    .place(&user(i as u64 + 2), 2)
                    .await
            })
        })
        .await;
    assert!(results.into_iter().all(|result| result.unwrap().applied));
    // Each opponent starts at 1,500, so the winner's rating is the same in any order.
    let config = Glicko2Config::new();
    let want = (0..16).fold(Glicko2Rating::new(), |player, _| {
        glicko2(&player, &Glicko2Rating::new(), &Outcomes::WIN, &config).0
    });
    let winner = rating_of(&cluster, 0, 1, "duel").await;
    assert_eq!(winner.games, 16, "every result counted");
    is_glicko(&winner, want);
    for opponent in 2..18 {
        assert_eq!(rating_of(&cluster, 1, opponent, "duel").await.games, 1);
    }
}

#[tokio::test]
async fn results_of_two_players_named_in_either_order_at_once_are_all_applied() {
    let cluster = cluster_of(4, systems()).await;
    let results = cluster
        .race(20, |i| {
            Box::pin(async move {
                let (first, second) = if i % 2 == 0 { (1, 2) } else { (2, 1) };
                Ratings::record("ladder", format!("match-{i}"))
                    .place(&user(first), 1)
                    .place(&user(second), 2)
                    .await
            })
        })
        .await;
    assert!(results.into_iter().all(|result| result.unwrap().applied));
    let (one, two) = (
        rating_of(&cluster, 0, 1, "ladder").await,
        rating_of(&cluster, 0, 2, "ladder").await,
    );
    assert_eq!((one.games, two.games), (20, 20));
    // An Elo duel moves both players by the same points: a lost write would break the sum.
    close(one.rating + two.rating, 2000.0);
}

#[tokio::test]
async fn a_result_that_cant_be_one_is_refused_before_anything_is_written() {
    let cluster = cluster(1).await;
    let refused = |result: PendingRatings| async move { error(&result.await.unwrap_err()) };
    let (seven, eight) = (user(7), user(8));
    let cases: Vec<(PendingRatings, &str, &str)> = vec![
        (
            Ratings::record("duel", "match-1"),
            "That result has no players.",
            "Ratings::record(\"duel\", \"match-1\") has no players: chain .team([..], place)",
        ),
        (
            Ratings::record("duel", "match-1")
                .team(&[] as &[User], 1)
                .place(&eight, 2),
            "That result has a team of no players.",
            ".team([], 1) has no players",
        ),
        (
            Ratings::record("ranked-2v2", "match-1").team([&seven, &eight], 1),
            "That result has one team.",
            "has one team: a result rates teams against each other",
        ),
        (
            Ratings::record("duel", "match-1")
                .place(&seven, 0)
                .place(&eight, 1),
            "That result has a place of 0.",
            "places start at 1",
        ),
        (
            Ratings::record("ranked-2v2", "match-1")
                .team([&seven, &eight], 1)
                .team([&user(9), &seven], 2),
            "That result has a player twice.",
            "has the player \"7\" twice",
        ),
        (
            Ratings::record("duel", "")
                .place(&seven, 1)
                .place(&eight, 2),
            "That result's key isn't valid.",
            "Ratings::record(\"duel\", ..) has a key of 0 characters: give the result's stable id",
        ),
        (
            Ratings::record("duel", "m".repeat(129))
                .place(&seven, 1)
                .place(&eight, 2),
            "That result's key isn't valid.",
            "has a key of 129 characters: give the result's stable id, 1 to 128 characters",
        ),
        (
            Ratings::record("duel", "match\n1")
                .place(&seven, 1)
                .place(&eight, 2),
            "That result's key isn't valid.",
            "has a key of 7 characters with a control character",
        ),
    ];
    for (result, plain, developer) in cases {
        match cluster.on(0, async || refused(result).await).await {
            Error::Invalid { reason, message } => {
                assert_eq!(reason, plain);
                assert!(
                    message.contains(developer),
                    "{message:?} names {developer:?}"
                );
            }
            other => panic!("not Invalid: {other:?}"),
        }
    }
    let unknown = cluster
        .on(0, async || {
            refused(
                Ratings::record("ranked", "match-1")
                    .place(&user(7), 1)
                    .place(&user(8), 2),
            )
            .await
        })
        .await;
    assert_eq!(
        unknown,
        Error::UnknownQueue {
            queue: "ranked".into()
        }
    );
    assert_eq!(rows(&cluster, "matchmaking_results").await, 0);
    assert_eq!(rows(&cluster, "matchmaking_ratings").await, 0);

    // The limits themselves are a result: a key of 128 characters, of more than one byte each.
    let longest = record(
        &cluster,
        0,
        Ratings::record("duel", "é".repeat(128))
            .place(&seven, 1)
            .place(&eight, 1),
    )
    .await
    .unwrap();
    assert!(longest.applied);
    assert_eq!(
        longest.ratings[0].rating, longest.ratings[1].rating,
        "a draw"
    );
}
