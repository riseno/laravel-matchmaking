//! The hand-off: assignments with each player's seat kept encrypted, errors retried until the
//! queue's hand-off timeout, the tickets going back to the front or expiring with
//! `hand_off_failed`, and the outbox sending `MatchFound` again to a listener that failed.

mod common;

use std::fmt::{self, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Cluster, application, cluster_of, cluster_with, queues, user};
use laravel::db::{self, col};
use laravel::event::Event;
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use laravel_matchmaking::prelude::*;
use laravel_matchmaking::testing;
use serde_json::json;

/// Every player plays at one address, each with a token of their own.
struct Seats;

impl HandOff for Seats {
    async fn hand_off(&self, matchup: &Matchup) -> laravel::Result<Assignment> {
        let mut assignment = Assignment::new(json!({ "address": "203.0.113.7" }));
        for player in matchup.players.iter() {
            assignment = assignment.seat(player, json!({ "token": format!("secret-{player}") }));
        }
        Ok(assignment)
    }
}

/// No server is ever free.
struct Busy;

impl HandOff for Busy {
    async fn hand_off(&self, _: &Matchup) -> laravel::Result<Assignment> {
        Err(laravel::Error::msg("no server is ready in eu"))
    }
}

/// No server is free the first time it's asked; then [`Seats`].
struct BusyOnce(AtomicUsize);

impl HandOff for BusyOnce {
    async fn hand_off(&self, matchup: &Matchup) -> laravel::Result<Assignment> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            return Busy.hand_off(matchup).await;
        }
        Seats.hand_off(matchup).await
    }
}

/// Gives a seat to a player who isn't in the matchup.
struct Stranger;

impl HandOff for Stranger {
    async fn hand_off(&self, _: &Matchup) -> laravel::Result<Assignment> {
        Ok(Assignment::new(json!({})).seat("99", json!({ "token": "secret-99" })))
    }
}

/// Never answers.
struct Hangs;

impl HandOff for Hangs {
    async fn hand_off(&self, _: &Matchup) -> laravel::Result<Assignment> {
        std::future::pending().await
    }
}

/// Instances with a duel of a 60 s TTL and a 10 s hand-off timeout through `hand_off`.
async fn duels(hand_off: impl HandOff) -> Cluster {
    cluster_of(
        1,
        MatchmakingServiceProvider::new().queue(
            Queue::define("duel")
                .teams(2, 1)
                .ticket_ttl(60.seconds())
                .hand_off_timeout(10.seconds())
                .hand_off(hand_off),
        ),
    )
    .await
}

async fn duel(cluster: &Cluster, player: u64) -> Ticket {
    cluster
        .on(0, async || {
            Matchmaking::queue("duel")
                .join(&user(player))
                .await
                .unwrap()
        })
        .await
}

async fn find(cluster: &Cluster, ticket: &Ticket) -> Ticket {
    let id = ticket.id;
    cluster
        .on(0, async move || Ticket::find(id).await.unwrap().unwrap())
        .await
}

/// The matchup `ticket` is or was in, read again.
async fn matchup_of(cluster: &Cluster, ticket: &Ticket) -> Matchup {
    let ticket = find(cluster, ticket).await;
    cluster
        .on(0, async || ticket.matchup().await.unwrap().unwrap())
        .await
}

async fn matchups(cluster: &Cluster) -> Vec<Matchup> {
    cluster
        .on(0, async || {
            Matchup::query()
                .order_by(Matchup::found_at.asc())
                .order_by(Matchup::id.asc())
                .get()
                .await
                .unwrap()
        })
        .await
}

async fn run(cluster: &Cluster) {
    cluster.on(0, async || testing::run_matcher().await).await;
}

#[tokio::test]
async fn a_hand_off_assigns_the_matchup_and_keeps_each_players_seat_encrypted() {
    let cluster = duels(Seats).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let events = cluster.fakes().await;
    let (alice, bob) = (duel(&cluster, 1).await, duel(&cluster, 2).await);
    run(&cluster).await;

    let alice = find(&cluster, &alice).await;
    let at: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    assert_eq!(
        (alice.status, alice.ended_at),
        (TicketStatus::Assigned, Some(at))
    );
    assert_eq!(find(&cluster, &bob).await.status, TicketStatus::Assigned);
    let matchup = matchup_of(&cluster, &alice).await;
    assert_eq!(matchup.status, MatchupStatus::Assigned);
    assert_eq!(
        matchup.connection,
        Some(json!({ "address": "203.0.113.7" }))
    );
    assert_eq!(matchup.seat("1"), Some(&json!({ "token": "secret-1" })));
    assert_eq!(matchup.seat("2"), Some(&json!({ "token": "secret-2" })));
    assert_eq!(matchup.seat("3"), None);
    assert_eq!(
        (matchup.hand_off_attempts, matchup.assigned_at),
        (1, Some(at))
    );
    assert_eq!(matchup.hand_off_until, Some(at + 10.seconds()));
    let id = matchup.id;
    let stored: String = cluster
        .on(0, async || {
            db::table("matchmaking_matchups")
                .filter(col("id").eq(id))
                .value("seats")
                .await
                .unwrap()
                .unwrap()
        })
        .await;
    assert!(!stored.contains("secret"), "encrypted: {stored}");
    let json = serde_json::to_string(&matchup).unwrap();
    assert!(!json.contains("secret"), "never serialized: {json}");

    events[0].assert_dispatched_times::<MatchFound>(1);
    events[0].assert_dispatched_times::<MatchAssigned>(1);
    let assigned = &events[0].dispatched::<MatchAssigned>()[0];
    assert_eq!(assigned.matchup.status, MatchupStatus::Assigned);
    assert_eq!(
        assigned.matchup.seat("2"),
        Some(&json!({ "token": "secret-2" })),
        "the listener reads each seat"
    );
    duel(&cluster, 1).await;
}

#[tokio::test]
async fn a_seat_for_a_player_not_in_the_matchup_is_refused() {
    let cluster = duels(Stranger).await;
    let alice = duel(&cluster, 1).await;
    duel(&cluster, 2).await;
    run(&cluster).await;
    assert_eq!(find(&cluster, &alice).await.status, TicketStatus::Matched);
    let matchup = matchup_of(&cluster, &alice).await;
    assert_eq!(matchup.status, MatchupStatus::Found);
    assert_eq!(matchup.seat("99"), None);
    let error = matchup.last_error.unwrap();
    assert!(
        error.contains("seat to player \"99\", who isn't in matchup"),
        "{error}"
    );
}

#[tokio::test]
async fn a_hand_off_that_fails_is_called_again_on_the_next_run() {
    let cluster = duels(BusyOnce(AtomicUsize::new(0))).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let alice = duel(&cluster, 1).await;
    duel(&cluster, 2).await;
    run(&cluster).await;
    let matchup = matchup_of(&cluster, &alice).await;
    assert_eq!(
        (matchup.status, matchup.hand_off_attempts),
        (MatchupStatus::Found, 1)
    );
    assert_eq!(
        matchup.last_error.as_deref(),
        Some("no server is ready in eu")
    );
    assert_eq!(find(&cluster, &alice).await.status, TicketStatus::Matched);

    cluster.travel_to("2026-12-20T09:00:01Z");
    run(&cluster).await;
    let matchup = matchup_of(&cluster, &alice).await;
    assert_eq!(
        (matchup.status, matchup.hand_off_attempts),
        (MatchupStatus::Assigned, 2)
    );
    assert_eq!(find(&cluster, &alice).await.status, TicketStatus::Assigned);
}

#[tokio::test]
async fn a_hand_off_that_doesnt_answer_by_its_timeout_is_cut_off() {
    let cluster = cluster_of(
        1,
        MatchmakingServiceProvider::new().queue(
            Queue::define("duel")
                .teams(2, 1)
                .hand_off_timeout(1.seconds())
                .hand_off(Hangs),
        ),
    )
    .await;
    let alice = duel(&cluster, 1).await;
    duel(&cluster, 2).await;
    let started = std::time::Instant::now();
    run(&cluster).await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    let error = matchup_of(&cluster, &alice).await.last_error.unwrap();
    assert!(error.contains("didn't finish within"), "{error}");
}

#[tokio::test]
async fn a_hand_off_failing_past_its_timeout_sends_the_tickets_back_to_the_front() {
    let cluster = duels(Busy).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let (alice, bob) = (duel(&cluster, 1).await, duel(&cluster, 2).await);
    run(&cluster).await;
    cluster.travel_to("2026-12-20T09:00:05Z");
    let carol = duel(&cluster, 3).await;
    run(&cluster).await;
    cluster.travel_to("2026-12-20T09:00:09Z");
    run(&cluster).await;
    let first = matchup_of(&cluster, &alice).await;
    assert_eq!(first.status, MatchupStatus::Found, "9 s of 10");
    assert!(first.hand_off_attempts >= 3, "{}", first.hand_off_attempts);

    cluster.travel_to("2026-12-20T09:00:10Z");
    run(&cluster).await;
    let all = matchups(&cluster).await;
    assert_eq!(all[0].id, first.id);
    assert_eq!(all[0].status, MatchupStatus::Failed);
    assert_eq!(all.len(), 2, "matched again at once");
    assert_eq!(
        *all[1].tickets,
        [alice.id, bob.id],
        "at the front, ahead of a ticket that waited less"
    );
    let again = find(&cluster, &alice).await;
    assert_eq!(again.reason, Some(TicketReason::HandOffFailed));
    assert_eq!(again.matchup_id, Some(all[1].id));
    assert_eq!(
        (again.created_at, again.expires_at),
        (alice.created_at, alice.expires_at),
        "keeping its wait and its TTL"
    );
    assert_eq!(find(&cluster, &carol).await.status, TicketStatus::Searching);
}

#[tokio::test]
async fn tickets_whose_hand_off_fails_until_their_ttl_expire_with_hand_off_failed() {
    let cluster = duels(Busy).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let alice = duel(&cluster, 1).await;
    cluster.travel_to("2026-12-20T09:00:55Z");
    let bob = duel(&cluster, 2).await;
    run(&cluster).await;
    // Alice's TTL runs out 5 s into the matchup's 10 s hand-off timeout.
    cluster.travel_to("2026-12-20T09:01:00Z");
    run(&cluster).await;

    let (alice, bob) = (find(&cluster, &alice).await, find(&cluster, &bob).await);
    assert_eq!(
        (alice.status, alice.reason),
        (TicketStatus::Expired, Some(TicketReason::HandOffFailed))
    );
    assert_eq!(
        alice.reason.unwrap().message(),
        "No game server was free in time."
    );
    assert_eq!(
        (bob.status, bob.reason, bob.matchup_id),
        (
            TicketStatus::Searching,
            Some(TicketReason::HandOffFailed),
            None
        ),
        "back to searching, with its own TTL left"
    );
    assert_eq!(matchups(&cluster).await[0].status, MatchupStatus::Failed);
    duel(&cluster, 1).await;

    // Bob's own TTL: still searching when it runs out, so the reason stays.
    cluster.travel_to("2026-12-20T09:01:55Z");
    run(&cluster).await;
    let bob = find(&cluster, &bob).await;
    assert_eq!(
        (bob.status, bob.reason),
        (TicketStatus::Expired, Some(TicketReason::HandOffFailed))
    );
}

/// The crate's log lines on this thread: each one's level and its message and fields.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<(tracing::Level, String)>>>);

impl Logs {
    fn at(&self, level: tracing::Level) -> Vec<String> {
        let lines = self.0.lock().unwrap();
        lines
            .iter()
            .filter(|(at, _)| *at == level)
            .map(|(_, line)| line.clone())
            .collect()
    }
}

impl tracing::Subscriber for Logs {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        struct Line(String);
        impl tracing::field::Visit for Line {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
                let _ = write!(self.0, " {}={value:?}", field.name());
            }
        }
        if event.metadata().target().starts_with("laravel_matchmaking") {
            let mut line = Line(String::new());
            event.record(&mut line);
            self.0
                .lock()
                .unwrap()
                .push((*event.metadata().level(), line.0));
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn a_routine_hand_off_failure_is_logged_below_error_and_no_log_has_a_seat() {
    let logs = Logs::default();
    let _logging = tracing::subscriber::set_default(logs.clone());
    // A second dispatcher, so tracing asks every dispatcher whether a log line is wanted: with one,
    // it asks the thread that logs it first, and the other tests' threads have none.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let cluster = duels(BusyOnce(AtomicUsize::new(0))).await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    duel(&cluster, 1).await;
    duel(&cluster, 2).await;
    run(&cluster).await;
    let retried = logs.at(tracing::Level::DEBUG);
    assert!(
        retried
            .iter()
            .any(|line| line.contains("no server is ready in eu")),
        "{retried:?}"
    );
    run(&cluster).await;
    assert_eq!(matchups(&cluster).await[0].status, MatchupStatus::Assigned);

    let failing = duels(Busy).await;
    failing.travel_to("2026-12-20T09:00:00Z");
    duel(&failing, 1).await;
    duel(&failing, 2).await;
    run(&failing).await;
    failing.travel_to("2026-12-20T09:00:10Z");
    run(&failing).await;
    let failed = logs.at(tracing::Level::WARN);
    assert_eq!(failed.len(), 1, "once, when it failed: {failed:?}");
    assert!(failed[0].contains("failed until its timeout"), "{failed:?}");
    assert_eq!(logs.at(tracing::Level::ERROR), Vec::<String>::new());
    let all = logs.0.lock().unwrap();
    assert!(
        all.iter().all(|(_, line)| !line.contains("secret")),
        "{all:?}"
    );
}

/// How many times [`fails_once`] was called.
static CALLS: AtomicUsize = AtomicUsize::new(0);

/// A `MatchFound` listener that fails the first time.
async fn fails_once(_: Event<MatchFound>) -> laravel::Result<()> {
    if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
        return Err(laravel::Error::msg("the lobby service is down"));
    }
    Ok(())
}

#[tokio::test]
async fn a_listener_that_fails_gets_its_event_again_a_minute_later() {
    let cluster = cluster_with(1, |url, _| {
        application(url)
            .with_providers(|providers| {
                providers.add(queues());
            })
            .with_events(|events, _| {
                events.listen(fails_once);
            })
    })
    .await;
    cluster.travel_to("2026-12-20T09:00:00Z");
    let alice = duel(&cluster, 1).await;
    duel(&cluster, 2).await;
    let failed = cluster.app().command("matchmaking:match").await;
    failed.assert_failed();
    assert!(
        failed.error_output().contains("the lobby service is down"),
        "{}",
        failed.error_output()
    );
    assert_eq!(find(&cluster, &alice).await.status, TicketStatus::Matched);
    let outbox = async || {
        let row: Vec<(i64, Option<Timestamp>, Option<String>)> = cluster
            .on(0, async || {
                db::table("matchmaking_outbox")
                    .select(("attempts", "published_at", "last_error"))
                    .get()
                    .await
                    .unwrap()
            })
            .await;
        row
    };
    let kept = outbox().await;
    assert_eq!((kept[0].0, kept[0].1), (1, None));
    assert!(
        kept[0]
            .2
            .as_deref()
            .unwrap()
            .contains("the lobby service is down")
    );

    cluster.travel_to("2026-12-20T09:00:59Z");
    run(&cluster).await;
    assert_eq!(CALLS.load(Ordering::SeqCst), 1, "held for a minute");
    cluster.travel_to("2026-12-20T09:01:00Z");
    cluster
        .app()
        .command("matchmaking:match")
        .await
        .assert_successful();
    assert_eq!(CALLS.load(Ordering::SeqCst), 2);
    let at: Timestamp = "2026-12-20T09:01:00Z".parse().unwrap();
    assert_eq!(outbox().await, [(2, Some(at), None)]);
    run(&cluster).await;
    assert_eq!(CALLS.load(Ordering::SeqCst), 2, "once published");
}
