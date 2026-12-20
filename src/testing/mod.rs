//! Helpers for an app's tests: run the matcher now, and assert where a player's ticket is.
//!
//! ```no_run
//! # async fn example(user: impl laravel_matchmaking::Matchable) {
//! use laravel_matchmaking::testing;
//!
//! testing::assert_queued(&user, "ranked-2v2").await;
//! testing::run_matcher().await;
//! testing::assert_matched(&user, "ranked-2v2").await;
//! # }
//! ```

mod assertions;
mod matcher;

pub use assertions::{PendingAssertion, assert_matched, assert_not_queued, assert_queued};
pub use matcher::run_matcher;
