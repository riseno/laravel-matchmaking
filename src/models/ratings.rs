//! Step 3: `Ratings::of` and `Ratings::record`, with `skillratings`. The foundation built the
//! types and the setters; the step fills the two `todo!`s.

use std::future::{Future, IntoFuture};
use std::pin::Pin;

use serde::Serialize;

use crate::models::player::player_id;
use crate::{Matchable, PlayerRating};

/// The ratings facade: a player's [`of`](Self::of) a queue, and a result to
/// [`record`](Self::record).
///
/// ```no_run
/// use laravel_matchmaking::prelude::*;
///
/// # async fn example<User: Matchable>(alice: User, bob: User, carol: User, dave: User) -> laravel::Result<()> {
/// let rating = Ratings::of(&alice, "ranked-2v2").await?;
/// Ratings::record("ranked-2v2", "match-01k7")
///     .team([&alice, &bob], 1)
///     .team([&carol, &dave], 2)
///     .await?;
/// # Ok(()) }
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub struct Ratings;

impl Ratings {
    /// `player`'s rating in `queue`, or the queue's system's start for a player with no result
    /// yet (not saved).
    ///
    /// ```no_run
    /// # async fn example(user: impl laravel_matchmaking::Matchable) -> laravel::Result<()> {
    /// let rating = laravel_matchmaking::Ratings::of(&user, "ranked-2v2").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::UnknownQueue`](crate::Error::UnknownQueue) for a queue that isn't defined.
    pub async fn of<M: Matchable>(player: &M, queue: &str) -> laravel::Result<PlayerRating> {
        let _ = (player_id(player), queue);
        todo!("step 3: Ratings::of")
    }

    /// A result of `queue` to apply to its players' ratings, once: `result_key` is the result's
    /// stable id, such as laravel-game-server's match id, so a retry changes nothing. Chain its
    /// teams with their places, then await it.
    ///
    /// ```no_run
    /// # async fn example<User: laravel_matchmaking::Matchable>(alice: User, bob: User) -> laravel::Result<()> {
    /// laravel_matchmaking::Ratings::record("duel", "match-01k7").place(&alice, 1).place(&bob, 2).await?;
    /// # Ok(()) }
    /// ```
    pub fn record(queue: impl Into<String>, result_key: impl Into<String>) -> PendingRatings {
        PendingRatings {
            queue: queue.into(),
            result_key: result_key.into(),
            teams: Vec::new(),
        }
    }
}

/// A result to apply to its players' ratings: [`Ratings::record`] starts one.
///
/// ```no_run
/// # async fn example<User: laravel_matchmaking::Matchable>(alice: User, bob: User, carol: User) -> laravel::Result<()> {
/// let recorded = laravel_matchmaking::Ratings::record("brawl", "match-01k7")
///     .place(&alice, 1)
///     .place(&bob, 2)
///     .place(&carol, 2)                   // a tie: both second
///     .await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "ratings change when the result is awaited"]
pub struct PendingRatings {
    pub(crate) queue: String,
    pub(crate) result_key: String,
    /// Each team's players' ids and its place, 1 the first.
    pub(crate) teams: Vec<(Vec<String>, u32)>,
}

impl PendingRatings {
    /// A team of the result and its place: 1 is first, and teams that tie share a place.
    ///
    /// ```no_run
    /// # fn example<User: laravel_matchmaking::Matchable>(alice: User, bob: User) {
    /// let result = laravel_matchmaking::Ratings::record("ranked-2v2", "match-01k7").team([&alice, &bob], 1);
    /// # }
    /// ```
    pub fn team<'a, M: Matchable>(
        mut self,
        players: impl IntoIterator<Item = &'a M>,
        place: u32,
    ) -> Self {
        self.teams
            .push((players.into_iter().map(player_id).collect(), place));
        self
    }

    /// A player of the result alone, as a team of one, and their place.
    ///
    /// ```no_run
    /// # fn example<User: laravel_matchmaking::Matchable>(alice: User) {
    /// let result = laravel_matchmaking::Ratings::record("duel", "match-01k7").place(&alice, 1);
    /// # }
    /// ```
    pub fn place<M: Matchable>(mut self, player: &M, place: u32) -> Self {
        self.teams.push((vec![player_id(player)], place));
        self
    }
}

/// What a result did: whether this call applied it (`false` for a repeat of its key, which
/// changed nothing), and its players' ratings after it.
///
/// ```no_run
/// # async fn example<User: laravel_matchmaking::Matchable>(alice: User, bob: User) -> laravel::Result<()> {
/// let recorded = laravel_matchmaking::Ratings::record("duel", "match-01k7").place(&alice, 1).place(&bob, 2).await?;
/// if recorded.applied {
///     println!("{:.0}", recorded.ratings[0].rating);
/// }
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct Recorded {
    pub applied: bool,
    pub ratings: Vec<PlayerRating>,
}

/// Applies the result: see [`Ratings::record`].
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) for a result that can't be one (one team, a player
/// twice, a place of 0), [`Error::UnknownQueue`](crate::Error::UnknownQueue).
impl IntoFuture for PendingRatings {
    type Output = laravel::Result<Recorded>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let _ = self;
            todo!("step 3: Ratings::record")
        })
    }
}
