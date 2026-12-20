//! `testing::run_matcher`: the matcher, now.

/// One run of the matcher for every queue, now, as `matchmaking:match` runs it every second:
/// tickets past their TTL expire, matchups are found and handed off, and their events are
/// dispatched. Move the test's clock first to see a rating window widen or a TTL run out.
///
/// ```no_run
/// use laravel_matchmaking::prelude::*;
/// use laravel_matchmaking::testing;
///
/// # async fn example(alice: impl Matchable, bob: impl Matchable) -> laravel::Result<()> {
/// Matchmaking::queue("duel").join(&alice).await?;
/// let ticket = Matchmaking::queue("duel").join(&bob).await?;
/// testing::run_matcher().await;
///
/// let ticket = Ticket::find(ticket.id).await?.expect("the ticket");
/// assert_eq!(ticket.status, TicketStatus::Matched);
/// # Ok(()) }
/// ```
///
/// # Panics
///
/// When the run fails, with its error: a `MatchFound` or `MatchAssigned` listener's, or the
/// database's.
pub async fn run_matcher() {
    if let Err(error) = crate::models::matcher::run(laravel::now().timestamp()).await {
        panic!("testing::run_matcher() failed: {error}");
    }
}
