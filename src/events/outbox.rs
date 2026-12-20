//! The outbox (`matchmaking_outbox`): each matchup's events, written in the transaction that made
//! the change and published after its commit, at least once. A publisher claims a row for a
//! minute, dispatches its event with the matchup read again, and marks it published. A listener's
//! error stays on the row, which goes out again once the minute is over, from whichever run of
//! `matchmaking:match` finds it first.

use std::fmt;

use laravel::db::{self, Condition, values};
use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::{MatchAssigned, MatchFound, Matchup};

/// How long a publisher holds a row while its listeners run, and so how long a failed row waits
/// before it goes out again.
const LEASE: SignedDuration = SignedDuration::from_secs(60);

/// How many rows each run publishes from what earlier runs left.
const DUE_AT_ONCE: u64 = 200;

/// How much of a listener's error a row keeps.
const MOST_ERROR: usize = 1_000;

/// Which of a matchup's events a row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Event {
    /// [`MatchFound`].
    Found,
    /// [`MatchAssigned`].
    Assigned,
}

impl fmt::Display for Event {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Found => "MatchFound",
            Self::Assigned => "MatchAssigned",
        })
    }
}

/// One event of a matchup, published once its `published_at` is set.
#[model(table = "matchmaking_outbox")]
pub(crate) struct OutboxRow {
    pub id: u64,
    /// Its matchup's organization.
    pub organization_id: i64,
    pub matchup_id: Ulid,
    pub event: Event,
    /// How many times a publisher claimed it.
    pub attempts: u64,
    pub locked_until: Option<Timestamp>,
    pub published_at: Option<Timestamp>,
    /// The last listener's error, for the developer.
    pub last_error: Option<String>,
    pub created_at: Timestamp,
}

/// Writes `event` of `matchup_id`, `organization_id`'s, to the outbox, once: call it inside the
/// transaction that made the change, and [`publish`] it after the commit.
pub(crate) async fn record(
    organization_id: i64,
    matchup_id: Ulid,
    event: Event,
) -> laravel::Result<()> {
    db::table("matchmaking_outbox")
        .insert_or_ignore(values! {
            organization_id: organization_id,
            matchup_id: matchup_id,
            event: event,
            attempts: 0,
            created_at: laravel::now().timestamp(),
        })
        .await?;
    Ok(())
}

/// Dispatches `event` of `matchup_id`, `organization_id`'s, if no publisher holds it and it isn't
/// published: claimed for a minute, sent with the matchup as it is now, then marked published. A
/// listener's error stays on the row, which goes out again after the minute, and comes back here
/// as the error. Run it as the organization, so its listeners are.
pub(crate) async fn publish(
    organization_id: i64,
    matchup_id: Ulid,
    event: Event,
) -> laravel::Result<()> {
    let now = laravel::now().timestamp();
    let row = OutboxRow::matchup_id.eq(matchup_id) & OutboxRow::event.eq(event);
    // `attempts + 1` changes the row, so MySQL counts it as PostgreSQL and SQLite do.
    let claimed = OutboxRow::query()
        .filter(row.clone() & due(now))
        .increment(OutboxRow::attempts, 1)
        .locked_until(Some(now + LEASE))
        .await?;
    if claimed == 0 {
        return Ok(());
    }
    // Gone only once it was pruned: there's no one left to tell.
    let matchup = Matchup::query()
        .filter(Matchup::organization_id.eq(organization_id) & Matchup::id.eq(matchup_id))
        .first()
        .await?;
    let sent = match matchup {
        Some(matchup) => match event {
            Event::Found => laravel::event::dispatch(MatchFound { matchup }).await,
            Event::Assigned => laravel::event::dispatch(MatchAssigned { matchup }).await,
        },
        None => Ok(()),
    };
    let published = OutboxRow::query().filter(row);
    match sent {
        Ok(()) => {
            published
                .update()
                .published_at(Some(now))
                .locked_until(None::<Timestamp>)
                .last_error(None::<String>)
                .await?;
            Ok(())
        }
        Err(error) => {
            published.update().last_error(Some(cut(&error))).await?;
            Err(error.context(format!(
                "{event} of matchup {matchup_id} failed in a listener, and goes out again in a minute"
            )))
        }
    }
}

/// Publishes up to 200 of the events earlier runs left in `organization_id`, a dead publisher's or
/// a failed listener's, the oldest first: the errors of the listeners that failed.
pub(crate) async fn publish_due(organization_id: i64) -> laravel::Result<Vec<laravel::Error>> {
    let now = laravel::now().timestamp();
    let due = OutboxRow::query()
        .filter(OutboxRow::organization_id.eq(organization_id) & due(now))
        .order_by(OutboxRow::id.asc())
        .limit(DUE_AT_ONCE)
        .get()
        .await?;
    let mut failed = Vec::new();
    for row in due {
        if let Err(error) = publish(organization_id, row.matchup_id, row.event).await {
            failed.push(error);
        }
    }
    Ok(failed)
}

/// A row to publish: not published, and no publisher holds it.
pub(crate) fn due(now: Timestamp) -> Condition {
    OutboxRow::published_at.is_null()
        & (OutboxRow::locked_until.is_null() | OutboxRow::locked_until.le(now))
}

/// `error` as a row keeps it: one line of 1,000 characters at most.
pub(crate) fn cut(error: &laravel::Error) -> String {
    error
        .to_string()
        .replace(char::is_control, " ")
        .chars()
        .take(MOST_ERROR)
        .collect()
}
