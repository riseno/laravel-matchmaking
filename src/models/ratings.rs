//! `Ratings::of` and `Ratings::record`: a player's rating in a queue, and a result applied to its
//! players' ratings once, with `skillratings`, on any number of app servers.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::future::{Future, IntoFuture};
use std::pin::Pin;

use laravel::db::{self, values};
use laravel::time::Timestamp;
use serde::Serialize;
use serde_json::json;
use skillratings::elo::{EloRating, elo};
use skillratings::glicko2::{Glicko2Rating, glicko2_rating_period};
use skillratings::weng_lin::{WengLinRating, weng_lin_multi_team};
use skillratings::{MultiTeamOutcome, Outcomes};

use super::rating_system::{RatingSystem, System};
use crate::integrations::organization::{current_organization, unscoped};
use crate::models::join::ATTEMPTS;
use crate::models::player::player_id;
use crate::models::queue::{MOST_PLAYERS, Queue, Queues};
use crate::{Error, Matchable, PlayerRating};

/// The longest result key: the `matchmaking_results.result_key` column's.
const LONGEST_KEY: usize = 128;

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
    /// yet (not saved: its `id` is 0 and its `games` 0).
    ///
    /// ```no_run
    /// # async fn example(user: impl laravel_matchmaking::Matchable) -> laravel::Result<()> {
    /// let rating = laravel_matchmaking::Ratings::of(&user, "ranked-2v2").await?;
    /// println!("{:.0} after {} games", rating.rating, rating.games);
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::UnknownQueue`](crate::Error::UnknownQueue) for a queue that isn't defined;
    /// [`Error::Config`](crate::Error::Config) with the `organization` feature and no organization
    /// current.
    pub async fn of<M: Matchable>(player: &M, queue: &str) -> laravel::Result<PlayerRating> {
        let queue = Queues::current().await?.get(queue)?;
        let organization_id = current_organization("Ratings::of(..)")?;
        let mut ratings = current(organization_id, &queue, &[player_id(player)]).await?;
        Ok(ratings.remove(0))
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
    ///
    /// # Errors
    ///
    /// Awaiting it is [`Error::Invalid`](crate::Error::Invalid) for a result that can't be one,
    /// saying what to fix: no players, a team of none, one team, a player twice, more than 100
    /// players, a place of 0, or a key that's empty, over 128 characters or has a control
    /// character. It's [`Error::UnknownQueue`](crate::Error::UnknownQueue) for a queue that isn't
    /// defined, and [`Error::Config`](crate::Error::Config) with the `organization` feature and no
    /// organization current.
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

    /// The result's players, sorted; or what to fix.
    fn check(&self) -> Result<Vec<String>, Error> {
        let key = &self.result_key;
        let length = key.chars().count();
        let control = key.contains(char::is_control);
        if !(1..=LONGEST_KEY).contains(&length) || control {
            return Err(Error::invalid(
                "That result's key isn't valid.",
                format!(
                    "Ratings::record({:?}, ..) has a key of {length} characters{}: give the result's stable id, 1 to {LONGEST_KEY} characters with no control character, such as the game's match id",
                    self.queue,
                    if control {
                        " with a control character"
                    } else {
                        ""
                    },
                ),
            ));
        }
        let call = format!("Ratings::record({:?}, {key:?})", self.queue);
        if self.teams.is_empty() {
            return Err(Error::invalid(
                "That result has no players.",
                format!(
                    "{call} has no players: chain .team([..], place) or .place(&player, place) for each side, such as .place(&alice, 1).place(&bob, 2)"
                ),
            ));
        }
        if let Some((_, place)) = self.teams.iter().find(|(players, _)| players.is_empty()) {
            return Err(Error::invalid(
                "That result has a team of no players.",
                format!("{call}.team([], {place}) has no players: give each team its players"),
            ));
        }
        if self.teams.len() == 1 {
            return Err(Error::invalid(
                "That result has one team.",
                format!(
                    "{call} has one team: a result rates teams against each other, so give two or more, each with its place"
                ),
            ));
        }
        if self.teams.iter().any(|(_, place)| *place == 0) {
            return Err(Error::invalid(
                "That result has a place of 0.",
                format!(
                    "{call} has a place of 0: places start at 1, the first, and teams that tie share one"
                ),
            ));
        }
        let mut players = BTreeSet::new();
        for player in self.teams.iter().flat_map(|(players, _)| players) {
            if !players.insert(player) {
                return Err(Error::invalid(
                    "That result has a player twice.",
                    format!(
                        "{call} has the player {player:?} twice: give each player once, on one team"
                    ),
                ));
            }
        }
        // Each player is rated against every other team, with every player's row locked.
        if players.len() > MOST_PLAYERS as usize {
            return Err(Error::invalid(
                "That result has too many players.",
                format!(
                    "{call} has {} players: a result has {MOST_PLAYERS} at most, as a matchup does",
                    players.len()
                ),
            ));
        }
        Ok(players.into_iter().cloned().collect())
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
    /// Whether this call applied the result: `false` when its key was applied already.
    pub applied: bool,
    /// The players' ratings now, in the order the result named them.
    pub ratings: Vec<PlayerRating>,
}

/// Applies the result: see [`Ratings::record`].
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) for a result that can't be one (no players, one
/// team, a player twice, more than 100 players, a place of 0, a key that isn't one),
/// [`Error::UnknownQueue`](crate::Error::UnknownQueue), and
/// [`Error::Config`](crate::Error::Config) with the `organization` feature and no organization
/// current.
impl IntoFuture for PendingRatings {
    type Output = laravel::Result<Recorded>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(record(self))
    }
}

/// The result `pending` asks for, applied once.
async fn record(pending: PendingRatings) -> laravel::Result<Recorded> {
    let queue = Queues::current().await?.get(&pending.queue)?;
    let players = pending.check()?;
    // To the microsecond, as the database keeps it, so the answer is what a read gives.
    let now = Timestamp::from_microsecond(laravel::now().timestamp().as_microsecond())?;
    let recording = Recording {
        organization_id: current_organization("Ratings::record(..)")?,
        queue: &queue,
        result_key: &pending.result_key,
        teams: &pending.teams,
        players: &players,
        now,
    };
    // Boxed: the transaction holds its body inline on the stack in debug builds.
    db::transaction_with_attempts(ATTEMPTS, async |_| Box::pin(recording.apply()).await).await
}

/// `players`' ratings in `queue`, in their order: their rows, or the system's start, not saved.
async fn current(
    organization_id: i64,
    queue: &Queue,
    players: &[String],
) -> laravel::Result<Vec<PlayerRating>> {
    let mut rows = PlayerRating::query()
        .filter(
            PlayerRating::organization_id.eq(organization_id)
                & PlayerRating::queue.eq(queue.name.as_str())
                & PlayerRating::player_id.is_in(players.to_vec()),
        )
        .get()
        .await?;
    let start = queue.ratings.start();
    let now = laravel::now().timestamp();
    players
        .iter()
        .map(
            |player| match rows.iter().position(|row| &row.player_id == player) {
                Some(i) => Ok(rows.swap_remove(i)),
                // `#[model]` adds a hidden field, so a model that isn't read is built from its JSON.
                None => Ok(serde_json::from_value(json!({
                    "id": 0,
                    "organization_id": organization_id,
                    "queue": queue.name,
                    "player_id": player,
                    "rating": start.rating,
                    "deviation": start.deviation,
                    "volatility": start.volatility,
                    "games": 0,
                    "created_at": now,
                    "updated_at": now,
                }))?),
            },
        )
        .collect()
}

/// One result, checked, and what it writes.
#[derive(Clone, Copy)]
struct Recording<'a> {
    organization_id: i64,
    queue: &'a Queue,
    result_key: &'a str,
    teams: &'a [(Vec<String>, u32)],
    /// The players, in id order.
    players: &'a [String],
    now: Timestamp,
}

impl Recording<'_> {
    /// The result's key first, which the unique index admits once: a key there already answers
    /// the ratings as they are. Then each player's rating row, written at the system's start if
    /// it's missing and locked, in player id order, so two results that share players lock them
    /// in one order; then the new ratings.
    async fn apply(self) -> laravel::Result<Recorded> {
        let first = db::table("matchmaking_results")
            .insert_or_ignore(values! {
                organization_id: self.organization_id,
                queue: self.queue.name.as_str(),
                result_key: self.result_key,
                created_at: self.now,
            })
            .await?;
        if first == 0 {
            let named: Vec<String> = self
                .teams
                .iter()
                .flat_map(|(players, _)| players.clone())
                .collect();
            return Ok(Recorded {
                applied: false,
                ratings: current(self.organization_id, self.queue, &named).await?,
            });
        }

        // An upsert that changes nothing, not `insert_or_ignore`: MySQL takes a shared lock on a
        // duplicate it ignores, and two results' shared locks on one row deadlock on the way to
        // the lock below, while an upsert takes the row's exclusive lock at once.
        let start = self.queue.ratings.start();
        for player in self.players {
            unscoped(db::table("matchmaking_ratings").upsert(
                values! {
                    organization_id: self.organization_id,
                    queue: self.queue.name.as_str(),
                    player_id: player,
                    rating: start.rating,
                    deviation: start.deviation,
                    volatility: start.volatility,
                    games: 0,
                    created_at: self.now,
                    updated_at: self.now,
                },
                ["organization_id", "queue", "player_id"],
                values! { games: db::col("matchmaking_ratings.games") },
            ))
            .await?;
        }
        // A locking read sees each row as it is now, not as the transaction's snapshot has it. One
        // statement a player: an `IN (..)` that MySQL scans whole would lock other results' rows.
        let mut locked = BTreeMap::new();
        for player in self.players {
            let row = PlayerRating::query()
                .filter(
                    PlayerRating::organization_id.eq(self.organization_id)
                        & PlayerRating::queue.eq(self.queue.name.as_str())
                        & PlayerRating::player_id.eq(player.as_str()),
                )
                .lock_for_update()
                .first()
                .await?
                .ok_or_else(|| {
                    laravel::Error::msg(format!(
                        "player {player:?}'s rating in queue {:?} went missing while its result was recorded: record it again",
                        self.queue.name
                    ))
                })?;
            locked.insert(player.as_str(), row);
        }

        let mut teams: Vec<(Vec<PlayerRating>, u32)> = self
            .teams
            .iter()
            .map(|(players, place)| {
                let players = players.iter().map(|player| locked[player.as_str()].clone());
                (players.collect(), *place)
            })
            .collect();
        rate(self.queue.ratings, &mut teams);
        let mut ratings = Vec::new();
        for mut rating in teams.into_iter().flat_map(|(players, _)| players) {
            rating.games += 1;
            rating.updated_at = self.now;
            PlayerRating::query()
                .filter(
                    PlayerRating::organization_id.eq(self.organization_id)
                        & PlayerRating::id.eq(rating.id),
                )
                .update_values(values! {
                    rating: rating.rating,
                    deviation: rating.deviation,
                    volatility: rating.volatility,
                    games: rating.games,
                    updated_at: self.now,
                })
                .await?;
            ratings.push(rating);
        }
        Ok(Recorded {
            applied: true,
            ratings,
        })
    }
}

/// Rates `teams`, each its players and its place, in place. Weng-Lin rates every team at once;
/// Glicko-2 and Elo rate each player against every other team as one opponent: its mean rating
/// (and for Glicko-2 the root mean square of its deviations), as one rating period for Glicko-2
/// and the sum of the pairs' changes for Elo.
fn rate(system: RatingSystem, teams: &mut [(Vec<PlayerRating>, u32)]) {
    let places: Vec<u32> = teams.iter().map(|(_, place)| *place).collect();
    match system.0 {
        System::Glicko2(glicko2) => {
            let opponents: Vec<Glicko2Rating> = teams
                .iter()
                .map(|(players, _)| Glicko2Rating {
                    rating: mean(players.iter().map(|player| player.rating)),
                    deviation: mean(players.iter().map(|player| player.deviation.powi(2))).sqrt(),
                    volatility: mean(players.iter().map(|player| player.volatility)),
                })
                .collect();
            for (team, (players, _)) in teams.iter_mut().enumerate() {
                let results: Vec<(Glicko2Rating, Outcomes)> =
                    against(&opponents, &places, team).collect();
                for player in players {
                    let rated = glicko2_rating_period(
                        &Glicko2Rating {
                            rating: player.rating,
                            deviation: player.deviation,
                            volatility: player.volatility,
                        },
                        &results,
                        &glicko2.config,
                    );
                    player.rating = rated.rating;
                    player.deviation = rated.deviation;
                    player.volatility = rated.volatility;
                }
            }
        }
        System::Elo(system) => {
            let opponents: Vec<EloRating> = teams
                .iter()
                .map(|(players, _)| EloRating {
                    rating: mean(players.iter().map(|player| player.rating)),
                })
                .collect();
            for (team, (players, _)) in teams.iter_mut().enumerate() {
                for player in players {
                    let before = EloRating {
                        rating: player.rating,
                    };
                    let change: f64 = against(&opponents, &places, team)
                        .map(|(opponent, outcome)| {
                            elo(&before, &opponent, &outcome, &system.config).0.rating
                                - before.rating
                        })
                        .sum();
                    player.rating += change;
                    player.deviation = 0.0;
                    player.volatility = 0.0;
                }
            }
        }
        System::WengLin(system) => {
            let before: Vec<Vec<WengLinRating>> = teams
                .iter()
                .map(|(players, _)| {
                    players
                        .iter()
                        .map(|player| WengLinRating {
                            rating: player.rating,
                            uncertainty: player.deviation,
                        })
                        .collect()
                })
                .collect();
            let ranked: Vec<(&[WengLinRating], MultiTeamOutcome)> = before
                .iter()
                .zip(&places)
                .map(|(team, place)| (team.as_slice(), MultiTeamOutcome::new(*place as usize)))
                .collect();
            let rated = weng_lin_multi_team(&ranked, &system.config);
            for ((players, _), rated) in teams.iter_mut().zip(rated) {
                for (player, rated) in players.iter_mut().zip(rated) {
                    player.rating = rated.rating;
                    player.deviation = rated.uncertainty;
                    player.volatility = 0.0;
                }
            }
        }
    }
}

/// Each team but `team`, as one opponent of `opponents`, and how `team` did against it: a lower
/// place wins, an equal one draws.
fn against<T: Copy>(
    opponents: &[T],
    places: &[u32],
    team: usize,
) -> impl Iterator<Item = (T, Outcomes)> {
    let place = places[team];
    opponents
        .iter()
        .zip(places)
        .enumerate()
        .filter(move |(other, _)| *other != team)
        .map(move |(_, (opponent, other))| {
            let outcome = match place.cmp(other) {
                Ordering::Less => Outcomes::WIN,
                Ordering::Equal => Outcomes::DRAW,
                Ordering::Greater => Outcomes::LOSS,
            };
            (*opponent, outcome)
        })
}

/// The mean of `values`, a team's: never empty, as `check` refuses an empty team.
fn mean(values: impl ExactSizeIterator<Item = f64>) -> f64 {
    let count = values.len() as f64;
    values.sum::<f64>() / count
}
