//! The seam after matchmaking: a matchup's hand-off places it where it plays.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde_json::Value;

use crate::Matchup;

/// Where a queue's matchups play: a dedicated server, a peer who hosts, a lobby. The matcher calls
/// it after each matchup's commit, outside any transaction, and again on an error until the
/// queue's [`hand_off_timeout`](crate::Queue::hand_off_timeout); its [`Assignment`] moves the
/// matchup and its tickets to `assigned` and fires [`MatchAssigned`](crate::MatchAssigned), whose
/// matchup has the connection and each player's [`seat`](crate::Matchup::seat).
///
/// It's called **at least once** for each matchup, and one runner at a time: key whatever it does
/// by `matchup.id`, such as laravel-game-server's allocation key, so a second call finds the
/// first's work. An error is routine (no server is free): it's logged at `debug`, kept on the
/// matchup's `last_error`, and tried again on the next run.
///
/// ```no_run
/// use laravel_matchmaking::prelude::*;
/// use serde_json::json;
///
/// /// The first player of the first team hosts; every player connects to them.
/// pub struct PeerToPeer;
///
/// impl HandOff for PeerToPeer {
///     async fn hand_off(&self, matchup: &Matchup) -> laravel::Result<Assignment> {
///         let host = &matchup.teams[0].players[0];
///         Ok(Assignment::new(json!({ "host": host })))
///     }
/// }
///
/// let queue = Queue::define("duel").teams(2, 1).hand_off(PeerToPeer);
/// ```
///
/// A queue without a hand-off stops at `matched`: [`MatchFound`](crate::MatchFound)'s listener
/// decides, and the players may queue again at once.
pub trait HandOff: Send + Sync + 'static {
    /// Where `matchup` plays, for every player and for each player alone.
    ///
    /// ```no_run
    /// # use laravel_matchmaking::prelude::*;
    /// # struct Lobby;
    /// impl HandOff for Lobby {
    ///     async fn hand_off(&self, matchup: &Matchup) -> laravel::Result<Assignment> {
    ///         Ok(Assignment::new(serde_json::json!({ "lobby": matchup.id.to_string() })))
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Any error the hand-off meets: the matcher tries again on its next run, until the queue's
    /// hand-off timeout.
    fn hand_off(
        &self,
        matchup: &Matchup,
    ) -> impl Future<Output = laravel::Result<Assignment>> + Send;
}

/// A [`HandOff`] behind a pointer, as a queue keeps it.
pub(crate) trait DynHandOff: Send + Sync {
    #[expect(dead_code, reason = "step 2's matcher calls it")]
    fn hand_off<'a>(
        &'a self,
        matchup: &'a Matchup,
    ) -> Pin<Box<dyn Future<Output = laravel::Result<Assignment>> + Send + 'a>>;
}

impl<H: HandOff> DynHandOff for H {
    fn hand_off<'a>(
        &'a self,
        matchup: &'a Matchup,
    ) -> Pin<Box<dyn Future<Output = laravel::Result<Assignment>> + Send + 'a>> {
        Box::pin(HandOff::hand_off(self, matchup))
    }
}

/// A hand-off's answer: what every player of the matchup gets (its `connection`, such as a
/// server's address) and what each player alone gets (their `seat`, such as their own join
/// token). A player sees only their own seat: the matchup keeps the seats encrypted with the app
/// key, and its `Debug` and JSON leave them out.
///
/// ```
/// use laravel_matchmaking::Assignment;
/// use serde_json::json;
///
/// let assignment = Assignment::new(json!({ "address": "203.0.113.7", "ports": { "game": 7777 } }))
///     .seat(7, json!({ "token": "v1.." }))
///     .seat(9, json!({ "token": "v1.." }));
/// assert_eq!(assignment.seats.len(), 2);
/// ```
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct Assignment {
    /// What every player of the matchup gets.
    pub connection: Value,
    /// Each player's own, by their id: never shown to another player.
    pub seats: BTreeMap<String, Value>,
}

impl Assignment {
    /// An assignment whose `connection` every player of the matchup gets.
    ///
    /// ```
    /// let assignment = laravel_matchmaking::Assignment::new(serde_json::json!({ "host": "7" }));
    /// ```
    #[must_use]
    pub fn new(connection: Value) -> Self {
        Self {
            connection,
            seats: BTreeMap::new(),
        }
    }

    /// `player`'s own seat, such as their join token: only they see it.
    ///
    /// ```
    /// let assignment = laravel_matchmaking::Assignment::new(serde_json::json!({}))
    ///     .seat(7, serde_json::json!({ "token": "v1.." }));
    /// ```
    #[must_use]
    pub fn seat(mut self, player: impl ToString, seat: Value) -> Self {
        self.seats.insert(player.to_string(), seat);
        self
    }
}

/// The seats are bearer credentials: their players only.
impl fmt::Debug for Assignment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Assignment")
            .field("connection", &self.connection)
            .field("seats", &self.seats.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_assignment_keeps_each_seat_out_of_its_debug() {
        let assignment = Assignment::new(json!({ "address": "203.0.113.7" }))
            .seat(7, json!({ "token": "secret-7" }));
        let debug = format!("{assignment:?}");
        assert!(
            debug.contains("\"7\"") && !debug.contains("secret-7"),
            "{debug}"
        );
    }
}
