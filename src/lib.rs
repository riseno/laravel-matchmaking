#![doc = include_str!("../README.md")]

mod console;
mod error;
mod events;
mod http;
mod integrations;
mod models;
mod service_provider;
pub mod testing;

// The tests of crate-internal calls that need a database use the integration tests' harness.
#[cfg(test)]
extern crate self as laravel_matchmaking;
#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;

pub use error::{Error, MatchmakingError};
pub use events::{MatchAssigned, MatchFound};
#[cfg(feature = "game-server")]
pub use integrations::game_server::GameServerHandOff;
#[cfg(feature = "organization")]
pub use integrations::organization::migrations;
pub use models::*;
pub use service_provider::{MatchmakingConfig, MatchmakingServiceProvider};

/// What most code needs: `use laravel_matchmaking::prelude::*;`.
pub mod prelude {
    #[cfg(feature = "game-server")]
    pub use crate::GameServerHandOff;
    pub use crate::{
        Assignment, Elo, Equal, Error, Glicko2, HandOff, MatchAssigned, MatchFound, Matchable,
        Matchmaking, MatchmakingConfig, MatchmakingError, MatchmakingServiceProvider, Matchup,
        MatchupStatus, Overlap, Party, PlayerRating, Queue, Rating, Ratings, Team, Ticket,
        TicketReason, TicketStatus, WengLin,
    };
}
