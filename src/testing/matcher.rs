//! Step 2: `testing::run_matcher`.

/// One run of the matcher for every queue, now, as `matchmaking:match` runs it: tickets past
/// their TTL expire, matchups are found and handed off. It panics with what failed.
///
/// ```no_run
/// # async fn example() {
/// laravel_matchmaking::testing::run_matcher().await;
/// # }
/// ```
///
/// # Panics
///
/// When the run fails, with its error.
pub async fn run_matcher() {
    todo!("step 2: testing::run_matcher")
}
