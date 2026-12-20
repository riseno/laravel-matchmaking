//! What the crate dispatches. The matcher writes each event to the outbox in the
//! transaction that made its change and dispatches it after the commit, at least once.

pub(crate) mod broadcast;
pub(crate) mod outbox;

use laravel::event::Event;
use serde::{Deserialize, Serialize};

use crate::Matchup;

/// The matcher found a matchup: its tickets are `matched`, its players in teams. In a queue
/// without a hand-off this is the end of matchmaking, and the listener decides what happens
/// next (a peer to host, a lobby). It comes at least once: `matchup.id` is the event's id, so key
/// what a listener does by it.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_matchmaking::MatchFound;
///
/// #[listener]
/// pub async fn found(event: Event<MatchFound>) -> laravel::Result<()> {
///     for (i, team) in event.matchup.teams.iter().enumerate() {
///         println!("matchup {} team {}: {:?}", event.matchup.id, i + 1, team.players);
///     }
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Event)]
#[non_exhaustive]
pub struct MatchFound {
    /// The matchup, `found`.
    pub matchup: Matchup,
}

/// The queue's hand-off placed a matchup: its tickets are `assigned`, and `matchup.connection`
/// and each player's [`seat`](Matchup::seat) say where to play. It comes at least once, as
/// [`MatchFound`] does. The seats are never serialized, as they're the players' credentials, so a
/// queued listener reads them with `Matchup::query().find(event.matchup.id)`, or with the
/// `organization` feature `Matchup::scoped().find(event.matchup.id)` (laravel-organization's
/// prelude), as its guard refuses a query that names no organization.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_matchmaking::MatchAssigned;
///
/// #[listener]
/// pub async fn assigned(event: Event<MatchAssigned>) -> laravel::Result<()> {
///     for player in event.matchup.players.iter() {
///         let seat = event.matchup.seat(player);
///         println!("{player} plays at {:?} with {seat:?}", event.matchup.connection);
///     }
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Event)]
#[non_exhaustive]
pub struct MatchAssigned {
    /// The matchup, `assigned`, with its connection and its players' seats.
    pub matchup: Matchup,
}
