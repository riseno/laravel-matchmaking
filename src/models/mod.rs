//! The queues and their rules, the players and parties that join them, their tickets and
//! matchups, the hand-off, and the ratings.

pub(crate) mod hand_off;
pub(crate) mod join;
pub(crate) mod matcher;
mod matchup;
pub(crate) mod player;
mod player_rating;
pub(crate) mod queue;
mod rating_system;
mod ratings;
pub(crate) mod rules;
pub(crate) mod ticket;

pub use hand_off::{Assignment, HandOff};
pub use join::{Matchmaking, PendingJoin};
pub use matchup::{Matchup, MatchupStatus, Team};
pub use player::{Matchable, Party};
pub use player_rating::PlayerRating;
pub use queue::Queue;
pub use rating_system::{Elo, Glicko2, RatingSystem, WengLin};
pub use ratings::{PendingRatings, Ratings, Recorded};
pub use rules::{Equal, EqualRule, Overlap, OverlapRule, Rating, RatingRule, Rule};
pub use ticket::{Ticket, TicketReason, TicketStatus};
