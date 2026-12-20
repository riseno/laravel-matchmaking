//! The matcher. Each run takes each queue's lease, expires tickets, fails the matchups whose
//! hand-off ran out, retries hand-offs left over, builds matchups around their anchors with the
//! rules, claims their tickets with `ticket::claim`, publishes `MatchFound` and calls the queue's
//! hand-off. Every write is conditional and counted, so runs on many app servers at once never put
//! a ticket in two matchups: the lease only saves them the work.

mod fill;

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use laravel::db::{self, Condition, col, values};
use laravel::str::Ulid;
use laravel::task;
use laravel::time::{SignedDuration, Timestamp};
use serde_json::Value;

use self::fill::{Candidate, Found};
use crate::events::broadcast::tickets_ended;
use crate::events::outbox::{self, Event, OutboxRow};
use crate::integrations::organization::{
    as_tenant, current_organization, idle, note_work, tenants, unscoped,
};
use crate::models::hand_off::DynHandOff;
use crate::models::join::ATTEMPTS;
use crate::models::queue::{Queue, Queues};
use crate::models::ticket::{self, TicketRow};
use crate::{Assignment, Matchup, MatchupStatus, Team, TicketReason, TicketStatus};

/// How long a run holds a queue.
const LEASE: SignedDuration = SignedDuration::from_secs(30);

/// The most searching rows a run reads from a queue.
const MOST_ROWS: u64 = 1_000;

/// The most hand-offs left over that a run retries in a queue.
const MOST_LEFTOVERS: u64 = 100;

/// What a run did, for `matchmaking:match` to say.
#[derive(Default)]
pub(crate) struct Ran {
    /// The queues it ran, one per organization with work in it.
    pub queues: usize,
    /// The queues another run held.
    pub skipped: usize,
    /// The tickets' rows that expired.
    pub expired: u64,
    /// The matchups whose hand-off failed past its timeout.
    pub failed: usize,
    pub found: usize,
    pub assigned: usize,
}

/// One run of every queue at `now`, as `matchmaking:match` runs it every second: each organization
/// with work, as that organization, so its hand-offs and listeners are its own. A queue's error
/// and the listeners' errors don't stop it: once every queue ran, it fails with them, and the
/// events go out again in a minute.
pub(crate) async fn run(now: Timestamp) -> laravel::Result<Ran> {
    let queues = Queues::current().await?.all();
    let mut runner = Runner::at(now);
    for (tenant, noted) in tenants(|| working(&queues, now)).await? {
        let ran = as_tenant(&tenant, || Box::pin(runner.organization(&queues, noted))).await;
        if let Err(error) = ran {
            runner
                .errors
                .push(format!("organization {} failed: {error}", tenant.id));
        }
    }
    let Runner {
        ran,
        mut errors,
        listeners,
        ..
    } = runner;
    if !listeners.is_empty() {
        let listeners: Vec<String> = listeners.iter().map(ToString::to_string).collect();
        errors.push(format!(
            "{} events failed in a listener (matchmaking_outbox.last_error keeps each error): {}",
            listeners.len(),
            listeners.join("; ")
        ));
    }
    if errors.is_empty() {
        return Ok(ran);
    }
    Err(laravel::Error::msg(format!(
        "matchmaking:match ran every queue, and {}",
        errors.join("; and ")
    )))
}

/// The statuses of `queue`'s tickets with work: searching, and matched while a hand-off runs.
fn working_statuses(queue: &Queue) -> Vec<TicketStatus> {
    let mut working = vec![TicketStatus::Searching];
    if queue.hand_off.is_some() {
        working.push(TicketStatus::Matched);
    }
    working
}

/// The organizations with work in the shared database, across all of them: tickets with work in a
/// queue, or events to publish.
async fn working(queues: &[Arc<Queue>], now: Timestamp) -> laravel::Result<Vec<i64>> {
    let mut ids = BTreeSet::new();
    for queue in queues {
        let tickets = TicketRow::queue.eq(queue.name.as_str())
            & TicketRow::status.is_in(working_statuses(queue));
        ids.extend(
            unscoped(
                TicketRow::query()
                    .filter(tickets)
                    .distinct()
                    .pluck(TicketRow::organization_id),
            )
            .await?,
        );
    }
    ids.extend(
        OutboxRow::query()
            .filter(outbox::due(now))
            .distinct()
            .pluck(OutboxRow::organization_id)
            .await?,
    );
    Ok(ids.into_iter().collect())
}

/// Whether `queue` has work in the organization.
async fn has_work(organization_id: i64, queue: &Queue) -> laravel::Result<bool> {
    TicketRow::query()
        .filter(
            TicketRow::organization_id.eq(organization_id)
                & TicketRow::queue.eq(queue.name.as_str())
                & TicketRow::status.is_in(working_statuses(queue)),
        )
        .exists()
        .await
}

/// Whether the organization has work in any of `queues`, or events not published yet.
async fn busy(organization_id: i64, queues: &[Arc<Queue>]) -> laravel::Result<bool> {
    for queue in queues {
        if has_work(organization_id, queue).await? {
            return Ok(true);
        }
    }
    OutboxRow::query()
        .filter(OutboxRow::organization_id.eq(organization_id) & OutboxRow::published_at.is_null())
        .exists()
        .await
}

/// Takes the queue's lease for 30 s as `lease`, if no other run holds it: whether it did.
async fn take(
    organization_id: i64,
    queue: &str,
    lease: &str,
    now: Timestamp,
) -> laravel::Result<bool> {
    let row = col("organization_id").eq(organization_id) & col("queue").eq(queue);
    // `runs + 1` changes the row, so MySQL counts it as PostgreSQL and SQLite do.
    let taken = || {
        db::table("matchmaking_queues")
            .filter(row.clone() & (col("locked_until").is_null() | col("locked_until").le(now)))
            .update(values! {
                runner: lease,
                locked_until: now + LEASE,
                runs: col("runs") + 1,
                last_run_at: now,
            })
    };
    if taken().await? == 1 {
        return Ok(true);
    }
    // The queue's first run writes its row, outside a transaction, so MySQL's lock on a row that's
    // there already ends with the statement.
    let written = db::table("matchmaking_queues")
        .insert_or_ignore(values! { organization_id: organization_id, queue: queue, runs: 0 })
        .await?;
    Ok(written == 1 && taken().await? == 1)
}

/// Gives the queue's lease back, if `lease` still holds it.
async fn release(organization_id: i64, queue: &str, lease: &str) -> laravel::Result<()> {
    db::table("matchmaking_queues")
        .filter(
            col("organization_id").eq(organization_id)
                & col("queue").eq(queue)
                & col("runner").eq(lease),
        )
        .update(values! { locked_until: None::<Timestamp> })
        .await?;
    Ok(())
}

/// The cancelled, expired or claimed ticket that rolls a matchup's transaction back.
#[derive(Debug, thiserror::Error)]
#[error("a ticket of the matchup was cancelled, expired or claimed by another run first")]
struct Taken;

/// A matchup no hand-off holds.
fn free(now: Timestamp) -> Condition {
    Matchup::locked_until.is_null() | Matchup::locked_until.le(now)
}

/// `matchup`'s row, in its organization.
pub(crate) fn of(matchup: &Matchup) -> Condition {
    Matchup::organization_id.eq(matchup.organization_id) & Matchup::id.eq(matchup.id)
}

/// One run, and what it did.
struct Runner {
    now: Timestamp,
    ran: Ran,
    /// The queues' errors.
    errors: Vec<String>,
    /// The listeners' errors.
    listeners: Vec<laravel::Error>,
}

impl Runner {
    fn at(now: Timestamp) -> Self {
        Self {
            now,
            ran: Ran::default(),
            errors: Vec::new(),
            listeners: Vec::new(),
        }
    }

    /// One run of each of `queues` with work in the current organization, under its lease, then
    /// the events earlier runs left there. An organization on the list of those with work, as
    /// `noted`, comes off it if the run left it none.
    async fn organization(
        &mut self,
        queues: &[Arc<Queue>],
        noted: Option<Ulid>,
    ) -> laravel::Result<()> {
        let organization_id = current_organization("matchmaking:match")?;
        for queue in queues {
            if !has_work(organization_id, queue).await? {
                continue;
            }
            let lease = laravel::str::ulid().to_string();
            if !take(organization_id, &queue.name, &lease, self.now).await? {
                self.ran.skipped += 1;
                continue;
            }
            let worked = Box::pin(self.queue(queue, organization_id)).await;
            release(organization_id, &queue.name, &lease).await?;
            match worked {
                Ok(()) => self.ran.queues += 1,
                Err(error) if organization_id == 0 => {
                    self.errors
                        .push(format!("queue {:?} failed: {error}", queue.name));
                }
                Err(error) => self.errors.push(format!(
                    "queue {:?} of organization {organization_id} failed: {error}",
                    queue.name
                )),
            }
        }
        let failed = outbox::publish_due(organization_id).await?;
        self.listeners.extend(failed);
        if let Some(noted) = noted
            && !busy(organization_id, queues).await?
        {
            idle(organization_id, noted).await?;
        }
        Ok(())
    }

    /// One run of `queue` in an organization, under its lease.
    async fn queue(&mut self, queue: &Queue, organization_id: i64) -> laravel::Result<()> {
        let (now, name) = (self.now, queue.name.as_str());
        // In a transaction, so MySQL's deadlock with a cancel of a party is retried.
        self.ran.expired += db::transaction_with_attempts(ATTEMPTS, async |_| {
            Box::pin(ticket::expire(organization_id, name, None, now)).await
        })
        .await?;
        if let Some(hand_off) = &queue.hand_off {
            for matchup in failing(organization_id, name, now).await? {
                self.ran.failed += usize::from(fail(&matchup, now).await?);
            }
            let leftovers = Matchup::query()
                .filter(
                    Matchup::organization_id.eq(organization_id)
                        & Matchup::queue.eq(name)
                        & Matchup::status.eq(MatchupStatus::Found)
                        & Matchup::hand_off_until.gt(now)
                        & free(now),
                )
                .order_by(Matchup::found_at.asc())
                .order_by(Matchup::id.asc())
                .limit(MOST_LEFTOVERS)
                .get()
                .await?;
            for matchup in leftovers {
                self.place(hand_off.as_ref(), matchup).await?;
            }
        }

        let candidates = candidates(organization_id, name, now).await?;
        let mut claimed = Vec::new();
        for found in fill::matchups(queue, &candidates, now) {
            if let Some(matchup) = claim(queue, organization_id, &candidates, &found, now).await? {
                claimed.push(matchup);
            }
        }
        self.ran.found += claimed.len();
        // ponytail: one hand-off after another, each up to its timeout; hand them off at once
        // (`task::map`) if a queue's hand-off is slow and finds many matchups a run.
        for matchup in claimed {
            self.publish(&matchup, Event::Found).await;
            if let Some(hand_off) = &queue.hand_off {
                self.place(hand_off.as_ref(), matchup).await?;
            }
        }
        Ok(())
    }

    /// Calls the hand-off of `matchup` under the matchup's lease, if no other run holds it, bounded
    /// by its `hand_off_until`, and writes its answer. An error is routine (no server was free):
    /// it's kept on the matchup for the next run to try again.
    async fn place(
        &mut self,
        hand_off: &dyn DynHandOff,
        mut matchup: Matchup,
    ) -> laravel::Result<()> {
        let now = laravel::now().timestamp();
        let Some(until) = matchup.hand_off_until else {
            return Ok(());
        };
        let leased = Matchup::query()
            .filter(of(&matchup) & Matchup::status.eq(MatchupStatus::Found) & free(now))
            .increment(Matchup::hand_off_attempts, 1)
            .locked_until(Some(until))
            .await?;
        if leased == 0 {
            return Ok(());
        }
        matchup.hand_off_attempts += 1;
        let answer = task::timeout(until.duration_since(now), hand_off.hand_off(&matchup))
            .await
            .and_then(|answer| answer);
        let refused = match answer {
            Ok(assignment) => {
                let Some(stranger) = assignment
                    .seats
                    .keys()
                    .find(|player| !matchup.players.contains(player))
                else {
                    return self.assign(&matchup, &assignment).await;
                };
                let refused = laravel::Error::msg(format!(
                    "the hand-off gave a seat to player {stranger:?}, who isn't in matchup {}: give seats to the matchup's players only",
                    matchup.id
                ));
                tracing::warn!(matchup = %matchup.id, queue = %matchup.queue, "{refused}");
                refused
            }
            Err(error) => error,
        };
        let error = outbox::cut(&refused);
        Matchup::query()
            .filter(of(&matchup) & Matchup::status.eq(MatchupStatus::Found))
            .update()
            .last_error(Some(error.clone()))
            .locked_until(None::<Timestamp>)
            .await?;
        tracing::debug!(
            matchup = %matchup.id,
            queue = %matchup.queue,
            attempts = matchup.hand_off_attempts,
            "the hand-off of matchup {} failed, and the next run tries again until {until}: {error}",
            matchup.id
        );
        Ok(())
    }

    /// Writes `assignment` of `matchup`: the matchup `assigned`, with its connection and seats,
    /// and every row of its tickets, then publishes `MatchAssigned`. Nothing, if the matchup failed
    /// while its hand-off ran.
    async fn assign(&mut self, matchup: &Matchup, assignment: &Assignment) -> laravel::Result<()> {
        let now = laravel::now().timestamp();
        let rows = matchup.players.len() as u64;
        let assigned = db::transaction_with_attempts(ATTEMPTS, async |_| {
            Box::pin(async {
                let placed = Matchup::query()
                    .filter(of(matchup) & Matchup::status.eq(MatchupStatus::Found))
                    .update()
                    .status(MatchupStatus::Assigned)
                    .connection(Some(&assignment.connection))
                    .seats(&assignment.seats)
                    .assigned_at(Some(now))
                    .locked_until(None::<Timestamp>)
                    .await?;
                let tickets = TicketRow::query()
                    .filter(
                        TicketRow::organization_id.eq(matchup.organization_id)
                            & TicketRow::matchup_id.eq(matchup.id)
                            & TicketRow::status.eq(TicketStatus::Matched),
                    )
                    .update_values(values! {
                        status: TicketStatus::Assigned,
                        queued: None::<bool>,
                        ended_at: now,
                    })
                    .await?;
                if placed != 1 || tickets != rows {
                    return Err(Taken.into());
                }
                outbox::record(matchup.organization_id, matchup.id, Event::Assigned).await
            })
            .await
        })
        .await;
        match assigned {
            Ok(()) => {
                self.ran.assigned += 1;
                self.publish(matchup, Event::Assigned).await;
                Ok(())
            }
            Err(error) if error.is::<Taken>() => {
                tracing::debug!(
                    matchup = %matchup.id,
                    queue = %matchup.queue,
                    "matchup {} failed while its hand-off ran, so its assignment was dropped",
                    matchup.id
                );
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Publishes `event` of `matchup`, keeping a listener's error for the end of the run.
    async fn publish(&mut self, matchup: &Matchup, event: Event) {
        if let Err(error) = outbox::publish(matchup.organization_id, matchup.id, event).await {
            self.listeners.push(error);
        }
    }
}

/// The `found` matchups of a queue whose hand-off ran out: past `hand_off_until`, or with an open
/// ticket past its TTL. A matchup made while the queue had no hand-off closed its tickets, and is
/// final.
async fn failing(
    organization_id: i64,
    queue: &str,
    now: Timestamp,
) -> laravel::Result<Vec<Matchup>> {
    let stale: Vec<Ulid> = TicketRow::query()
        .filter(
            TicketRow::organization_id.eq(organization_id)
                & TicketRow::queue.eq(queue)
                & TicketRow::status.eq(TicketStatus::Matched)
                & TicketRow::queued.eq(true)
                & TicketRow::expires_at.le(now),
        )
        .distinct()
        .pluck(TicketRow::matchup_id)
        .await?
        .into_iter()
        .flatten()
        .collect();
    let mut due = Matchup::hand_off_until.le(now);
    if !stale.is_empty() {
        due |= Matchup::id.is_in(stale);
    }
    Matchup::query()
        .filter(
            Matchup::organization_id.eq(organization_id)
                & Matchup::queue.eq(queue)
                & Matchup::status.eq(MatchupStatus::Found)
                & due,
        )
        .get()
        .await
}

/// Fails `matchup`, if it's still `found`, in one transaction: its tickets past their TTL expire,
/// and the others go back to searching at the front, keeping their wait and their TTL, both with
/// `hand_off_failed`. Whether this call failed it.
pub(crate) async fn fail(matchup: &Matchup, now: Timestamp) -> laravel::Result<bool> {
    let failed = db::transaction_with_attempts(ATTEMPTS, async |_| {
        Box::pin(async {
            let failed = Matchup::query()
                .filter(of(matchup) & Matchup::status.eq(MatchupStatus::Found))
                .update()
                .status(MatchupStatus::Failed)
                .locked_until(None::<Timestamp>)
                .await?;
            if failed == 0 {
                return Ok(None);
            }
            let tickets = || {
                TicketRow::organization_id.eq(matchup.organization_id)
                    & TicketRow::matchup_id.eq(matchup.id)
                    & TicketRow::status.eq(TicketStatus::Matched)
            };
            let expired = TicketRow::query()
                .filter(tickets() & TicketRow::expires_at.le(now))
                .update_values(values! {
                    status: TicketStatus::Expired,
                    reason: TicketReason::HandOffFailed,
                    queued: None::<bool>,
                    ended_at: now,
                })
                .await?;
            let back = TicketRow::query()
                .filter(tickets())
                .update_values(values! {
                    status: TicketStatus::Searching,
                    reason: TicketReason::HandOffFailed,
                    matchup_id: None::<Ulid>,
                    team: None::<u32>,
                    matched_at: None::<Timestamp>,
                })
                .await?;
            Ok(Some((expired, back)))
        })
        .await
    })
    .await?;
    let Some((expired, back)) = failed else {
        return Ok(false);
    };
    if back > 0 {
        note_work(matchup.organization_id).await?;
    }
    tickets_ended(matchup.organization_id, &matchup.tickets).await;
    tracing::warn!(
        matchup = %matchup.id,
        queue = %matchup.queue,
        attempts = matchup.hand_off_attempts,
        "the hand-off of matchup {} failed until its timeout, so its players went back to searching at the front ({back} of them), or expired with their ticket's TTL ({expired}). Its last error: {}",
        matchup.id,
        matchup.last_error.as_deref().unwrap_or("none")
    );
    Ok(true)
}

/// Up to 1,000 of a queue's searching rows, the longest-waiting first, as tickets. A ticket
/// whose rows the limit cut waits for the next run.
async fn candidates(
    organization_id: i64,
    queue: &str,
    now: Timestamp,
) -> laravel::Result<Vec<Candidate>> {
    let rows = TicketRow::query()
        .filter(
            TicketRow::organization_id.eq(organization_id)
                & TicketRow::queue.eq(queue)
                & TicketRow::status.eq(TicketStatus::Searching)
                & TicketRow::expires_at.gt(now),
        )
        .order_by(TicketRow::created_at.asc())
        .order_by(TicketRow::id.asc())
        .limit(MOST_ROWS)
        .get()
        .await?;
    let (mut tickets, mut sizes, mut places) = (Vec::new(), Vec::new(), HashMap::new());
    for row in rows {
        let i = *places.entry(row.ticket_id).or_insert_with(|| {
            sizes.push(row.size);
            tickets.push(Candidate {
                id: row.ticket_id,
                players: Vec::new(),
                rating: row.rating,
                regions: row.regions.0.clone(),
                properties: row.properties.0.clone(),
                created_at: row.created_at,
            });
            tickets.len() - 1
        });
        tickets[i].players.push((row.player_id, row.player_rating));
    }
    Ok(tickets
        .into_iter()
        .zip(sizes)
        .filter(|(ticket, size)| ticket.players.len() == *size as usize)
        .map(|(ticket, _)| ticket)
        .collect())
}

/// Writes `found` as a matchup and claims its tickets, with its `MatchFound` in the outbox, in one
/// transaction: the matchup, or `None` when a ticket was taken first and it rolled back.
async fn claim(
    queue: &Queue,
    organization_id: i64,
    candidates: &[Candidate],
    found: &Found,
    now: Timestamp,
) -> laravel::Result<Option<Matchup>> {
    let ticket = |i: &usize| &candidates[*i];
    let teams: Vec<Team> = found
        .teams
        .iter()
        .map(|team| {
            let players: Vec<&(String, f64)> =
                team.iter().flat_map(|i| &ticket(i).players).collect();
            Team {
                rating: players.iter().map(|(_, rating)| rating).sum::<f64>()
                    / players.len() as f64,
                players: players
                    .into_iter()
                    .map(|(player, _)| player.clone())
                    .collect(),
            }
        })
        .collect();
    let players: Vec<String> = teams.iter().flat_map(|team| team.players.clone()).collect();
    let tickets: Vec<Ulid> = found.tickets.iter().map(|i| ticket(i).id).collect();
    let team_tickets: Vec<Vec<Ulid>> = found
        .teams
        .iter()
        .map(|team| team.iter().map(|i| ticket(i).id).collect())
        .collect();
    let id = laravel::str::ulid();
    let timeout = SignedDuration::from_secs(i64::try_from(queue.hand_off_timeout.as_secs())?);
    let hand_off_until = queue.hand_off.is_some().then(|| now + timeout);
    let claimed = db::transaction_with_attempts(ATTEMPTS, async |_| {
        Box::pin(async {
            let matchup = Matchup::create()
                .id(id)
                .organization_id(organization_id)
                .queue(&queue.name)
                .status(MatchupStatus::Found)
                .region(found.region.clone())
                .teams(&teams)
                .players(&players)
                .tickets(&tickets)
                .properties(Value::Object(found.properties.clone()))
                .hand_off_until(hand_off_until)
                .found_at(now)
                .await?;
            let rows = players.len() as u64;
            if !ticket::claim(
                organization_id,
                &team_tickets,
                rows,
                id,
                queue.hand_off.is_none(),
            )
            .await?
            {
                return Err(Taken.into());
            }
            outbox::record(organization_id, id, Event::Found).await?;
            Ok(matchup)
        })
        .await
    })
    .await;
    match claimed {
        Ok(matchup) => Ok(Some(matchup)),
        Err(error) if error.is::<Taken>() => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::common::{Cluster, ORGANIZATION, cluster, cluster_of, unscoped, user};
    use crate::events::outbox::OutboxRow;
    use crate::{HandOff, Matchmaking, MatchmakingServiceProvider, Party, Queue};

    /// One run of the queue `name` in the tests' organization, now, without its lease: as runs on
    /// two servers whose leases both ran out.
    async fn unleased(name: &str) {
        let queue = Queues::current().await.unwrap().get(name).unwrap();
        let mut runner = Runner::at(laravel::now().timestamp());
        Box::pin(runner.queue(&queue, ORGANIZATION)).await.unwrap();
    }

    /// Asserts that each ticket is in one matchup at most, with every row of it, and no row names
    /// a matchup it isn't in: how many matchups there are.
    async fn whole(cluster: &Cluster) -> usize {
        cluster
            .on(0, async || {
                let rows = unscoped(TicketRow::query().get()).await.unwrap();
                let matchups = unscoped(Matchup::query().get()).await.unwrap();
                let mut seen = HashSet::new();
                for matchup in &matchups {
                    for ticket in matchup.tickets.iter() {
                        assert!(seen.insert(*ticket), "ticket {ticket} is in two matchups");
                    }
                }
                for row in &rows {
                    let matchup = matchups
                        .iter()
                        .find(|matchup| matchup.tickets.contains(&row.ticket_id));
                    assert_eq!(row.matchup_id, matchup.map(|matchup| matchup.id), "{row:?}");
                    let claimed =
                        matches!(row.status, TicketStatus::Matched | TicketStatus::Assigned);
                    assert_eq!(claimed, matchup.is_some(), "{row:?}");
                }
                matchups.len()
            })
            .await
    }

    #[tokio::test]
    async fn runs_that_pass_the_lease_on_several_servers_still_claim_each_ticket_once() {
        let cluster = cluster(4).await;
        for round in 0..5_u64 {
            let players = round * 100;
            cluster
                .race(24, move |i| {
                    let player = players + i as u64;
                    Box::pin(async move {
                        if i % 2 == 0 {
                            Matchmaking::queue("duel").join(&user(player)).await
                        } else {
                            Matchmaking::queue("ranked-2v2")
                                .join(Party::of([&user(player), &user(player + 50)]))
                                .property("version", "1")
                                .await
                        }
                        .unwrap();
                    })
                })
                .await;
            cluster
                .race(8, |i| {
                    Box::pin(unleased(if i % 2 == 0 { "duel" } else { "ranked-2v2" }))
                })
                .await;
        }
        cluster.on(0, async || unleased("duel").await).await;
        cluster.on(0, async || unleased("ranked-2v2").await).await;
        assert_eq!(whole(&cluster).await, 60, "every ticket matched once");
    }

    /// How many calls of a hand-off are running, and the most that ever ran at once.
    #[derive(Default)]
    struct Calls {
        running: AtomicUsize,
        most: AtomicUsize,
    }

    /// A slow hand-off that never finds a server.
    struct Slow(Arc<Calls>);

    impl HandOff for Slow {
        async fn hand_off(&self, _: &Matchup) -> laravel::Result<Assignment> {
            let running = self.0.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.0.most.fetch_max(running, Ordering::SeqCst);
            task::sleep(Duration::from_millis(50)).await;
            self.0.running.fetch_sub(1, Ordering::SeqCst);
            Err(laravel::Error::msg("no server is ready"))
        }
    }

    /// A duel whose hand-off is [`Slow`], counting its calls in `calls`.
    fn slow(calls: &Arc<Calls>) -> MatchmakingServiceProvider {
        MatchmakingServiceProvider::new().queue(
            Queue::define("duel")
                .teams(2, 1)
                .hand_off(Slow(calls.clone())),
        )
    }

    /// A found matchup of a duel between players 1 and 2, its first hand-off failed: on
    /// `cluster`, whose clock stands at 09:00.
    async fn found(cluster: &Cluster) -> Matchup {
        cluster.travel_to("2026-12-20T09:00:00Z");
        cluster
            .on(0, async || {
                Matchmaking::queue("duel").join(&user(1)).await.unwrap();
                Matchmaking::queue("duel").join(&user(2)).await.unwrap();
                unleased("duel").await;
                unscoped(Matchup::query().first()).await.unwrap().unwrap()
            })
            .await
    }

    #[tokio::test]
    async fn a_matchups_hand_off_runs_on_one_server_at_a_time() {
        let calls = Arc::new(Calls::default());
        let cluster = cluster_of(4, slow(&calls)).await;
        found(&cluster).await;
        cluster
            .race(8, |_| {
                Box::pin(async {
                    let queue = Queues::current().await.unwrap().get("duel").unwrap();
                    let matchup = unscoped(Matchup::query().first()).await.unwrap().unwrap();
                    let mut runner = Runner::at(laravel::now().timestamp());
                    let hand_off = queue.hand_off.as_deref().unwrap();
                    runner.place(hand_off, matchup).await.unwrap();
                })
            })
            .await;
        assert_eq!(calls.most.load(Ordering::SeqCst), 1);
        let attempts = cluster
            .on(0, async || {
                unscoped(Matchup::query().first())
                    .await
                    .unwrap()
                    .unwrap()
                    .hand_off_attempts
            })
            .await;
        assert!(attempts >= 2, "{attempts}");
    }

    /// The statuses of the rows of `matchup`'s tickets.
    async fn statuses(cluster: &Cluster, matchup: &Matchup) -> Vec<TicketStatus> {
        let tickets = matchup.tickets.0.clone();
        cluster
            .on(0, async || {
                unscoped(
                    TicketRow::query()
                        .filter(TicketRow::ticket_id.is_in(tickets))
                        .pluck(TicketRow::status),
                )
                .await
                .unwrap()
            })
            .await
    }

    #[tokio::test]
    async fn a_matchup_fails_once_however_many_servers_fail_it_at_once() {
        let cluster = cluster_of(4, slow(&Arc::default())).await;
        let matchup = found(&cluster).await;
        cluster.travel_to("2026-12-20T09:00:30Z");
        let now = "2026-12-20T09:00:30Z".parse().unwrap();
        let failed = cluster
            .race(8, move |_| {
                let matchup = matchup.clone();
                Box::pin(async move { fail(&matchup, now).await.unwrap() })
            })
            .await;
        assert_eq!(failed.iter().filter(|&&failed| failed).count(), 1);
    }

    #[tokio::test]
    async fn an_assignment_racing_its_matchups_failure_ends_one_way_or_the_other() {
        let (mut assigned, mut failed) = (0, 0);
        for round in 0..12_u64 {
            let cluster = cluster_of(2, slow(&Arc::default())).await;
            let matchup = found(&cluster).await;
            // A connection open on the second server too, so neither side waits for one.
            cluster
                .on(1, async || {
                    unscoped(Matchup::query().first()).await.unwrap()
                })
                .await;
            let now: Timestamp = "2026-12-20T09:00:30Z".parse().unwrap();
            let assignment = Assignment::new(serde_json::json!({ "host": "1" }));
            // A head start for one side in two rounds of three.
            let (assign_after, fail_after) = match round % 3 {
                0 => (0, 10),
                1 => (10, 0),
                _ => (0, 0),
            };
            let _ = tokio::join!(
                cluster.on(0, async || {
                    tokio::time::sleep(Duration::from_millis(assign_after)).await;
                    Runner::at(now).assign(&matchup, &assignment).await.unwrap();
                }),
                cluster.on(1, async || {
                    tokio::time::sleep(Duration::from_millis(fail_after)).await;
                    fail(&matchup, now).await.unwrap();
                }),
            );
            let id = matchup.id;
            let after = cluster
                .on(0, async || {
                    unscoped(Matchup::query().find(id)).await.unwrap().unwrap()
                })
                .await;
            let rows = statuses(&cluster, &matchup).await;
            match after.status {
                MatchupStatus::Assigned => {
                    assert_eq!(rows, [TicketStatus::Assigned; 2]);
                    assigned += 1;
                }
                MatchupStatus::Failed => {
                    assert_eq!(rows, [TicketStatus::Searching; 2]);
                    let events = cluster
                        .on(0, async || {
                            unscoped(OutboxRow::query().pluck(OutboxRow::event))
                                .await
                                .unwrap()
                        })
                        .await;
                    assert_eq!(events, [Event::Found], "no MatchAssigned");
                    failed += 1;
                }
                MatchupStatus::Found => panic!("neither won"),
            }
        }
        assert!(
            assigned > 0 && failed > 0,
            "{assigned} assigned, {failed} failed"
        );
    }
}
