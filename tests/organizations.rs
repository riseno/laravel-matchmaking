//! The `organization` feature: each laravel-organization organization has its own tickets,
//! matchups, ratings, leases and channels, in the shared database or in a database of its own;
//! every call outside one fails closed; requests name theirs; and the matcher runs each one as
//! itself, on several app servers at once.

#![cfg(feature = "organization")]

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use common::{
    Busy, Cluster, ORGANIZATION, Seats, User, bare, cluster_of, cluster_with, error, organization,
    queues, settings, signing_in, unscoped, user,
};
use laravel::broadcast::{self, Channels};
use laravel::db::{self, col, values};
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_matchmaking::prelude::*;
use laravel_matchmaking::testing;
use laravel_organization::{
    DatabasePerOrganization, IdentifyOrganization, Organization, OrganizationServiceProvider,
};
use serde_json::json;

/// `player`'s duel ticket, as `organization`.
async fn duel(cluster: &Cluster, organization: &Organization, player: u64) -> Ticket {
    cluster
        .within(0, organization, async || {
            Matchmaking::queue("duel")
                .join(&user(player))
                .await
                .unwrap()
        })
        .await
}

/// The ticket `ticket` as `organization` finds it.
async fn find(cluster: &Cluster, organization: &Organization, ticket: &Ticket) -> Option<Ticket> {
    let id = ticket.id;
    cluster
        .within(0, organization, async move || {
            Ticket::find(id).await.unwrap()
        })
        .await
}

#[tokio::test]
async fn every_call_outside_an_organization_fails_closed() {
    let cluster = cluster_with(1, |url, _| {
        signing_in(settings(url)).with_providers(|providers| {
            providers.add(queues().routes::<User>());
        })
    })
    .await;
    let ticket = cluster
        .on(0, async || {
            Matchmaking::queue("duel").join(&user(1)).await.unwrap()
        })
        .await;
    let refused = cluster
        .app()
        .scope(async || {
            let (alice, bob) = (user(1), user(2));
            vec![
                Matchmaking::queue("duel").join(&bob).await.map(drop),
                Matchmaking::queue("duel").ticket_of(&alice).await.map(drop),
                Ticket::find(ticket.id).await.map(drop),
                ticket.cancel().await.map(drop),
                ticket.matchup().await.map(drop),
                Ratings::of(&alice, "duel").await.map(drop),
                Ratings::record("duel", "match-1")
                    .place(&alice, 1)
                    .place(&bob, 2)
                    .await
                    .map(drop),
            ]
        })
        .await;
    for result in refused {
        let refused = result.expect_err("no organization is current");
        assert!(matches!(error(&refused), Error::Config { .. }), "{refused}");
        assert!(
            refused.to_string().contains("no organization current"),
            "{refused}"
        );
    }

    // The ticket route behind no organization middleware shows nothing.
    cluster
        .app()
        .get(format!("/matchmaking/tickets/{}", ticket.id))
        .acting_as(&user(1))
        .header("accept", "application/json")
        .await
        .assert_status(500);
    let kept = find(&cluster, &organization(ORGANIZATION, "Tests"), &ticket).await;
    assert_eq!(kept.unwrap().status, TicketStatus::Searching);
}

#[tokio::test]
async fn an_assertion_checks_the_organization_it_names_from_outside_it() {
    let cluster = cluster_of(1, queues()).await;
    let (tests, acme) = (
        organization(ORGANIZATION, "Tests"),
        cluster.organization(7, "Acme").await,
    );
    duel(&cluster, &acme, 1).await;
    // From no organization at all, and from another one.
    cluster
        .app()
        .scope(async || {
            testing::assert_queued(&user(1), "duel")
                .in_organization(&acme)
                .await;
            testing::assert_not_queued(&user(1), "duel")
                .in_organization(&tests)
                .await;
        })
        .await;
    cluster
        .on(0, async || {
            testing::assert_queued(&user(1), "duel")
                .in_organization(&acme)
                .await;
            testing::assert_not_queued(&user(1), "duel").await;
        })
        .await;

    // A failure still names the test's own line.
    let app = cluster.app().clone();
    let panic = tokio::spawn(async move {
        app.scope(async || {
            testing::assert_matched(&user(1), "duel")
                .in_organization(&acme)
                .await;
        })
        .await;
    })
    .await
    .expect_err("acme's ticket is searching")
    .into_panic();
    let panic = panic.downcast_ref::<String>().unwrap();
    assert!(panic.starts_with("tests/organizations.rs:"), "{panic}");
    assert!(
        panic.contains("player \"1\" isn't in a matchup in queue \"duel\""),
        "{panic}"
    );
}

/// Places every matchup with [`Seats`], noting each call.
#[derive(Clone, Default)]
struct Noted(Arc<Mutex<Vec<Call>>>);

/// The organization current at a call, and the matchup's.
type Call = (Option<i64>, i64);

impl HandOff for Noted {
    async fn hand_off(&self, matchup: &Matchup) -> laravel::Result<Assignment> {
        let current = Organization::current().map(|organization| organization.id);
        self.0
            .lock()
            .unwrap()
            .push((current, matchup.organization_id));
        Seats.hand_off(matchup).await
    }
}

#[tokio::test]
async fn two_organizations_never_share_tickets_matchups_ratings_or_channels() {
    let noted = Noted::default();
    let cluster = cluster_of(
        2,
        MatchmakingServiceProvider::new()
            .queue(Queue::define("duel").teams(2, 1).hand_off(noted.clone()))
            .broadcast(),
    )
    .await;
    let tests = organization(ORGANIZATION, "Tests");
    let acme = cluster.organization(7, "Acme").await;
    // Player 1 queues in both, and the two organizations' tickets take turns: a matcher across
    // them would pair each with the other's.
    let mut tickets = Vec::new();
    for (second, (organization, player)) in [(&tests, 1), (&acme, 1), (&tests, 2), (&acme, 3)]
        .into_iter()
        .enumerate()
    {
        cluster.travel_to(&format!("2026-12-20T09:00:0{second}Z"));
        tickets.push(duel(&cluster, organization, player).await);
    }

    // Each sees its own alone.
    assert!(find(&cluster, &acme, &tickets[0]).await.is_none());
    let (none, refused) = cluster
        .within(1, &acme, async || {
            (
                Matchmaking::queue("duel")
                    .ticket_of(&user(2))
                    .await
                    .unwrap(),
                tickets[0].cancel().await.unwrap_err(),
            )
        })
        .await;
    assert!(none.is_none());
    assert!(refused.is_unknown_ticket(), "{refused}");
    // The app's own query of the crate's models names its organization, or the guard refuses it.
    let unscoped_reads = cluster
        .within(0, &acme, async || {
            (
                Matchup::query().get().await.map(drop),
                PlayerRating::query().get().await.map(drop),
                Matchup::query()
                    .filter(Matchup::organization_id.eq(7))
                    .get()
                    .await
                    .map(drop),
            )
        })
        .await;
    assert!(unscoped_reads.0.is_err() && unscoped_reads.1.is_err());
    unscoped_reads.2.unwrap();

    // The matcher, as the console runs it with no organization current, runs each as itself.
    let fake = cluster.app().scope(async || broadcast::fake()).await;
    cluster
        .app()
        .command("matchmaking:match")
        .await
        .assert_successful();
    let mut noted = noted.0.lock().unwrap().clone();
    noted.sort_unstable();
    assert_eq!(noted, [(Some(7), 7), (Some(ORGANIZATION), ORGANIZATION)]);
    let mut matchups: Vec<(i64, Vec<String>)> = cluster
        .on(0, async || unscoped(Matchup::query().get()).await.unwrap())
        .await
        .into_iter()
        .map(|matchup| (matchup.organization_id, matchup.players.0))
        .collect();
    matchups.sort_unstable();
    assert_eq!(
        matchups,
        [
            (7, vec!["1".to_owned(), "3".to_owned()]),
            (ORGANIZATION, vec!["1".to_owned(), "2".to_owned()]),
        ]
    );
    let mut channels: Vec<String> = fake
        .broadcast_named("TicketUpdated")
        .into_iter()
        .flat_map(|sent| sent.channels)
        .collect();
    channels.sort_unstable();
    channels.dedup();
    assert_eq!(
        channels,
        [
            "private-matchmaking.7.1",
            "private-matchmaking.7.3",
            "private-matchmaking.99.1",
            "private-matchmaking.99.2",
        ]
    );

    // One result key in each, each recorded in its own ratings.
    let record = |winner: u64, loser: u64| async move {
        let recorded = Ratings::record("duel", "match-1")
            .place(&user(winner), 1)
            .place(&user(loser), 2)
            .await
            .unwrap();
        recorded.applied
    };
    assert!(cluster.within(0, &tests, async || record(1, 2).await).await);
    assert!(cluster.within(1, &acme, async || record(3, 1).await).await);
    let of = async |organization: &Organization| {
        cluster
            .within(0, organization, async || {
                Ratings::of(&user(1), "duel").await.unwrap()
            })
            .await
    };
    let (ours, theirs) = (of(&tests).await, of(&acme).await);
    assert_eq!((ours.organization_id, ours.games), (ORGANIZATION, 1));
    assert_eq!((theirs.organization_id, theirs.games), (7, 1));
    assert!(ours.rating > 1500.0 && theirs.rating < 1500.0);
}

#[tokio::test]
async fn the_matcher_skips_suspended_and_trashed_organizations() {
    let cluster = cluster_of(1, queues()).await;
    let suspended = cluster.organization(7, "Acme").await;
    let trashed = cluster.organization(8, "Globex").await;
    let mut tickets = Vec::new();
    for organization in [&suspended, &trashed] {
        tickets.push(duel(&cluster, organization, 1).await);
        duel(&cluster, organization, 2).await;
    }
    cluster
        .app()
        .scope(async || {
            let now = laravel::now().timestamp();
            let organizations = || db::table("organizations");
            organizations()
                .filter(col("id").eq(7))
                .update(values! { suspended_at: now })
                .await
                .unwrap();
            organizations()
                .filter(col("id").eq(8))
                .update(values! { deleted_at: now })
                .await
                .unwrap();
        })
        .await;
    cluster
        .app()
        .command("matchmaking:match")
        .await
        .assert_successful();
    for (organization, ticket) in [&suspended, &trashed].into_iter().zip(&tickets) {
        let ticket = find(&cluster, organization, ticket).await.unwrap();
        assert_eq!(
            ticket.status,
            TicketStatus::Searching,
            "{}",
            organization.name
        );
    }
}

/// One app whose ticket route and channels are behind laravel-organization's
/// `IdentifyOrganization::guests()`, which names the organization by the `X-Organization` header,
/// with Reverb's credentials to sign subscriptions.
async fn identified() -> Cluster {
    cluster_with(1, |url, _| {
        signing_in(settings(url).with_envs([
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "matchmaking"),
            ("REVERB_APP_KEY", "key"),
            ("REVERB_APP_SECRET", "not-a-secret"),
        ]))
        .with_providers(|providers| {
            providers.add(
                queues()
                    .routes::<User>()
                    .middleware(IdentifyOrganization::guests()),
            );
        })
        .with_routing(|routing, _| {
            routing.web(|routes| {
                let mut channels = Channels::default();
                Matchmaking::channels::<User>(&mut channels);
                routes
                    .post("/broadcasting/auth", channels)
                    .middleware(IdentifyOrganization::guests());
            });
        })
    })
    .await
}

#[tokio::test]
async fn a_request_sees_the_ticket_and_the_channel_of_the_organization_it_names_alone() {
    let cluster = identified().await;
    let tests = organization(ORGANIZATION, "Tests");
    let acme = cluster.organization(7, "Acme").await;
    let ours = duel(&cluster, &tests, 1).await;
    let theirs = duel(&cluster, &acme, 1).await;

    let show = |ticket: &Ticket, header: Option<&str>| {
        let request = cluster
            .app()
            .get(format!("/matchmaking/tickets/{}", ticket.id))
            .acting_as(&user(1))
            .header("accept", "application/json");
        match header {
            Some(slug) => request.header("x-organization", slug),
            None => request,
        }
    };
    show(&ours, Some("tests"))
        .await
        .assert_ok()
        .assert_json_path("data.id", ours.id.to_string());
    show(&theirs, Some("acme"))
        .await
        .assert_ok()
        .assert_json_path("data.id", theirs.id.to_string());
    show(&theirs, Some("tests"))
        .await
        .assert_not_found()
        .assert_json_path("error", "unknown_ticket");
    show(&ours, None).await.assert_not_found();

    let subscribe = |channel: &str, slug: &str, player: u64| {
        cluster
            .app()
            .post("/broadcasting/auth")
            .header("x-organization", slug)
            .acting_as(&user(player))
            .json(json!({ "socket_id": "1234.5678", "channel_name": channel }))
    };
    subscribe("private-matchmaking.7.1", "acme", 1)
        .await
        .assert_ok();
    subscribe("private-matchmaking.99.1", "tests", 1)
        .await
        .assert_ok();
    subscribe("private-matchmaking.7.1", "tests", 1)
        .await
        .assert_forbidden();
    subscribe("private-matchmaking.99.1", "acme", 1)
        .await
        .assert_forbidden();
    subscribe("private-matchmaking.7.2", "acme", 1)
        .await
        .assert_forbidden();
}

/// Instances whose organizations each have a database of their own, with the crate's tables.
async fn databases(n: usize) -> Cluster {
    databases_of(n, |_| queues()).await
}

/// [`databases`], with instance `i`'s matchmaking `provider(i)`.
async fn databases_of(n: usize, provider: impl Fn(usize) -> MatchmakingServiceProvider) -> Cluster {
    let cluster = cluster_with(n, |url, i| {
        let provider = provider(i);
        bare(url)
            .with_env("ORGANIZATION_PROJECTS", "false")
            .with_providers(move |providers| {
                providers.add(OrganizationServiceProvider::<User>::new().isolation(
                    DatabasePerOrganization::new().migrations(laravel_matchmaking::migrations()),
                ));
                providers.add(provider);
            })
    })
    .await;
    // The tests' organization, written without a database of its own.
    cluster
        .app()
        .scope(async || {
            db::table("organizations")
                .filter(col("id").eq(ORGANIZATION))
                .delete()
                .await
                .unwrap();
        })
        .await;
    cluster
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_organization_with_a_database_of_its_own_keeps_its_queues_there() {
    let cluster = databases(2).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let mut organizations = Vec::new();
    for name in ["Acme", "Globex"] {
        let made = cluster
            .app()
            .scope(async || {
                create!(Organization {
                    name: name,
                    owner_id: 1
                })
                .await
                .unwrap()
            })
            .await;
        duel(&cluster, &made, 1).await;
        duel(&cluster, &made, 2).await;
        organizations.push(made);
    }
    let central = async || {
        cluster
            .app()
            .scope(async || {
                unscoped(db::table("matchmaking_tickets").count())
                    .await
                    .unwrap()
            })
            .await
    };
    assert_eq!(central().await, 0, "none in the central database");

    // Both servers run the matcher at once, three times each, with no organization current.
    let runs: Vec<_> = (0..6)
        .map(|i| {
            let app = cluster.apps[i % 2].clone();
            tokio::spawn(async move { app.scope(testing::run_matcher).await })
        })
        .collect();
    for run in runs {
        run.await.unwrap();
    }
    for organization in &organizations {
        let (matchups, statuses) = cluster
            .within(1, organization, async || {
                let matchups = Matchup::query().get().await.unwrap();
                let statuses: Vec<TicketStatus> = db::table("matchmaking_tickets")
                    .pluck("status")
                    .await
                    .unwrap();
                (matchups, statuses)
            })
            .await;
        assert_eq!(matchups.len(), 1, "{}", organization.name);
        assert_eq!(matchups[0].organization_id, organization.id);
        assert_eq!(*matchups[0].players, ["1", "2"]);
        assert_eq!(statuses, [TicketStatus::Matched; 2]);
    }

    // Ratings in each's own, and the prune goes through every organization's database.
    let (acme, globex) = (&organizations[0], &organizations[1]);
    cluster
        .within(0, acme, async || {
            Ratings::record("duel", "match-1")
                .place(&user(1), 1)
                .place(&user(2), 2)
                .await
                .unwrap()
        })
        .await;
    let games = async |organization: &Organization| {
        cluster
            .within(1, organization, async || {
                Ratings::of(&user(1), "duel").await.unwrap().games
            })
            .await
    };
    assert_eq!((games(acme).await, games(globex).await), (1, 0));
    cluster.travel_to("2027-01-20T09:00:00Z");
    cluster
        .app()
        .command("matchmaking:prune")
        .await
        .assert_successful();
    for organization in &organizations {
        let left = cluster
            .within(0, organization, async || {
                db::table("matchmaking_tickets").count().await.unwrap()
            })
            .await;
        assert_eq!(left, 0, "{}", organization.name);
    }
}

/// A new organization `name`, made as a sign-up makes one, with its database.
async fn made(cluster: &Cluster, name: &str) -> Organization {
    cluster
        .app()
        .scope(async || {
            create!(Organization {
                name: name,
                owner_id: 1
            })
            .await
            .unwrap()
        })
        .await
}

/// The organizations' databases every query on the first instance reaches from now on.
async fn reached(cluster: &Cluster) -> Arc<Mutex<BTreeSet<String>>> {
    let reached = Arc::new(Mutex::new(BTreeSet::new()));
    let noted = reached.clone();
    cluster
        .app()
        .scope(async move || {
            db::listen(move |query| {
                if query.connection.starts_with("organization_") {
                    noted.lock().unwrap().insert(query.connection.clone());
                }
            });
        })
        .await;
    reached
}

#[tokio::test]
async fn with_a_database_for_each_organization_the_matcher_reaches_only_those_with_work() {
    let cluster = databases(1).await;
    let mut organizations = Vec::new();
    for name in ["Acme", "Globex", "Initech", "Umbrella"] {
        organizations.push(made(&cluster, name).await);
    }
    let (acme, globex) = (&organizations[0], &organizations[1]);
    duel(&cluster, acme, 1).await;
    duel(&cluster, acme, 2).await;
    let reached = reached(&cluster).await;
    let run = async || {
        reached.lock().unwrap().clear();
        cluster.app().scope(testing::run_matcher).await;
        reached.lock().unwrap().clone()
    };
    let database =
        |organization: &Organization| BTreeSet::from([format!("organization_{}", organization.id)]);
    assert_eq!(run().await, database(acme));
    // Its duel matched for good, Acme has nothing left to do, so no run reaches it again.
    assert_eq!(run().await, BTreeSet::new());
    let ticket = duel(&cluster, globex, 1).await;
    assert_eq!(run().await, database(globex));
    assert_eq!(run().await, database(globex), "its ticket still waits");
    let found = find(&cluster, globex, &ticket).await.unwrap();
    assert_eq!(found.status, TicketStatus::Searching);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn joins_racing_runs_on_several_servers_leave_no_ticket_off_the_list() {
    let cluster = databases(2).await;
    let acme = made(&cluster, "Acme").await;
    let mut player = 0;
    for _ in 0..3 {
        let tasks: Vec<_> = (0..24)
            .map(|i| {
                let (app, acme) = (cluster.apps[i % 2].clone(), acme.clone());
                // Two in three are joins of new players, the rest runs of the matcher.
                let join = (i % 3 != 2).then(|| {
                    player += 1;
                    player
                });
                tokio::spawn(async move {
                    app.scope(async || match join {
                        Some(player) => {
                            common::within(&acme, async || {
                                Matchmaking::queue("duel")
                                    .join(&user(player))
                                    .await
                                    .unwrap();
                            })
                            .await;
                        }
                        None => testing::run_matcher().await,
                    })
                    .await;
                })
            })
            .collect();
        for task in tasks {
            task.await.unwrap();
        }
    }
    // Every join's ticket is on the list, so a run reaches it: none is left searching.
    cluster.app().scope(testing::run_matcher).await;
    let searching = cluster
        .within(0, &acme, async || {
            db::table("matchmaking_tickets")
                .filter(col("status").eq(TicketStatus::Searching))
                .count()
                .await
                .unwrap()
        })
        .await;
    assert_eq!((player, searching), (48, 0));
}

#[tokio::test]
async fn the_matcher_and_the_prune_go_on_past_an_organization_whose_database_fails() {
    let cluster = databases(1).await;
    // On the list, with a database that has none of the crate's tables, as one that broke since.
    cluster.organization(5, "Broken").await;
    cluster
        .app()
        .scope(async || {
            db::table("matchmaking_organizations")
                .insert(values! { organization_id: 5, noted: laravel::str::ulid() })
                .await
                .unwrap();
        })
        .await;
    let good = made(&cluster, "Good").await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let ticket = duel(&cluster, &good, 1).await;
    cluster.travel_to("2026-12-20T10:00:00Z");
    let ran = cluster.app().command("matchmaking:match").await;
    ran.assert_failed();
    assert!(
        ran.error_output().contains("organization 5 failed"),
        "{}",
        ran.error_output()
    );
    let expired = find(&cluster, &good, &ticket).await.unwrap();
    assert_eq!(expired.status, TicketStatus::Expired);

    cluster.travel_to("2026-12-29T10:00:00Z");
    let pruned = cluster.app().command("matchmaking:prune").await;
    pruned.assert_failed();
    assert!(
        pruned.error_output().contains("organization 5 failed"),
        "{}",
        pruned.error_output()
    );
    let left = cluster
        .within(0, &good, async || {
            db::table("matchmaking_tickets").count().await.unwrap()
        })
        .await;
    assert_eq!(left, 0, "the organization after it was pruned");
}

#[tokio::test]
async fn a_matchup_a_deploy_orphaned_goes_back_on_the_list_with_its_tickets() {
    // Instance 0's duel has a hand-off that never finds a server, instance 1's none, as two deploys.
    let cluster = databases_of(2, |i| {
        let duel = Queue::define("duel")
            .teams(2, 1)
            .ticket_ttl(60.seconds())
            .hand_off_timeout(10.seconds());
        MatchmakingServiceProvider::new().queue(if i == 0 { duel.hand_off(Busy) } else { duel })
    })
    .await;
    let acme = made(&cluster, "Acme").await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let alice = duel(&cluster, &acme, 1).await;
    duel(&cluster, &acme, 2).await;
    cluster.app().scope(testing::run_matcher).await;
    // The new deploy runs: a matched ticket is no work without a hand-off, so Acme comes off the
    // list.
    cluster.apps[1].scope(testing::run_matcher).await;
    // Alice's join fails the orphaned matchup and sends both tickets back to searching, so Acme
    // goes back on the list and the next run matches them.
    let refused = cluster
        .within(1, &acme, async || {
            Matchmaking::queue("duel").join(&user(1)).await.unwrap_err()
        })
        .await;
    assert!(refused.is_already_queued(), "{refused}");
    cluster.apps[1].scope(testing::run_matcher).await;
    let alice = cluster
        .within(1, &acme, async || {
            Ticket::find(alice.id).await.unwrap().unwrap()
        })
        .await;
    assert_eq!(alice.status, TicketStatus::Matched);
}
