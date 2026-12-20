use laravel::model::model;
use laravel::time::Timestamp;
use serde::Deserialize;

/// A player's rating in one queue, in the queue's rating system: Glicko-2's rating, deviation and
/// volatility; Elo's rating alone; Weng-Lin's rating and its uncertainty (as `deviation`).
/// [`Ratings::of`](crate::Ratings::of) reads it, and a result's
/// [`Ratings::record`](crate::Ratings::record) updates it.
///
/// ```no_run
/// use laravel_matchmaking::prelude::*;
///
/// # async fn example(user: impl Matchable) -> laravel::Result<()> {
/// let rating = Ratings::of(&user, "ranked-2v2").await?;
/// println!("{:.0} ± {:.0} after {} games", rating.rating, rating.deviation, rating.games);
/// # Ok(()) }
/// ```
#[cfg_attr(
    feature = "organization",
    laravel_organization::belongs_to_organization
)]
#[model(table = "matchmaking_ratings")]
#[derive(Deserialize, PartialEq)]
#[non_exhaustive]
pub struct PlayerRating {
    pub id: u64,
    /// The organization it belongs to: `0` without the `organization` feature.
    #[default]
    pub organization_id: i64,
    pub queue: String,
    pub player_id: String,
    pub rating: f64,
    /// Glicko-2's rating deviation, or Weng-Lin's uncertainty; `0` for Elo.
    pub deviation: f64,
    /// Glicko-2's volatility; `0` for Elo and Weng-Lin.
    pub volatility: f64,
    /// How many results it has had.
    #[default]
    pub games: u32,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
