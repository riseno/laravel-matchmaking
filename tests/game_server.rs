//! The `game-server` feature: each matchup's match from laravel-game-server, between a real match
//! server and a real app over HTTP, from the players' tickets to their own seats, the result and
//! their ratings, once; a match that's abandoned handing its players back; no server ready,
//! retried as routine; and all of it on several app servers at once.

#![cfg(feature = "game-server")]

mod common;

use std::time::Duration;

use common::{Cluster, Logs, User, application, cluster_with, duel, signing_in, unscoped, user};
use laravel::db::{self, col};
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use laravel_game_server::testing as game_servers;
use laravel_game_server::{
    Fleet, FleetKey, GameMatch, GameServerServiceProvider, GameServers, MatchAbandoned,
    MatchCompleted,
};
use laravel_game_server_client::{GameServer as MatchServer, Registration};
use laravel_matchmaking::prelude::*;
use laravel_matchmaking::testing;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// eu-ranked beats every second, so a match reaches its server within one; eu-slow every minute
/// and is out after one missed beat, so the app's clock can pass it.
fn fleets() -> GameServerServiceProvider {
    GameServerServiceProvider::new()
        .fleet(
            Fleet::define("eu-ranked")
                .region("eu")
                .heartbeat_every(1.seconds()),
        )
        .fleet(
            Fleet::define("eu-slow")
                .region("eu")
                .heartbeat_every(60.seconds())
                .unhealthy_after(1),
        )
}

/// A 2v2 on eu-ranked and a duel of `ttl` seconds on eu-slow, each handed off to
/// laravel-game-server, with the ticket route.
fn queues(ttl: i64) -> MatchmakingServiceProvider {
    MatchmakingServiceProvider::new()
        .queue(
            Queue::define("ranked-2v2")
                .teams(2, 2)
                .hand_off(GameServerHandOff::new().region("eu").fleet("eu-ranked")),
        )
        .queue(
            Queue::define("duel")
                .teams(2, 1)
                .ticket_ttl(ttl.seconds())
                .hand_off(GameServerHandOff::new().region("eu").fleet("eu-slow")),
        )
        .routes::<User>()
}

/// `n` instances with laravel-game-server's provider and [`queues`].
async fn cluster(n: usize, ttl: i64) -> Cluster {
    cluster_with(n, move |url, _| {
        signing_in(application(url)).with_providers(move |providers| {
            providers.add(fleets());
            providers.add(queues(ttl));
        })
    })
    .await
}

/// Serve the first instance on a free local port, for a real match server: laravel-game-server's
/// API's URL. `Application::serve` binds its own address, so the port is one that was free a
/// moment ago.
async fn serve(cluster: &Cluster) -> String {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let app = cluster.app().clone();
    tokio::spawn(async move { app.serve(("127.0.0.1", port)).await });
    for _ in 0..250 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return format!("http://127.0.0.1:{port}/game");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the app didn't start serving on port {port}");
}

async fn run(cluster: &Cluster) {
    cluster.on(0, async || testing::run_matcher().await).await;
}

async fn find(cluster: &Cluster, ticket: &Ticket) -> Ticket {
    let id = ticket.id;
    cluster
        .on(0, async move || Ticket::find(id).await.unwrap().unwrap())
        .await
}

/// The matchup `ticket` is in.
async fn matchup_of(cluster: &Cluster, ticket: &Ticket) -> Matchup {
    let ticket = find(cluster, ticket).await;
    cluster
        .on(0, async || ticket.matchup().await.unwrap().unwrap())
        .await
}

async fn rating(cluster: &Cluster, player: u64) -> PlayerRating {
    cluster
        .on(0, async || {
            Ratings::of(&user(player), "ranked-2v2").await.unwrap()
        })
        .await
}

/// Every `E` laravel-game-server's outbox carried, delivered once more on instance `i`, as its
/// tick does after a crash between a delivery and its mark.
async fn deliver_again<E: DeserializeOwned + Send + Sync + 'static>(
    cluster: &Cluster,
    i: usize,
    name: &str,
) {
    let name = name.to_owned();
    cluster
        .on(i, async move || {
            let payloads: Vec<String> = db::table("game_server_outbox")
                .filter(col("name").eq(name))
                .pluck("payload")
                .await
                .unwrap();
            for payload in payloads {
                let event: E = serde_json::from_str(&payload).unwrap();
                laravel::event::dispatch(event).await.unwrap();
            }
        })
        .await;
}

#[tokio::test]
async fn a_matchup_plays_on_a_real_match_server_and_its_result_rates_its_players_once() {
    let cluster = cluster(1, 300).await;
    let url = serve(&cluster).await;
    let key = cluster
        .on(0, async || {
            FleetKey::issue("eu-ranked").await.unwrap().plain_text
        })
        .await;
    let server = MatchServer::register(
        Registration::new(&url, key)
            .address("203.0.113.7")
            .port("game", 7777),
    )
    .await
    .unwrap();
    server.ready().await.unwrap();

    let mut tickets = Vec::new();
    for player in 1..=4 {
        tickets.push(
            cluster
                .on(0, async || {
                    Matchmaking::queue("ranked-2v2")
                        .join(&user(player))
                        .await
                        .unwrap()
                })
                .await,
        );
    }
    run(&cluster).await;

    // The matchup's connection is the allocation, without the join tokens.
    let matchup = matchup_of(&cluster, &tickets[0]).await;
    assert_eq!(matchup.status, MatchupStatus::Assigned);
    let connection = matchup.connection.clone().unwrap();
    let match_id = connection["match_id"].as_str().unwrap().to_owned();
    assert_eq!(connection["server_id"], server.id());
    assert_eq!(
        (&connection["address"], &connection["ports"]),
        (&json!("203.0.113.7"), &json!({ "game": 7777 }))
    );
    assert_eq!(connection.get("join_tokens"), None);
    let id: laravel::str::Ulid = match_id.parse().unwrap();
    let game_match = cluster
        .on(0, async || {
            unscoped(GameMatch::find(id)).await.unwrap().unwrap()
        })
        .await;
    assert_eq!(game_match.allocation_key, Some(matchup.id.to_string()));

    // A hand-off tried again, as after a lost answer, gets the same match.
    let again = cluster
        .on(0, async || {
            GameServerHandOff::new()
                .region("eu")
                .fleet("eu-ranked")
                .hand_off(&matchup)
                .await
                .unwrap()
        })
        .await;
    assert_eq!(again.connection["match_id"], match_id);
    // Its tickets named no region, so a hand-off without one of its own has none to allocate in.
    assert_eq!(matchup.region, None);
    let nowhere = cluster
        .on(0, async || {
            GameServerHandOff::new()
                .hand_off(&matchup)
                .await
                .map(drop)
                .unwrap_err()
        })
        .await;
    assert!(nowhere.to_string().contains("has no region"), "{nowhere}");

    // The next heartbeat brings the match, its teams named 1 and 2.
    let assignment = tokio::time::timeout(Duration::from_secs(5), server.next_assignment())
        .await
        .expect("a heartbeat a second")
        .unwrap()
        .unwrap();
    assert_eq!(assignment.match_id, match_id);
    let teams: Vec<(String, Vec<String>)> = assignment
        .teams
        .iter()
        .map(|team| (team.name.clone(), team.players.clone()))
        .collect();
    let want: Vec<(String, Vec<String>)> = (1..)
        .zip(matchup.teams.iter())
        .map(|(name, team): (u32, _)| (name.to_string(), team.players.clone()))
        .collect();
    assert_eq!(teams, want);

    // Each player gets their own seat from the route, never cached, and the server lets them in.
    let mut answers = Vec::new();
    for (player, ticket) in (1_u64..).zip(&tickets) {
        let response = cluster
            .app()
            .get(format!("/matchmaking/tickets/{}", ticket.id))
            .acting_as(&user(player))
            .await;
        response
            .assert_ok()
            .assert_header("cache-control", "no-store");
        let seat = response.json()["data"]["matchup"]["seat"].clone();
        assert_eq!(seat["player"], player.to_string());
        assert_eq!(seat["match_id"], match_id);
        assert_eq!(seat["address"], "203.0.113.7");
        let token = seat["token"].as_str().unwrap().to_owned();
        let join = server.verify_join(&token).await.unwrap();
        assert_eq!(
            (join.match_id.as_str(), join.player.as_str()),
            (match_id.as_str(), player.to_string().as_str())
        );
        answers.push((token, response.text()));
    }
    for (i, (_, body)) in answers.iter().enumerate() {
        for (j, (token, _)) in answers.iter().enumerate() {
            assert_eq!(
                body.contains(token.as_str()),
                i == j,
                "seat {j} in answer {i}"
            );
        }
    }

    // The result rates the players, team 1 first.
    server
        .report(&assignment)
        .place_team("1", 1)
        .place_team("2", 2)
        .await
        .unwrap();
    let winners = &matchup.teams[0].players;
    let mut rated = Vec::new();
    for player in 1..=4 {
        let rating = rating(&cluster, player).await;
        assert_eq!(rating.games, 1, "player {player}");
        assert_eq!(
            rating.rating > 1500.0,
            winners.contains(&player.to_string()),
            "player {player}: {}",
            rating.rating
        );
        rated.push(rating);
    }

    // It was played: the matchup is completed and its seats are gone, so the route tells "you
    // played" from "go and play".
    let played = matchup_of(&cluster, &tickets[0]).await;
    assert_eq!(played.status, MatchupStatus::Completed);
    let completed_at = played.completed_at.expect("completed_at");
    assert_eq!(played.seat("1"), None);
    let shown = cluster
        .app()
        .get(format!("/matchmaking/tickets/{}", tickets[0].id))
        .acting_as(&user(1))
        .await
        .json();
    let shown = &shown["data"];
    assert_eq!(
        (
            &shown["status"],
            &shown["matchup"]["status"],
            &shown["matchup"]["seat"]
        ),
        (&json!("assigned"), &json!("completed"), &Value::Null)
    );
    assert_eq!(shown["matchup"]["completed_at"], json!(completed_at));
    assert_eq!(shown["matchup"]["connection"]["match_id"], match_id);

    // Delivered again, it changes nothing; and the match can't be abandoned once it was played.
    deliver_again::<MatchCompleted>(&cluster, 0, "MatchCompleted").await;
    for (player, before) in (1..=4).zip(&rated) {
        assert_eq!(&rating(&cluster, player).await, before, "player {player}");
    }
    let abandoned = cluster
        .on(0, async || {
            let payload: String = db::table("game_server_outbox")
                .filter(col("name").eq("MatchCompleted"))
                .value("payload")
                .await
                .unwrap()
                .unwrap();
            let completed: Value = serde_json::from_str(&payload).unwrap();
            json!({ "game_match": completed["game_match"], "reason": "server_shutdown" })
        })
        .await;
    let abandoned: MatchAbandoned = serde_json::from_value(abandoned).unwrap();
    cluster
        .on(0, async || {
            laravel::event::dispatch(abandoned).await.unwrap()
        })
        .await;
    let after = matchup_of(&cluster, &tickets[0]).await;
    assert_eq!(
        (after.status, after.completed_at),
        (MatchupStatus::Completed, Some(completed_at))
    );
    for ticket in &tickets {
        assert_eq!(find(&cluster, ticket).await.status, TicketStatus::Assigned);
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_abandoned_match_puts_its_tickets_back_while_their_ttl_lasts_and_expires_the_rest() {
    for (ttl, back) in [(90, true), (60, false)] {
        let cluster = cluster(1, ttl).await;
        cluster.travel_to("2026-12-20T09:00:00Z");
        cluster
            .on(0, async || game_servers::ready_server("eu-slow").await)
            .await;
        let (alice, bob) = (duel(&cluster, 1).await, duel(&cluster, 2).await);
        run(&cluster).await;
        let matchup = matchup_of(&cluster, &alice).await;
        assert_eq!(matchup.status, MatchupStatus::Assigned);
        // Bob queues again while the match plays, so his ticket can't come back beside the new one.
        let again = duel(&cluster, 2).await;

        // A minute and a second without a heartbeat: the sweeper abandons the match.
        cluster.travel_to("2026-12-20T09:01:01Z");
        cluster.on(0, async || game_servers::sweep().await).await;
        let check = async || {
            let failed = cluster
                .on(0, async || {
                    unscoped(Matchup::query().find(matchup.id))
                        .await
                        .unwrap()
                        .unwrap()
                })
                .await;
            assert_eq!(failed.status, MatchupStatus::Failed);
            assert!(
                failed
                    .last_error
                    .as_deref()
                    .is_some_and(|error| error.contains("abandoned")),
                "{:?}",
                failed.last_error
            );
            let alice = find(&cluster, &alice).await;
            if back {
                assert_eq!(
                    (alice.status, alice.reason, alice.matchup_id, alice.ended_at),
                    (
                        TicketStatus::Searching,
                        Some(TicketReason::HandOffFailed),
                        None,
                        None
                    ),
                    "back to searching, keeping its wait and its TTL"
                );
                assert_eq!(
                    alice.created_at,
                    "2026-12-20T09:00:00Z".parse::<Timestamp>().unwrap()
                );
            } else {
                assert_eq!(
                    (alice.status, alice.reason),
                    (TicketStatus::Expired, Some(TicketReason::HandOffFailed)),
                    "past its TTL"
                );
            }
            let bob = find(&cluster, &bob).await;
            assert_eq!(
                (bob.status, bob.reason),
                (TicketStatus::Expired, Some(TicketReason::HandOffFailed))
            );
            assert_eq!(find(&cluster, &again).await.status, TicketStatus::Searching);
        };
        check().await;

        // Delivered again, it changes nothing.
        deliver_again::<MatchAbandoned>(&cluster, 0, "MatchAbandoned").await;
        check().await;
    }
}

#[tokio::test]
async fn no_server_ready_is_routine_so_the_matcher_logs_it_below_error_and_tries_again() {
    let logs = Logs::default();
    let _logging = tracing::subscriber::set_default(logs.clone());
    // A second dispatcher, so tracing asks every dispatcher whether a log line is wanted.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let cluster = cluster(1, 60).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let alice = duel(&cluster, 1).await;
    duel(&cluster, 2).await;
    cluster
        .app()
        .command("matchmaking:match")
        .await
        .assert_successful();
    let found = matchup_of(&cluster, &alice).await;
    assert_eq!(found.status, MatchupStatus::Found);
    let error = found.last_error.unwrap_or_default();
    assert!(error.contains("No server of region \"eu\""), "{error}");
    let retried = logs.at(tracing::Level::DEBUG);
    assert!(
        retried
            .iter()
            .any(|line| line.contains("No server of region")),
        "{retried:?}"
    );
    assert_eq!(logs.at(tracing::Level::WARN), Vec::<String>::new());
    assert_eq!(logs.at(tracing::Level::ERROR), Vec::<String>::new());

    cluster
        .on(0, async || game_servers::ready_server("eu-slow").await)
        .await;
    run(&cluster).await;
    assert_eq!(
        matchup_of(&cluster, &alice).await.status,
        MatchupStatus::Assigned
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn matchers_and_results_on_several_app_servers_at_once_place_and_rate_each_matchup_once() {
    let cluster = cluster(3, 300).await;
    let server = cluster
        .on(0, async || {
            game_servers::ready_server("eu-ranked").capacity(2).await
        })
        .await;
    for player in 1..=8 {
        cluster
            .on(0, async || {
                Matchmaking::queue("ranked-2v2")
                    .join(&user(player))
                    .await
                    .unwrap()
            })
            .await;
    }
    cluster.warm().await;
    cluster.race(6, |_| Box::pin(testing::run_matcher())).await;
    let matchups = cluster
        .on(0, async || unscoped(Matchup::query().get()).await.unwrap())
        .await;
    assert_eq!(matchups.len(), 2);
    assert!(
        matchups
            .iter()
            .all(|matchup| matchup.status == MatchupStatus::Assigned)
    );
    let matches = cluster
        .on(0, async || {
            unscoped(GameMatch::query().get()).await.unwrap()
        })
        .await;
    assert_eq!(matches.len(), 2, "one match each");

    // Each match's result, reported on every app server at once, and its first team wins.
    let results: Vec<(String, Value)> = matchups
        .iter()
        .map(|matchup| {
            let placements: Vec<Value> = matchup
                .teams
                .iter()
                .zip(1..)
                .flat_map(|(team, place): (_, u32)| {
                    team.players
                        .iter()
                        .map(move |player| json!({ "player": player, "place": place }))
                })
                .collect();
            let id = matchup.connection.as_ref().unwrap()["match_id"]
                .as_str()
                .unwrap()
                .to_owned();
            (id, json!({ "placements": placements }))
        })
        .collect();
    let token = server.token.clone();
    let apps = cluster.apps.clone();
    cluster
        .race(6, move |i| {
            let (app, (id, body), token) =
                (apps[i % 3].clone(), results[i % 2].clone(), token.clone());
            Box::pin(async move {
                app.post(format!("/game/matches/{id}/result"))
                    .token(&token)
                    .json(body)
                    .await
                    .assert_ok();
            })
        })
        .await;
    // And every server delivers the events again at once.
    let apps = cluster.apps.len();
    tokio::join!(
        deliver_again::<MatchCompleted>(&cluster, 0, "MatchCompleted"),
        deliver_again::<MatchCompleted>(&cluster, 1, "MatchCompleted"),
        deliver_again::<MatchCompleted>(&cluster, apps - 1, "MatchCompleted"),
    );
    for player in 1..=8 {
        assert_eq!(rating(&cluster, player).await.games, 1, "player {player}");
    }
}

/// With a database for each organization, laravel-game-server's tables are in the central one: a
/// match server registers, the hand-off allocates there, and the match's end comes back to the
/// organization's tickets.
#[cfg(feature = "organization")]
#[tokio::test]
async fn with_a_database_for_each_organization_the_match_is_central_and_its_end_comes_back() {
    use laravel_organization::{
        DatabasePerOrganization, Organization, OrganizationServiceProvider,
    };

    let cluster = cluster_with(1, |url, _| {
        common::bare(url)
            .with_env("ORGANIZATION_PROJECTS", "false")
            .with_providers(|providers| {
                providers.add(OrganizationServiceProvider::<User>::new().isolation(
                    DatabasePerOrganization::new().migrations(laravel_matchmaking::migrations()),
                ));
                providers.add(fleets());
                providers.add(queues(90));
            })
    })
    .await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let acme = cluster
        .app()
        .scope(async || {
            db::table("organizations").delete().await.unwrap();
            laravel::model::create!(Organization {
                name: "Acme",
                owner_id: 1
            })
            .await
            .unwrap()
        })
        .await;
    // laravel-game-server 0.1.1 keeps its tables central by itself: a fleet key issued inside the
    // organization, and a real match server registering over HTTP, need no `central(..)`.
    let key = cluster
        .within(0, &acme, async || {
            FleetKey::issue("eu-slow").await.unwrap().plain_text
        })
        .await;
    let url = serve(&cluster).await;
    let server = MatchServer::register(
        Registration::new(&url, key)
            .address("203.0.113.7")
            .port("game", 7777),
    )
    .await
    .unwrap();
    server.ready().await.unwrap();
    let join = async |player: u64| {
        cluster
            .within(0, &acme, async || {
                Matchmaking::queue("duel")
                    .join(&user(player))
                    .await
                    .unwrap()
            })
            .await
    };
    let (alice, _bob) = (join(1).await, join(2).await);
    cluster.app().scope(testing::run_matcher).await;
    let assigned = cluster
        .within(0, &acme, async || {
            let ticket = Ticket::find(alice.id).await.unwrap().unwrap();
            ticket.matchup().await.unwrap().unwrap()
        })
        .await;
    assert_eq!(assigned.status, MatchupStatus::Assigned);
    assert_eq!(assigned.connection.unwrap()["server_id"], server.id());

    cluster.travel_to("2026-12-20T09:01:01Z");
    cluster.app().scope(game_servers::sweep).await;
    let back = cluster
        .within(0, &acme, async || {
            Ticket::find(alice.id).await.unwrap().unwrap()
        })
        .await;
    assert_eq!(
        (back.status, back.reason),
        (TicketStatus::Searching, Some(TicketReason::HandOffFailed))
    );

    // Back on the list of the organizations with work, so the next run plays them again.
    cluster
        .within(0, &acme, async || {
            game_servers::ready_server("eu-slow").await
        })
        .await;
    cluster.app().scope(testing::run_matcher).await;
    let again = cluster
        .within(0, &acme, async || {
            Ticket::find(alice.id).await.unwrap().unwrap()
        })
        .await;
    assert_eq!(again.status, TicketStatus::Assigned);
}

#[tokio::test]
async fn a_match_the_app_allocated_with_a_matchups_id_isnt_the_matchups_unless_it_is_the_same() {
    let cluster = cluster(1, 300).await;
    for player in 1..=8 {
        cluster
            .on(0, async || {
                Matchmaking::queue("ranked-2v2")
                    .join(&user(player))
                    .await
                    .unwrap()
            })
            .await;
    }
    // No server yet: both matchups wait for theirs.
    run(&cluster).await;
    let matchups = cluster
        .on(0, async || unscoped(Matchup::query().get()).await.unwrap())
        .await;
    assert_eq!(matchups.len(), 2);
    cluster
        .on(0, async || {
            game_servers::ready_server("eu-ranked").capacity(2).await
        })
        .await;
    // The app's own allocations with each matchup's id as the key, which its players see: the same
    // players on other teams with the matchup's session, and the same teams with another session.
    for (matchup, swapped) in matchups.iter().zip([true, false]) {
        let (red, blue) = (&matchup.teams[0].players, &matchup.teams[1].players);
        let (one, two, session) = if swapped {
            (
                vec![&red[0], &blue[0]],
                vec![&red[1], &blue[1]],
                matchup.properties.clone(),
            )
        } else {
            (
                red.iter().collect(),
                blue.iter().collect(),
                json!({ "map": "theirs" }),
            )
        };
        let key = matchup.id.to_string();
        cluster
            .on(0, async || {
                GameServers::allocate("eu")
                    .fleet("eu-ranked")
                    .allocation_key(key)
                    .team("1", one)
                    .team("2", two)
                    .session(session)
                    .await
                    .unwrap()
            })
            .await;
    }
    run(&cluster).await;
    for matchup in &matchups {
        let id = matchup.id;
        let after = cluster
            .on(0, async move || {
                unscoped(Matchup::query().find(id)).await.unwrap().unwrap()
            })
            .await;
        assert_eq!(
            (after.status, &after.connection),
            (MatchupStatus::Found, &None)
        );
        let error = after.last_error.unwrap_or_default();
        assert!(error.contains("other teams or another session"), "{error}");
    }
}
