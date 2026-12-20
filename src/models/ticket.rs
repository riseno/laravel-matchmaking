use std::fmt;

use laravel::db::{self, Json, values};
use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::events::broadcast::tickets_ended;
use crate::integrations::organization::current_organization;
use crate::{Error, Matchup};

/// Where a ticket is. `searching` and, in a queue with a hand-off, `matched` are open: the player
/// can't join the queue again until the ticket ends.
///
/// ```
/// use laravel_matchmaking::TicketStatus;
///
/// assert_eq!(TicketStatus::Searching.to_string(), "searching");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TicketStatus {
    /// In the queue, waiting for a matchup.
    Searching,
    /// In a matchup: its hand-off is running, or, in a queue without one, matchmaking is done.
    Matched,
    /// Its matchup's hand-off placed it: the matchup says where to play.
    Assigned,
    /// The player cancelled it while it was searching.
    Cancelled,
    /// Its TTL ran out first; `reason` says why.
    Expired,
}

impl fmt::Display for TicketStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Searching => "searching",
            Self::Matched => "matched",
            Self::Assigned => "assigned",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        })
    }
}

/// Why a ticket was sent back to searching or expired, for the player: [`message`](Self::message)
/// says it in plain words. It stays once the ticket is matched again: an `assigned` ticket with
/// `HandOffFailed` had a matchup that failed first.
///
/// ```
/// use laravel_matchmaking::TicketReason;
///
/// assert_eq!(TicketReason::NoMatch.message(), "No match was found in time.");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TicketReason {
    /// No matchup kept the queue's rules before its TTL ran out.
    NoMatch,
    /// Its matchups were found, but their hand-off kept failing (no server was free) until its TTL
    /// ran out.
    HandOffFailed,
}

impl TicketReason {
    /// What to tell the player, in plain words.
    ///
    /// ```
    /// use laravel_matchmaking::TicketReason;
    ///
    /// assert_eq!(TicketReason::HandOffFailed.message(), "No game server was free in time.");
    /// ```
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::NoMatch => "No match was found in time.",
            Self::HandOffFailed => "No game server was free in time.",
        }
    }
}

/// One player's row of a ticket. A ticket's rows share its `ticket_id` and move together: every
/// change of status is one conditional `UPDATE` of all of them.
#[cfg_attr(
    feature = "organization",
    laravel_organization::belongs_to_organization
)]
#[model(table = "matchmaking_tickets")]
#[derive(Deserialize, PartialEq)]
pub(crate) struct TicketRow {
    pub id: u64,
    pub ticket_id: Ulid,
    #[default]
    pub organization_id: i64,
    pub queue: String,
    pub player_id: String,
    /// `true` while the ticket is open, `NULL` after: the unique index on
    /// `(organization_id, queue, player_id, queued)` is the one open ticket per player per queue.
    pub queued: Option<bool>,
    pub status: TicketStatus,
    pub reason: Option<TicketReason>,
    /// The ticket's players.
    pub size: u32,
    /// This player's rating in the queue when the ticket was written.
    pub player_rating: f64,
    /// The ticket's: the mean of its players'.
    pub rating: f64,
    pub regions: Json<Vec<String>>,
    pub properties: Json<Map<String, Value>>,
    pub matchup_id: Option<Ulid>,
    pub team: Option<u32>,
    pub expires_at: Timestamp,
    pub matched_at: Option<Timestamp>,
    pub ended_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A player's or a party's place in a queue, as its last read found it.
/// [`Matchmaking::join`](crate::Matchmaking::join) writes one; [`Ticket::find`] reads it again.
///
/// ```no_run
/// use laravel_matchmaking::prelude::*;
///
/// # async fn example(user: impl Matchable) -> laravel::Result<()> {
/// let ticket = Matchmaking::queue("ranked-2v2").join(&user).await?;
/// let ticket = Ticket::find(ticket.id).await?.expect("the ticket");
/// match ticket.status {
///     TicketStatus::Searching => { /* still waiting */ }
///     TicketStatus::Matched | TicketStatus::Assigned => { let matchup = ticket.matchup().await?; }
///     TicketStatus::Expired => println!("{}", ticket.reason.map_or("", |reason| reason.message())),
///     _ => {}
/// }
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct Ticket {
    pub id: Ulid,
    /// The organization it belongs to: `0` without the `organization` feature.
    pub organization_id: i64,
    pub queue: String,
    pub status: TicketStatus,
    /// Why it was sent back to searching or expired; kept once it's matched again.
    pub reason: Option<TicketReason>,
    /// Its players' ids, a party's several, in id order.
    pub players: Vec<String>,
    /// The mean of its players' ratings in the queue when it joined.
    pub rating: f64,
    /// The regions it plays in, in its order of preference; none takes any.
    pub regions: Vec<String>,
    pub properties: Map<String, Value>,
    /// The matchup the matcher put it in.
    pub matchup_id: Option<Ulid>,
    /// Its team in the matchup, from 1.
    pub team: Option<u32>,
    /// When it joined: how long it has waited counts from here.
    pub created_at: Timestamp,
    /// When it expires if it's still searching.
    pub expires_at: Timestamp,
    /// When it ended: assigned, cancelled, expired, or matched in a queue without a hand-off.
    pub ended_at: Option<Timestamp>,
}

impl Ticket {
    /// The ticket made of `rows`, one ticket's, in their order.
    pub(crate) fn from_rows(rows: Vec<TicketRow>) -> Option<Self> {
        let first = rows.first()?.clone();
        Some(Self {
            id: first.ticket_id,
            organization_id: first.organization_id,
            queue: first.queue,
            status: first.status,
            reason: first.reason,
            players: rows.into_iter().map(|row| row.player_id).collect(),
            rating: first.rating,
            regions: first.regions.0,
            properties: first.properties.0,
            matchup_id: first.matchup_id,
            team: first.team,
            created_at: first.created_at,
            expires_at: first.expires_at,
            ended_at: first.ended_at,
        })
    }

    /// The ticket `id`, as it is now; `None` if there's none.
    ///
    /// ```no_run
    /// # async fn example(id: laravel::str::Ulid) -> laravel::Result<()> {
    /// if let Some(ticket) = laravel_matchmaking::Ticket::find(id).await? {
    ///     println!("{}", ticket.status);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Config`] with the `organization` feature and no organization current.
    pub async fn find(id: Ulid) -> laravel::Result<Option<Self>> {
        let organization_id = current_organization("Ticket::find(..)")?;
        let rows = TicketRow::query()
            .filter(TicketRow::ticket_id.eq(id) & TicketRow::organization_id.eq(organization_id))
            .order_by(TicketRow::id.asc())
            .get()
            .await?;
        Ok(Self::from_rows(rows))
    }

    /// Takes the ticket out of its queue, if it's still searching, and answers it as it is then:
    /// `cancelled`, or as it was if it had ended already (a cancel that races its TTL, or a
    /// retry, is `Ok`). The player may join again at once.
    ///
    /// ```no_run
    /// use laravel_matchmaking::prelude::*;
    ///
    /// # async fn example(ticket: Ticket) -> laravel::Result<()> {
    /// match ticket.cancel().await {
    ///     Ok(ticket) => println!("{}", ticket.status),
    ///     Err(error) if error.is_already_matched() => { /* too late: send the player to the match */ }
    ///     Err(error) => return Err(error),
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::AlreadyMatched`] while it's `matched` or `assigned`; [`Error::UnknownTicket`] when
    /// it's gone; [`Error::Config`] with the `organization` feature and no organization current.
    pub async fn cancel(&self) -> laravel::Result<Self> {
        let organization_id = current_organization("ticket.cancel()")?;
        // A matched ticket whose hand-off failed goes back to searching: it's cancelled then.
        for _ in 0..3 {
            let now = laravel::now().timestamp();
            TicketRow::query()
                .filter(
                    TicketRow::ticket_id.eq(self.id)
                        & TicketRow::organization_id.eq(organization_id)
                        & TicketRow::status.eq(TicketStatus::Searching),
                )
                .update_values(values! {
                    status: TicketStatus::Cancelled,
                    queued: None::<bool>,
                    ended_at: now,
                })
                .await?;
            let ticket = Self::find(self.id)
                .await?
                .ok_or_else(|| Error::UnknownTicket {
                    ticket_id: self.id.to_string(),
                })?;
            match (ticket.status, ticket.matchup_id) {
                (TicketStatus::Searching, _) => {}
                (TicketStatus::Matched | TicketStatus::Assigned, Some(matchup_id)) => {
                    return Err(Error::AlreadyMatched {
                        ticket_id: ticket.id.to_string(),
                        matchup_id: matchup_id.to_string(),
                    }
                    .into());
                }
                _ => return Ok(ticket),
            }
        }
        Err(laravel::Error::msg(format!(
            "ticket {} went back to searching three times while it was being cancelled: cancel it again",
            self.id
        )))
    }

    /// Its matchup, once the matcher found one.
    ///
    /// ```no_run
    /// # async fn example(ticket: laravel_matchmaking::Ticket) -> laravel::Result<()> {
    /// if let Some(matchup) = ticket.matchup().await? {
    ///     println!("{} teams in {:?}", matchup.teams.len(), matchup.region);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Config`] with the `organization` feature and no organization current.
    pub async fn matchup(&self) -> laravel::Result<Option<Matchup>> {
        let organization_id = current_organization("ticket.matchup()")?;
        let Some(id) = self.matchup_id else {
            return Ok(None);
        };
        Matchup::query()
            .filter(Matchup::id.eq(id) & Matchup::organization_id.eq(organization_id))
            .first()
            .await
    }
}

/// Puts the tickets of `teams` into the matchup `matchup_id`, `matched`, each ticket's rows on its
/// team (from 1): one conditional `UPDATE` per team from `searching`. Run it inside the matchup's
/// transaction, and roll back when it answers `false`: a ticket was cancelled, expired or claimed
/// by another run since it was read, so the counts fell short of `rows`, every row of every
/// ticket. In a queue without a hand-off `matched` is final, so `closes` frees the players.
pub(crate) async fn claim(
    organization_id: i64,
    teams: &[Vec<Ulid>],
    rows: u64,
    matchup_id: Ulid,
    closes: bool,
) -> laravel::Result<bool> {
    let now = laravel::now().timestamp();
    let mut claimed = 0;
    for (team, tickets) in (1_u32..).zip(teams) {
        let mut set = values! {
            status: TicketStatus::Matched,
            matchup_id: matchup_id,
            team: team,
            matched_at: now,
        };
        if closes {
            set = set.set("queued", None::<bool>).set("ended_at", now);
        }
        claimed += TicketRow::query()
            .filter(
                TicketRow::organization_id.eq(organization_id)
                    & TicketRow::ticket_id.is_in(tickets.clone())
                    & TicketRow::status.eq(TicketStatus::Searching),
            )
            .update_values(set)
            .await?;
    }
    Ok(claimed == rows)
}

/// Expires the `searching` tickets of `queue` (only `ticket`, if it names one) whose TTL ran out
/// by `now`, in one statement: `no_match`, unless a failed hand-off of theirs said
/// `hand_off_failed` already. With `.broadcast()`, their players get them, after the commit inside
/// a transaction. How many rows it expired.
pub(crate) async fn expire(
    organization_id: i64,
    queue: &str,
    ticket: Option<Ulid>,
    now: Timestamp,
) -> laravel::Result<u64> {
    let mut stale = TicketRow::organization_id.eq(organization_id)
        & TicketRow::queue.eq(queue)
        & TicketRow::status.eq(TicketStatus::Searching)
        & TicketRow::expires_at.le(now);
    if let Some(ticket) = ticket {
        stale &= TicketRow::ticket_id.eq(ticket);
    }
    let tickets: Vec<Ulid> = TicketRow::query()
        .filter(stale.clone())
        .distinct()
        .pluck(TicketRow::ticket_id)
        .await?;
    if tickets.is_empty() {
        return Ok(0);
    }
    let no_match = TicketReason::NoMatch;
    let expired = TicketRow::query()
        .filter(stale)
        .update_values(values! {
            status: TicketStatus::Expired,
            reason: db::raw!("coalesce(reason, {no_match})"),
            queued: None::<bool>,
            ended_at: now,
        })
        .await?;
    if expired > 0 {
        // A thousand at a time: the broadcast reads their rows with one `IN (..)`.
        for tickets in tickets.chunks(1_000) {
            tickets_ended(organization_id, tickets).await;
        }
    }
    Ok(expired)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use laravel::db;

    use super::*;
    use crate::common::{Busy, Cluster, ORGANIZATION, cluster, cluster_of, error, unscoped, user};
    use crate::models::join::ATTEMPTS;
    use crate::{Matchmaking, MatchmakingError, MatchmakingServiceProvider, Party, Queue};

    /// Claims `teams` for a new matchup in a transaction of its own, rolled back when the claim
    /// falls short: whether it committed.
    async fn claimed(teams: &[Vec<Ulid>], rows: u64, closes: bool) -> bool {
        let matchup = laravel::str::ulid();
        let result = db::transaction_with_attempts(ATTEMPTS, async |_| {
            if claim(ORGANIZATION, teams, rows, matchup, closes).await? {
                Ok(())
            } else {
                Err(laravel::Error::msg("the claim fell short"))
            }
        })
        .await;
        match result {
            Ok(()) => true,
            Err(error) if error.to_string() == "the claim fell short" => false,
            Err(error) => panic!("{error}"),
        }
    }

    /// A duel ticket of player `id`.
    async fn duel(cluster: &Cluster, id: u64) -> Ticket {
        cluster
            .on(0, async || {
                Matchmaking::queue("duel").join(&user(id)).await.unwrap()
            })
            .await
    }

    #[tokio::test]
    async fn a_claim_puts_every_row_of_its_tickets_on_their_teams_or_nothing() {
        // A matched ticket is open in a queue with a hand-off, and closed in one without.
        let cluster = cluster_of(
            1,
            MatchmakingServiceProvider::new()
                .queue(Queue::define("ranked-2v2").teams(2, 2).hand_off(Busy))
                .queue(Queue::define("duel").teams(2, 1)),
        )
        .await;
        let party = cluster
            .on(0, async || {
                Matchmaking::queue("ranked-2v2")
                    .join(Party::of([&user(1), &user(2)]))
                    .property("version", "1")
                    .await
                    .unwrap()
            })
            .await;
        let solo = cluster
            .on(0, async || {
                Matchmaking::queue("ranked-2v2")
                    .join(&user(3))
                    .property("version", "1")
                    .await
                    .unwrap()
            })
            .await;
        let teams = [vec![party.id], vec![solo.id]];
        assert!(
            !cluster
                .on(0, async || claimed(&teams, 4, false).await)
                .await,
            "4 rows asked, 3 there"
        );
        let unchanged = cluster
            .on(0, async || Ticket::find(party.id).await.unwrap().unwrap())
            .await;
        assert_eq!(unchanged.status, TicketStatus::Searching, "rolled back");

        assert!(
            cluster
                .on(0, async || claimed(&teams, 3, false).await)
                .await
        );
        let party = cluster
            .on(0, async || Ticket::find(party.id).await.unwrap().unwrap())
            .await;
        let solo = cluster
            .on(0, async || Ticket::find(solo.id).await.unwrap().unwrap())
            .await;
        assert_eq!((party.status, party.team), (TicketStatus::Matched, Some(1)));
        assert_eq!((solo.status, solo.team), (TicketStatus::Matched, Some(2)));
        assert_eq!(party.matchup_id, solo.matchup_id);
        assert!(party.matchup_id.is_some());
        let again = cluster
            .on(0, async || {
                Matchmaking::queue("ranked-2v2")
                    .join(&user(1))
                    .property("version", "1")
                    .await
                    .unwrap_err()
            })
            .await;
        assert!(
            again.is_already_queued(),
            "a matched ticket is open in a queue with a hand-off"
        );
        assert!(
            !cluster
                .on(0, async || claimed(&teams, 3, false).await)
                .await,
            "claimed once"
        );

        // In a queue without a hand-off, matched is final: the players may queue again.
        let (a, b) = (duel(&cluster, 5).await, duel(&cluster, 6).await);
        assert!(
            cluster
                .on(0, async || claimed(&[vec![a.id], vec![b.id]], 2, true)
                    .await)
                .await
        );
        let ended = cluster
            .on(0, async || Ticket::find(a.id).await.unwrap().unwrap())
            .await;
        assert_eq!(ended.status, TicketStatus::Matched);
        assert!(ended.ended_at.is_some());
        duel(&cluster, 5).await;
    }

    #[tokio::test]
    async fn a_cancel_racing_the_claim_is_already_matched_or_rolls_the_claim_back() {
        let cluster = cluster(2).await;
        let (mut cancelled, mut matched) = (0, 0);
        for round in 0..30_u64 {
            let (a, b) = (
                duel(&cluster, round * 2).await,
                duel(&cluster, round * 2 + 1).await,
            );
            // A head start for one side in two rounds of three; none in the third.
            let (cancel_after, claim_after) = match round % 3 {
                0 => (0, 15),
                1 => (15, 0),
                _ => (0, 0),
            };
            let teams = [vec![a.id], vec![b.id]];
            let (cancel, claim) = tokio::join!(
                cluster.on(0, async || {
                    tokio::time::sleep(Duration::from_millis(cancel_after)).await;
                    a.cancel().await
                }),
                cluster.on(1, async || {
                    tokio::time::sleep(Duration::from_millis(claim_after)).await;
                    claimed(&teams, 2, false).await
                }),
            );
            let other = cluster
                .on(0, async || Ticket::find(b.id).await.unwrap().unwrap())
                .await;
            if claim {
                let refused = cancel.expect_err("the claim committed, so the cancel is too late");
                assert!(
                    matches!(error(&refused), Error::AlreadyMatched { .. }),
                    "{refused}"
                );
                assert_eq!(other.status, TicketStatus::Matched);
                matched += 1;
            } else {
                assert_eq!(cancel.unwrap().status, TicketStatus::Cancelled);
                assert_eq!(
                    other.status,
                    TicketStatus::Searching,
                    "the claim rolled back"
                );
                assert_eq!(other.matchup_id, None);
                cancelled += 1;
            }
        }
        assert!(
            cancelled > 0 && matched > 0,
            "{cancelled} cancelled, {matched} matched"
        );
    }

    #[tokio::test]
    async fn expiry_takes_only_searching_tickets_past_their_ttl_and_keeps_a_hand_off_reason() {
        let cluster = cluster(1).await;
        cluster.travel_to("2026-12-20T09:00:00Z");
        let (old, failed) = (duel(&cluster, 1).await, duel(&cluster, 2).await);
        cluster.travel_to("2026-12-20T09:00:30Z");
        let young = duel(&cluster, 3).await;
        cluster
            .on(0, async || {
                unscoped(
                    TicketRow::query()
                        .filter(TicketRow::ticket_id.eq(failed.id))
                        .update_values(values! { reason: TicketReason::HandOffFailed }),
                )
                .await
                .unwrap();
            })
            .await;
        cluster.travel_to("2026-12-20T09:01:00Z");
        let now: Timestamp = "2026-12-20T09:01:00Z".parse().unwrap();
        let expired = cluster
            .on(0, async || {
                expire(ORGANIZATION, "duel", None, now).await.unwrap()
            })
            .await;
        assert_eq!(expired, 2, "exactly at their TTL");
        let find = |id: Ulid| async move { Ticket::find(id).await.unwrap().unwrap() };
        let (old, failed, young) = cluster
            .on(0, async || {
                (
                    find(old.id).await,
                    find(failed.id).await,
                    find(young.id).await,
                )
            })
            .await;
        assert_eq!(
            (old.status, old.reason),
            (TicketStatus::Expired, Some(TicketReason::NoMatch))
        );
        assert_eq!(
            failed.reason,
            Some(TicketReason::HandOffFailed),
            "its reason stays"
        );
        assert_eq!(old.ended_at, Some(now));
        assert_eq!(young.status, TicketStatus::Searching);
        assert_eq!(
            cluster
                .on(0, async || expire(ORGANIZATION, "duel", None, now)
                    .await
                    .unwrap())
                .await,
            0
        );
    }
}
