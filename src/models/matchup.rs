use std::collections::BTreeMap;
use std::fmt;

use laravel::crypt::Encrypted;
use laravel::db::Json;
use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where a matchup is: found, placed by its queue's hand-off, played, or given up on.
///
/// ```
/// use laravel_matchmaking::MatchupStatus;
///
/// assert_eq!(MatchupStatus::Assigned.to_string(), "assigned");
/// assert_eq!(MatchupStatus::Completed.to_string(), "completed");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MatchupStatus {
    /// The matcher made it; in a queue with a hand-off, the hand-off is running.
    Found,
    /// Its hand-off placed it: its `connection`, and a seat for each player. Go and play.
    Assigned,
    /// With the `game-server` feature, its match's result came: it was played, and its seats,
    /// which no one needs any more, are gone.
    Completed,
    /// Its hand-off kept failing past the queue's hand-off timeout, or with the `game-server`
    /// feature its match was abandoned before its result: its tickets went back to searching, or
    /// expired.
    Failed,
}

impl fmt::Display for MatchupStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Found => "found",
            Self::Assigned => "assigned",
            Self::Completed => "completed",
            Self::Failed => "failed",
        })
    }
}

/// One team of a matchup: its players, by their ids, and its mean rating. A party is on one team;
/// in a free-for-all queue, each ticket is a team.
///
/// ```
/// use laravel_matchmaking::Team;
///
/// # fn example(team: Team) {
/// println!("{} players, rated {}", team.players.len(), team.rating);
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Team {
    /// Its players' ids.
    pub players: Vec<String>,
    /// The mean of its players' ratings when they joined.
    pub rating: f64,
}

/// The matcher's match: the tickets it put together, their players in teams, the region they share
/// and, once its queue's hand-off placed it, where it plays. [`MatchFound`](crate::MatchFound)
/// carries it, then [`MatchAssigned`](crate::MatchAssigned).
///
/// ```no_run
/// use laravel_matchmaking::prelude::*;
///
/// # async fn example(ticket: Ticket) -> laravel::Result<()> {
/// if let Some(matchup) = ticket.matchup().await? {
///     for (i, team) in matchup.teams.iter().enumerate() {
///         println!("team {}: {:?}", i + 1, team.players);
///     }
/// }
/// # Ok(()) }
/// ```
#[cfg_attr(
    feature = "organization",
    laravel_organization::belongs_to_organization
)]
#[model(table = "matchmaking_matchups")]
#[derive(Deserialize, PartialEq)]
#[non_exhaustive]
pub struct Matchup {
    pub id: Ulid,
    /// The organization it belongs to: `0` without the `organization` feature.
    #[default]
    pub organization_id: i64,
    pub queue: String,
    pub status: MatchupStatus,
    /// The region its tickets share, the first in its longest-waiting ticket's order; `None` when
    /// no ticket named one.
    pub region: Option<String>,
    /// Its teams, balanced by rating.
    pub teams: Json<Vec<Team>>,
    /// Every player's id, by team.
    pub players: Json<Vec<String>>,
    /// Its tickets, the longest-waiting first.
    pub tickets: Json<Vec<Ulid>>,
    /// What its rules agreed on: an `Equal` property's value, an `Overlap` property's shared
    /// elements.
    pub properties: Value,
    /// What its hand-off gave every player, once it's assigned.
    pub connection: Option<Value>,
    /// Each player's own seat, encrypted with the app key: [`seat`](Self::seat).
    #[serde(skip)]
    pub(crate) seats: Option<Encrypted<BTreeMap<String, Value>>>,
    /// How many times its hand-off was called.
    #[default]
    pub hand_off_attempts: u32,
    /// When its hand-off gives up: `found_at` plus the queue's hand-off timeout.
    pub hand_off_until: Option<Timestamp>,
    /// While a hand-off of it is running on one app server.
    #[serde(skip)]
    pub(crate) locked_until: Option<Timestamp>,
    /// The hand-off's last error, for the developer.
    pub last_error: Option<String>,
    pub found_at: Timestamp,
    pub assigned_at: Option<Timestamp>,
    /// When its match's result came, with the `game-server` feature.
    pub completed_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Matchup {
    /// `player`'s own seat from the hand-off, such as their join token; `None` before it's
    /// assigned, or for a player not in it. Show it to that player alone.
    ///
    /// ```no_run
    /// # fn example(matchup: laravel_matchmaking::Matchup) {
    /// if let Some(seat) = matchup.seat("7") {
    ///     println!("player 7 connects with {seat}");
    /// }
    /// # }
    /// ```
    #[must_use]
    pub fn seat(&self, player: &str) -> Option<&Value> {
        self.seats.as_ref()?.get(player)
    }
}
