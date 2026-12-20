//! Assertions on where a player's ticket is.

use std::future::Future;
use std::panic::Location;

use crate::integrations::organization::current_organization;
use crate::models::player::player_id;
use crate::models::ticket::TicketRow;
use crate::{Matchable, Matchmaking, Ticket, TicketStatus};

/// Asserts that `player` has a `searching` ticket in `queue`, in the current organization; it
/// panics saying where the test asked and what it found.
///
/// ```no_run
/// # async fn example(user: impl laravel_matchmaking::Matchable) {
/// laravel_matchmaking::testing::assert_queued(&user, "ranked-2v2").await;
/// # }
/// ```
///
/// # Panics
///
/// When the player's latest ticket in the queue isn't `searching`, or there's none.
#[track_caller]
pub fn assert_queued<M: Matchable>(player: &M, queue: &str) -> impl Future<Output = ()> {
    let at = Location::caller();
    async move {
        let ticket = latest(player, queue, at).await;
        if ticket.as_ref().map(|ticket| ticket.status) != Some(TicketStatus::Searching) {
            panic!(
                "{at}: player {:?} isn't searching in queue {queue:?}: {}",
                player_id(player),
                found(ticket.as_ref()),
            );
        }
    }
}

/// Asserts that `player`'s latest ticket in `queue` is in a matchup (`matched` or `assigned`).
///
/// ```no_run
/// # async fn example(user: impl laravel_matchmaking::Matchable) {
/// laravel_matchmaking::testing::assert_matched(&user, "ranked-2v2").await;
/// # }
/// ```
///
/// # Panics
///
/// When it isn't, saying what it is.
#[track_caller]
pub fn assert_matched<M: Matchable>(player: &M, queue: &str) -> impl Future<Output = ()> {
    let at = Location::caller();
    async move {
        let ticket = latest(player, queue, at).await;
        let status = ticket.as_ref().map(|ticket| ticket.status);
        if !matches!(status, Some(TicketStatus::Matched | TicketStatus::Assigned)) {
            panic!(
                "{at}: player {:?} isn't in a matchup in queue {queue:?}: {}",
                player_id(player),
                found(ticket.as_ref()),
            );
        }
    }
}

/// Asserts that `player` has no open ticket in `queue`.
///
/// ```no_run
/// # async fn example(user: impl laravel_matchmaking::Matchable) {
/// laravel_matchmaking::testing::assert_not_queued(&user, "ranked-2v2").await;
/// # }
/// ```
///
/// # Panics
///
/// When they have one, naming it.
#[track_caller]
pub fn assert_not_queued<M: Matchable>(player: &M, queue: &str) -> impl Future<Output = ()> {
    let at = Location::caller();
    async move {
        let organization_id = current_organization("testing::assert_not_queued(..)")
            .unwrap_or_else(|error| panic!("{at}: {error}"));
        let open = TicketRow::query()
            .filter(
                TicketRow::organization_id.eq(organization_id)
                    & TicketRow::queue.eq(queue)
                    & TicketRow::player_id.eq(player_id(player))
                    & TicketRow::queued.eq(true),
            )
            .value(TicketRow::ticket_id)
            .await
            .unwrap_or_else(|error| panic!("{at}: {error}"));
        let Some(open) = open else {
            return;
        };
        let ticket = Ticket::find(open)
            .await
            .unwrap_or_else(|error| panic!("{at}: {error}"));
        panic!(
            "{at}: player {:?} is in queue {queue:?}: {}",
            player_id(player),
            found(ticket.as_ref()),
        );
    }
}

/// `player`'s latest ticket in `queue`, or a panic at `at` with the error.
async fn latest<M: Matchable>(player: &M, queue: &str, at: &Location<'_>) -> Option<Ticket> {
    Matchmaking::queue(queue)
        .ticket_of(player)
        .await
        .unwrap_or_else(|error| panic!("{at}: {error}"))
}

/// Where `ticket` is, for a panic message.
fn found(ticket: Option<&Ticket>) -> String {
    let Some(ticket) = ticket else {
        return "they have no ticket in it".to_owned();
    };
    let mut found = format!("their latest ticket, {}, is {}", ticket.id, ticket.status);
    if let Some(reason) = ticket.reason {
        found += &format!(" ({})", reason.message());
    }
    if let (Some(matchup), Some(team)) = (ticket.matchup_id, ticket.team) {
        found += &format!(", in matchup {matchup} on team {team}");
    }
    found
}
