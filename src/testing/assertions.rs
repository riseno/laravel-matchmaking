//! Step 4: assertions on where a player's ticket is.

use std::future::Future;

use crate::Matchable;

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
    let _ = (player, queue);
    async { todo!("step 4: testing::assert_queued") }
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
    let _ = (player, queue);
    async { todo!("step 4: testing::assert_matched") }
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
    let _ = (player, queue);
    async { todo!("step 4: testing::assert_not_queued") }
}
