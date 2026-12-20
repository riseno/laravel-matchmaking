use laravel::model::Model;

/// A model that plays: the app's user, usually. Implement it with an empty `impl`, as Laravel's
/// `Billable`; its key is the player's id in every queue, ticket, matchup and rating.
///
/// ```no_run
/// use laravel::model::model;
/// use laravel_matchmaking::prelude::*;
///
/// #[model]
/// pub struct User {
///     pub id: u64,
///     pub name: String,
/// }
///
/// impl Matchable for User {}
///
/// # async fn example(user: User) -> laravel::Result<()> {
/// let ticket = Matchmaking::queue("ranked-2v2").join(&user).await?;
/// # Ok(()) }
/// ```
///
/// A player's id is the key as text, such as `7` for a `u64` key or the ULID of a `Ulid` key: the
/// ids laravel-game-server's matches and results carry. A queue has one kind of player: two
/// models whose keys are equal are one player.
pub trait Matchable: Model {}

/// `player`'s id: its model's key as text.
pub(crate) fn player_id<M: Matchable>(player: &M) -> String {
    M::META.key.get(player).to_string()
}

/// Several players on one ticket: the matcher puts them in one matchup, on one team (in a
/// free-for-all, they're one team of their own). [`Matchmaking::join`](crate::Matchmaking::join)
/// takes a party or a player.
///
/// ```no_run
/// use laravel_matchmaking::prelude::*;
///
/// # async fn example<User: Matchable>(alice: User, bob: User) -> laravel::Result<()> {
/// let party = Party::of([&alice, &bob]);
/// let ticket = Matchmaking::queue("ranked-2v2").join(&party).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Party {
    pub(crate) players: Vec<String>,
}

impl Party {
    /// A party of `players`, who play together: as many as a team of the queue holds (or, in a
    /// free-for-all, its `max`), each once.
    ///
    /// ```no_run
    /// # fn example<User: laravel_matchmaking::Matchable>(alice: User, bob: User) {
    /// let party = laravel_matchmaking::Party::of([&alice, &bob]);
    /// # }
    /// ```
    pub fn of<'a, M: Matchable>(players: impl IntoIterator<Item = &'a M>) -> Self {
        Self {
            players: players.into_iter().map(player_id).collect(),
        }
    }

    /// The party's players' ids, in the order it was given them.
    ///
    /// ```no_run
    /// # fn example(party: laravel_matchmaking::Party) {
    /// println!("{} players", party.players().len());
    /// # }
    /// ```
    #[must_use]
    pub fn players(&self) -> &[String] {
        &self.players
    }
}

/// A player alone is a party of one.
impl<M: Matchable> From<&M> for Party {
    fn from(player: &M) -> Self {
        Self {
            players: vec![player_id(player)],
        }
    }
}

impl From<&Party> for Party {
    fn from(party: &Party) -> Self {
        party.clone()
    }
}
