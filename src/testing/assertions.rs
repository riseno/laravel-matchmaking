//! Assertions on where a player's ticket is.

use std::future::{Future, IntoFuture};
use std::panic::Location;
use std::pin::Pin;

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
pub fn assert_queued<M: Matchable>(player: &M, queue: &str) -> PendingAssertion {
    PendingAssertion::new(Expect::Queued, player, queue)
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
pub fn assert_matched<M: Matchable>(player: &M, queue: &str) -> PendingAssertion {
    PendingAssertion::new(Expect::Matched, player, queue)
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
pub fn assert_not_queued<M: Matchable>(player: &M, queue: &str) -> PendingAssertion {
    PendingAssertion::new(Expect::NotQueued, player, queue)
}

/// An assertion on where a player's ticket is, checked when it's awaited: in the current
/// organization, or, with the `organization` feature, in the one
/// [`in_organization`](Self::in_organization) names.
#[must_use = "an assertion checks nothing until it's awaited"]
pub struct PendingAssertion {
    expect: Expect,
    player: String,
    queue: String,
    at: &'static Location<'static>,
    #[cfg(feature = "organization")]
    organization: Option<laravel_organization::Organization>,
}

/// What an assertion expects of the ticket.
enum Expect {
    Queued,
    Matched,
    NotQueued,
}

impl PendingAssertion {
    #[track_caller]
    fn new<M: Matchable>(expect: Expect, player: &M, queue: &str) -> Self {
        Self {
            expect,
            player: player_id(player),
            queue: queue.to_owned(),
            at: Location::caller(),
            #[cfg(feature = "organization")]
            organization: None,
        }
    }

    /// Asserts in `organization`, as `organization.execute(..)` would run it, from a test with
    /// no organization current or another one.
    ///
    /// ```no_run
    /// # async fn example(user: impl laravel_matchmaking::Matchable, acme: laravel_organization::Organization) {
    /// laravel_matchmaking::testing::assert_queued(&user, "ranked-2v2")
    ///     .in_organization(&acme)
    ///     .await;
    /// # }
    /// ```
    #[cfg(feature = "organization")]
    pub fn in_organization(mut self, organization: &laravel_organization::Organization) -> Self {
        self.organization = Some(organization.clone());
        self
    }

    /// The check, in the current organization.
    async fn check(self) {
        let Self {
            expect,
            player,
            queue,
            at,
            ..
        } = self;
        match expect {
            Expect::Queued => {
                let ticket = latest(&player, &queue, at).await;
                if ticket.as_ref().map(|ticket| ticket.status) != Some(TicketStatus::Searching) {
                    panic!(
                        "{at}: player {player:?} isn't searching in queue {queue:?}: {}",
                        found(ticket.as_ref()),
                    );
                }
            }
            Expect::Matched => {
                let ticket = latest(&player, &queue, at).await;
                let status = ticket.as_ref().map(|ticket| ticket.status);
                if !matches!(status, Some(TicketStatus::Matched | TicketStatus::Assigned)) {
                    panic!(
                        "{at}: player {player:?} isn't in a matchup in queue {queue:?}: {}",
                        found(ticket.as_ref()),
                    );
                }
            }
            Expect::NotQueued => {
                let organization_id = current_organization("testing::assert_not_queued(..)")
                    .unwrap_or_else(|error| panic!("{at}: {error}"));
                let open = TicketRow::query()
                    .filter(
                        TicketRow::organization_id.eq(organization_id)
                            & TicketRow::queue.eq(queue.as_str())
                            & TicketRow::player_id.eq(player.as_str())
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
                    "{at}: player {player:?} is in queue {queue:?}: {}",
                    found(ticket.as_ref()),
                );
            }
        }
    }
}

/// Checks the assertion, panicking where the test made it.
impl IntoFuture for PendingAssertion {
    type Output = ();
    type IntoFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

    #[cfg_attr(
        not(feature = "organization"),
        expect(unused_mut, reason = "no organization")
    )]
    fn into_future(mut self) -> Self::IntoFuture {
        Box::pin(async move {
            #[cfg(feature = "organization")]
            if let Some(organization) = self.organization.take() {
                let at = self.at;
                return organization
                    .execute(|| async {
                        self.check().await;
                        Ok(())
                    })
                    .await
                    .unwrap_or_else(|error| panic!("{at}: {error}"));
            }
            self.check().await;
        })
    }
}

/// `player`'s latest ticket in `queue`, or a panic at `at` with the error.
async fn latest(player: &str, queue: &str, at: &Location<'_>) -> Option<Ticket> {
    Matchmaking::queue(queue)
        .latest(player)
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
