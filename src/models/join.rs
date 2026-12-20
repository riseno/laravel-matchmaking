//! `Matchmaking::queue(name).join(..)`: a ticket, one per player per queue, on any number of app
//! servers.

use std::collections::{BTreeSet, HashMap};
use std::future::{Future, IntoFuture};
use std::pin::Pin;

use laravel::db::{self, Json, values};
use laravel::str::Ulid;
use laravel::time::Timestamp;
use serde_json::{Map, Value};

use crate::integrations::organization::{current_organization, note_work, unscoped};
use crate::models::matcher::fail;
use crate::models::player::player_id;
use crate::models::queue::{Queue, Queues, is_name};
use crate::models::rules::Kind;
use crate::models::ticket::{TicketRow, expire};
use crate::{Error, Matchable, Matchup, Party, PlayerRating, Ticket, TicketReason, TicketStatus};

/// How many times a transaction is tried when the database refuses it for a deadlock, as MySQL may
/// when two parties that share a player join at once.
pub(crate) const ATTEMPTS: u32 = 5;

/// The most regions a ticket can name.
const MOST_REGIONS: usize = 16;

/// The most properties a ticket can have.
const MOST_PROPERTIES: usize = 32;

/// The most bytes of JSON a ticket's properties can be.
const LARGEST_PROPERTIES: usize = 4_096;

/// The most levels of lists and objects a property's value can nest.
const DEEPEST_PROPERTY: usize = 32;

/// The most elements an `Overlap` rule's list can have: the matcher compares two tickets' lists
/// element by element.
const LONGEST_OVERLAP: usize = 32;

/// The facade: [`Matchmaking::queue`] names a queue, to join it or find a player's ticket in it.
/// It does no I/O until a call is awaited, so an unknown queue is
/// [`Error::UnknownQueue`] then.
///
/// ```no_run
/// use laravel_matchmaking::prelude::*;
///
/// # async fn example(user: impl Matchable) -> laravel::Result<()> {
/// let ticket = Matchmaking::queue("ranked-2v2").join(&user).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct Matchmaking {
    queue: String,
}

impl Matchmaking {
    /// The queue `name`, as a [`Queue::define`] named it.
    ///
    /// ```
    /// let ranked = laravel_matchmaking::Matchmaking::queue("ranked-2v2");
    /// ```
    pub fn queue(name: impl Into<String>) -> Self {
        Self { queue: name.into() }
    }

    /// A ticket for `who`, a player (`&user`) or a [`Party`]: chain its regions and properties,
    /// then await it. Awaiting it writes the ticket, `searching`, in one transaction that keeps
    /// one open ticket per player in the queue on any number of app servers.
    ///
    /// ```no_run
    /// use laravel_matchmaking::prelude::*;
    ///
    /// # async fn example<User: Matchable>(alice: User, bob: User) -> laravel::Result<()> {
    /// let ticket = Matchmaking::queue("ranked-2v2")
    ///     .join(Party::of([&alice, &bob]))
    ///     .regions(["eu", "us-east"])
    ///     .property("version", "1.4.2")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Awaiting it is [`Error::AlreadyQueued`] when one of the players has an open ticket in the
    /// queue, naming it, and nothing is written; [`Error::UnknownQueue`] for a queue that isn't
    /// defined; [`Error::Invalid`] for a party or a property the queue can't take, saying what to
    /// fix; [`Error::Config`] with the `organization` feature and no organization current.
    pub fn join(&self, who: impl Into<Party>) -> PendingJoin {
        PendingJoin {
            queue: self.queue.clone(),
            party: who.into(),
            regions: Vec::new(),
            properties: Map::new(),
        }
    }

    /// `player`'s latest ticket in the queue, open or not; `None` if they never joined it.
    ///
    /// ```no_run
    /// use laravel_matchmaking::prelude::*;
    ///
    /// # async fn example(user: impl Matchable) -> laravel::Result<()> {
    /// if let Some(ticket) = Matchmaking::queue("ranked-2v2").ticket_of(&user).await? {
    ///     println!("{}", ticket.status);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::UnknownQueue`] for a queue that isn't defined; [`Error::Config`] with the
    /// `organization` feature and no organization current.
    pub async fn ticket_of<M: Matchable>(&self, player: &M) -> laravel::Result<Option<Ticket>> {
        self.latest(&player_id(player)).await
    }

    /// [`ticket_of`](Self::ticket_of) by the player's id.
    pub(crate) async fn latest(&self, player: &str) -> laravel::Result<Option<Ticket>> {
        Queues::current().await?.get(&self.queue)?;
        let organization_id = current_organization("Matchmaking::queue(..).ticket_of(..)")?;
        let latest = TicketRow::query()
            .filter(
                TicketRow::organization_id.eq(organization_id)
                    & TicketRow::queue.eq(self.queue.as_str())
                    & TicketRow::player_id.eq(player),
            )
            .order_by(TicketRow::created_at.desc())
            .order_by(TicketRow::id.desc())
            .value(TicketRow::ticket_id)
            .await?;
        match latest {
            Some(ticket) => Ticket::find(ticket).await,
            None => Ok(None),
        }
    }
}

/// A ticket to write: give it regions and properties, then `.await` it for the [`Ticket`].
/// [`Matchmaking::join`] starts one.
///
/// ```no_run
/// use laravel_matchmaking::prelude::*;
///
/// # async fn example(user: impl Matchable) -> laravel::Result<()> {
/// let ticket = Matchmaking::queue("ranked-2v2")
///     .join(&user)
///     .regions(["eu"])
///     .property("version", "1.4.2")
///     .property("maps", ["dust", "inferno"])
///     .await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq)]
#[must_use = "a ticket is written when its join is awaited"]
pub struct PendingJoin {
    queue: String,
    party: Party,
    regions: Vec<String>,
    properties: Map<String, Value>,
}

impl PendingJoin {
    /// The regions the ticket plays in, in its order of preference, such as `["eu", "us-east"]`:
    /// up to 16 of `a-z`, `0-9`, `-`, `_` and `.`. Its matchup's tickets share one of them; a
    /// ticket without regions takes any.
    ///
    /// ```
    /// # fn example(join: laravel_matchmaking::PendingJoin) {
    /// let join = join.regions(["eu", "us-east"]);
    /// # }
    /// ```
    pub fn regions<R: Into<String>>(mut self, regions: impl IntoIterator<Item = R>) -> Self {
        self.regions.extend(regions.into_iter().map(Into::into));
        self
    }

    /// The ticket's property `key`, such as the game's version, which the queue's rules read: a
    /// rule's property is required. Up to 32, in 4 KB of JSON.
    ///
    /// ```
    /// # fn example(join: laravel_matchmaking::PendingJoin) {
    /// let join = join.property("version", "1.4.2").property("maps", ["dust", "inferno"]);
    /// # }
    /// ```
    pub fn property(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.properties.insert(key.into(), value.into());
        self
    }

    /// The party's players, sorted, and the regions once each; or what to fix.
    fn check(&self, queue: &Queue) -> Result<(Vec<String>, Vec<String>), Error> {
        let call = format!("Matchmaking::queue({:?}).join(..)", queue.name);
        let players = &self.party.players;
        if players.is_empty() {
            return Err(Error::invalid(
                "That party has no players.",
                format!(
                    "{call} has no players: give a player, or a Party::of([..]) of one or more"
                ),
            ));
        }
        if let Some(player) = players.iter().find(|player| !is_player(player)) {
            return Err(Error::invalid(
                "That player's id isn't valid.",
                format!(
                    "{call} has the player {player:?}: a player's id is its model's key, 1 to 64 characters with no control character and no space at either end"
                ),
            ));
        }
        let sorted: BTreeSet<&String> = players.iter().collect();
        if sorted.len() < players.len() {
            let twice = players
                .iter()
                .enumerate()
                .find(|(i, player)| players[..*i].contains(player))
                .map(|(_, player)| player);
            return Err(Error::invalid(
                "That party has a player twice.",
                format!("{call} has the player {twice:?} twice: give each player once"),
            ));
        }
        let largest = queue.largest_party() as usize;
        if players.len() > largest {
            return Err(Error::invalid(
                "That party is too big for this queue.",
                format!(
                    "{call} has {} players: a party is on one team, of {largest} at most in this queue",
                    players.len()
                ),
            ));
        }

        let mut regions = Vec::new();
        for region in &self.regions {
            if !is_name(region) {
                return Err(Error::invalid(
                    "That region isn't valid.",
                    format!(
                        "{call}.regions(..) has {region:?}: give 1 to 64 of a-z, 0-9, -, _ and ., such as \"eu\""
                    ),
                ));
            }
            if !regions.contains(region) {
                regions.push(region.clone());
            }
        }
        if regions.len() > MOST_REGIONS {
            return Err(Error::invalid(
                "That's too many regions.",
                format!(
                    "{call}.regions(..) has {}: give {MOST_REGIONS} at most",
                    regions.len()
                ),
            ));
        }

        if let Some(key) = self.properties.keys().find(|key| !is_name(key)) {
            return Err(Error::invalid(
                "That property isn't valid.",
                format!(
                    "{call}.property({key:?}, ..): give a key of 1 to 64 of a-z, 0-9, -, _ and ., such as \"version\""
                ),
            ));
        }
        // Deeper than serde_json reads back (128), a ticket would fail every read of its queue.
        if let Some(key) = self
            .properties
            .iter()
            .find_map(|(key, value)| deeper(value, DEEPEST_PROPERTY).then_some(key))
        {
            return Err(Error::invalid(
                format!("That ticket's {key} is nested too deeply."),
                format!(
                    "{call}.property({key:?}, ..) nests lists and objects more than {DEEPEST_PROPERTY} deep: give a flatter value"
                ),
            ));
        }
        let size = Value::Object(self.properties.clone()).to_string().len();
        if self.properties.len() > MOST_PROPERTIES || size > LARGEST_PROPERTIES {
            return Err(Error::invalid(
                "That ticket has too many properties.",
                format!(
                    "{call} has {} properties in {size} bytes of JSON: give {MOST_PROPERTIES} at most, in 4 KB",
                    self.properties.len()
                ),
            ));
        }
        for rule in &queue.rules {
            let Some(key) = rule.property() else {
                continue;
            };
            let value = self.properties.get(key).filter(|value| !value.is_null());
            let Some(value) = value else {
                return Err(Error::invalid(
                    format!("That ticket needs its {key}."),
                    format!(
                        "{call} has no property {key:?}, which the queue's {} reads: add .property({key:?}, ..)",
                        rule.describe()
                    ),
                ));
            };
            if matches!(rule.0, Kind::Overlap(_)) && !is_list(value) {
                return Err(Error::invalid(
                    format!("That ticket's {key} isn't a list."),
                    format!(
                        "{call}.property({key:?}, {value}): the queue's {} needs a list of strings or numbers, such as [\"dust\", \"inferno\"]",
                        rule.describe()
                    ),
                ));
            }
            if let Some(list) = value
                .as_array()
                .filter(|_| matches!(rule.0, Kind::Overlap(_)))
                && list.len() > LONGEST_OVERLAP
            {
                return Err(Error::invalid(
                    format!("That ticket's {key} is too long a list."),
                    format!(
                        "{call}.property({key:?}, ..) has {} elements: the queue's {} compares lists of {LONGEST_OVERLAP} at most",
                        list.len(),
                        rule.describe()
                    ),
                ));
            }
        }

        let mut players = players.clone();
        players.sort();
        Ok((players, regions))
    }
}

/// Whether `player` can be a player's id: 1 to 64 characters, no control character, no space at
/// either end (laravel's input middleware trims strings, so such an id would never match again).
fn is_player(player: &str) -> bool {
    (1..=64).contains(&player.chars().count())
        && !player.contains(char::is_control)
        && player.trim() == player
}

/// Whether `value` nests lists and objects more than `levels` deep.
fn deeper(value: &Value, levels: usize) -> bool {
    match value {
        Value::Array(list) => levels == 0 || list.iter().any(|value| deeper(value, levels - 1)),
        Value::Object(map) => levels == 0 || map.values().any(|value| deeper(value, levels - 1)),
        _ => false,
    }
}

/// Whether `value` is a list an `Overlap` rule can compare: one element or more, each a string or
/// a number.
fn is_list(value: &Value) -> bool {
    value.as_array().is_some_and(|list| {
        !list.is_empty()
            && list
                .iter()
                .all(|element| element.is_string() || element.is_number())
    })
}

/// Writes the ticket: see [`Matchmaking::join`].
impl IntoFuture for PendingJoin {
    type Output = laravel::Result<Ticket>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(join(self))
    }
}

/// The ticket `pending` asks for, written.
async fn join(pending: PendingJoin) -> laravel::Result<Ticket> {
    let queue = Queues::current().await?.get(&pending.queue)?;
    let (players, regions) = pending.check(&queue)?;
    let organization_id = current_organization("Matchmaking::queue(..).join(..)")?;
    let ratings = ratings(organization_id, &queue, &players).await?;
    let rating = ratings.values().sum::<f64>() / ratings.len() as f64;
    // To the microsecond, as every database keeps it, so the ticket answered is the one read back.
    let now = Timestamp::from_microsecond(laravel::now().timestamp().as_microsecond())?;
    let ttl = i64::try_from(queue.ticket_ttl.as_secs())?;
    let (ticket_id, expires_at) = (
        laravel::str::ulid(),
        Timestamp::from_second(now.as_second() + ttl)?,
    );
    let joining = Joining {
        ticket_id,
        organization_id,
        queue: &queue.name,
        hand_off: queue.hand_off.is_some(),
        players: &players,
        ratings: &ratings,
        rating,
        regions: &regions,
        properties: &pending.properties,
        now,
        expires_at,
    };
    // A ticket in the way that can't go on is ended outside the transaction, which holds no lock
    // by then, and the join written again. An ended ticket never opens again, so this ends.
    loop {
        // Boxed: the transaction holds its body inline on the stack in debug builds.
        let written =
            db::transaction_with_attempts(ATTEMPTS, async |_| Box::pin(joining.write()).await)
                .await;
        let Some(blocked) = written
            .as_ref()
            .err()
            .and_then(|error| error.downcast_ref::<Blocked>())
        else {
            break written?;
        };
        match *blocked {
            Blocked::Stale(stale) => {
                db::transaction_with_attempts(ATTEMPTS, async |_| {
                    Box::pin(expire(organization_id, &queue.name, Some(stale), now)).await
                })
                .await?;
            }
            Blocked::Orphaned(matchup) => end_orphaned(organization_id, matchup, now).await?,
        }
    }
    note_work(organization_id).await?;
    Ok(Ticket {
        id: ticket_id,
        organization_id,
        queue: queue.name.clone(),
        status: TicketStatus::Searching,
        reason: None,
        players,
        rating,
        regions,
        properties: pending.properties,
        matchup_id: None,
        team: None,
        created_at: now,
        expires_at,
        ended_at: None,
    })
}

/// Each of `players`' ratings in `queue`: their row's, or the queue's system's start.
async fn ratings(
    organization_id: i64,
    queue: &Queue,
    players: &[String],
) -> laravel::Result<HashMap<String, f64>> {
    let rows = PlayerRating::query()
        .filter(
            PlayerRating::organization_id.eq(organization_id)
                & PlayerRating::queue.eq(queue.name.as_str())
                & PlayerRating::player_id.is_in(players.to_vec()),
        )
        .get()
        .await?;
    let start = queue.ratings.start().rating;
    Ok(players
        .iter()
        .map(|player| {
            let rating = rows
                .iter()
                .find(|row| &row.player_id == player)
                .map_or(start, |row| row.rating);
            (player.clone(), rating)
        })
        .collect())
}

/// Ends matchup `id`, found while its queue had a hand-off it has no longer, as a hand-off that
/// ran out does: its tickets go back to searching at the front, or expire. Its tickets are all
/// past their TTL if it was pruned since.
async fn end_orphaned(organization_id: i64, id: Ulid, now: Timestamp) -> laravel::Result<()> {
    let matchup = Matchup::query()
        .filter(Matchup::id.eq(id) & Matchup::organization_id.eq(organization_id))
        .first()
        .await?;
    if let Some(matchup) = matchup {
        fail(&matchup, now).await?;
        return Ok(());
    }
    TicketRow::query()
        .filter(
            TicketRow::organization_id.eq(organization_id)
                & TicketRow::matchup_id.eq(id)
                & TicketRow::status.eq(TicketStatus::Matched)
                & TicketRow::queued.eq(true),
        )
        .update_values(values! {
            status: TicketStatus::Expired,
            reason: TicketReason::HandOffFailed,
            queued: None::<bool>,
            ended_at: now,
        })
        .await?;
    Ok(())
}

/// One join, checked, and what it writes.
#[derive(Clone, Copy)]
struct Joining<'a> {
    ticket_id: Ulid,
    organization_id: i64,
    queue: &'a str,
    /// Whether the queue has a hand-off.
    hand_off: bool,
    players: &'a [String],
    ratings: &'a HashMap<String, f64>,
    rating: f64,
    regions: &'a [String],
    properties: &'a Map<String, Value>,
    now: Timestamp,
    expires_at: Timestamp,
}

/// The open ticket that rolls a join back, for the join to end and try again.
#[derive(Debug, thiserror::Error)]
enum Blocked {
    /// A searching ticket past its TTL.
    #[error("ticket {0} is past its TTL: expire it, then join again")]
    Stale(Ulid),
    /// A matched ticket of a matchup found while the queue had a hand-off it has no longer.
    #[error("matchup {0} waits for a hand-off its queue no longer has: end it, then join again")]
    Orphaned(Ulid),
}

impl Joining<'_> {
    /// Writes a row per player, in player id order, so two joins that share players take the
    /// unique index's locks in one order. A player with an open ticket keeps their row from being
    /// written: a ticket of theirs whose TTL ran out is `Stale`, one matched for a hand-off the
    /// queue no longer has is `Orphaned`, and any other `AlreadyQueued`, each rolling the
    /// transaction back. The blocking row is read for that player alone, so the locks stay on one
    /// player's rows (MySQL deadlocks a range's locks under many joins at once), and never written
    /// here: every join of a stale party's players held its row's shared lock and deadlocked
    /// upgrading it, which PostgreSQL finds a second later each time.
    async fn write(self) -> laravel::Result<()> {
        let tickets = db::table("matchmaking_tickets");
        for player in self.players {
            let row = values! {
                ticket_id: self.ticket_id,
                organization_id: self.organization_id,
                queue: self.queue,
                player_id: player,
                queued: true,
                status: TicketStatus::Searching,
                size: self.players.len() as u32,
                player_rating: self.ratings[player],
                rating: self.rating,
                regions: Json(self.regions),
                properties: Json(self.properties),
                expires_at: self.expires_at,
                created_at: self.now,
                updated_at: self.now,
            };
            while unscoped(tickets.insert_or_ignore(row.clone())).await? == 0 {
                let open = TicketRow::query()
                    .filter(
                        TicketRow::organization_id.eq(self.organization_id)
                            & TicketRow::queue.eq(self.queue)
                            & TicketRow::player_id.eq(player.as_str())
                            & TicketRow::queued.eq(true),
                    )
                    .shared_lock()
                    .first()
                    .await?;
                // Closed since the insert looked: write the row again.
                let Some(open) = open else { continue };
                if open.status == TicketStatus::Searching && open.expires_at <= self.now {
                    return Err(Blocked::Stale(open.ticket_id).into());
                }
                if open.status == TicketStatus::Matched
                    && !self.hand_off
                    && let Some(matchup) = open.matchup_id
                {
                    return Err(Blocked::Orphaned(matchup).into());
                }
                return Err(Error::AlreadyQueued {
                    queue: self.queue.to_owned(),
                    player: open.player_id,
                    ticket_id: open.ticket_id.to_string(),
                }
                .into());
            }
        }
        Ok(())
    }
}
