//! The `game-server` feature: [`GameServerHandOff`] allocates each matchup a match on
//! laravel-game-server, keyed by the matchup, and that match's `MatchCompleted` and
//! `MatchAbandoned` come back here: the matchup completed and the players' ratings, or their
//! tickets back in the queue.

use std::collections::BTreeMap;

use laravel::container::Registrar;
use laravel::db::{self, values};
use laravel::event::Event;
use laravel::str::Ulid;
use laravel::time::Timestamp;
use laravel_game_server::{GameMatch, GameServers, MatchAbandoned, MatchCompleted, MatchResult};
use serde_json::Value;

use crate::events::broadcast::tickets_ended;
use crate::integrations::organization::{central, current_organization, note_work, unscoped};
use crate::models::matcher::of;
use crate::models::ticket::TicketRow;
use crate::{
    Assignment, HandOff, MatchmakingError, Matchup, MatchupStatus, Ratings, TicketReason,
    TicketStatus,
};

/// A queue's hand-off to laravel-game-server: each matchup gets a match in its region, its teams
/// named `1`, `2`, .. and its agreed properties as the session, allocated with the matchup's id as
/// the allocation key, so a hand-off tried again gets the same match. The matchup's `connection`
/// is the allocation (its match, server, address and ports, without the join tokens), and each
/// player's seat is their `Seat`, with their own join token.
///
/// `NoServerReady` is routine: the matcher logs it at `debug` and tries again on its next run,
/// until the queue's hand-off timeout. When the match server reports the result, the matchup is
/// `completed` and the players' ratings in the queue are recorded once, keyed by the match's id;
/// when the match is abandoned, its tickets go back to searching at the front while their TTL
/// lasts, and expire with `hand_off_failed` after.
///
/// ```no_run
/// use laravel::time::ToSpan;
/// use laravel_game_server::{Fleet, GameServerServiceProvider};
/// use laravel_matchmaking::prelude::*;
///
/// let game_servers = GameServerServiceProvider::new().fleet(Fleet::define("eu-ranked").region("eu"));
/// let matchmaking = MatchmakingServiceProvider::new().queue(
///     Queue::define("ranked-2v2")
///         .teams(2, 2)
///         .hand_off(GameServerHandOff::new())
///         .hand_off_timeout(1.minutes())
///         .ticket_ttl(5.minutes()),
/// );
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[must_use]
pub struct GameServerHandOff {
    region: Option<String>,
    fleet: Option<String>,
    labels: Vec<(String, String)>,
}

impl GameServerHandOff {
    /// A hand-off that allocates in each matchup's region, on any fleet of it.
    ///
    /// ```
    /// let hand_off = laravel_matchmaking::GameServerHandOff::new();
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// The region of the matchups whose tickets named none.
    ///
    /// ```
    /// let hand_off = laravel_matchmaking::GameServerHandOff::new().region("eu");
    /// ```
    pub fn region(mut self, region: impl Into<String>) -> Self {
        self.region = Some(region.into());
        self
    }

    /// Only servers of the fleet `fleet`, which must be of the matchup's region.
    ///
    /// ```
    /// let hand_off = laravel_matchmaking::GameServerHandOff::new().fleet("eu-ranked");
    /// ```
    pub fn fleet(mut self, fleet: impl Into<String>) -> Self {
        self.fleet = Some(fleet.into());
        self
    }

    /// Only servers with the label `key` set to `value`, as laravel-game-server's
    /// `AllocationRequest::label`.
    ///
    /// ```
    /// let hand_off = laravel_matchmaking::GameServerHandOff::new().label("mode", "ranked");
    /// ```
    pub fn label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.push((key.into(), value.into()));
        self
    }
}

impl HandOff for GameServerHandOff {
    /// A match for `matchup` from laravel-game-server, in the matchup's organization.
    ///
    /// ```no_run
    /// use laravel_matchmaking::prelude::*;
    ///
    /// # async fn example(matchup: Matchup) -> laravel::Result<()> {
    /// let assignment = GameServerHandOff::new().hand_off(&matchup).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// laravel-game-server's, such as `NoServerReady` when no server can take it; or a matchup
    /// with no region, from tickets that named none, and no [`region`](Self::region).
    async fn hand_off(&self, matchup: &Matchup) -> laravel::Result<Assignment> {
        let Some(region) = matchup.region.as_deref().or(self.region.as_deref()) else {
            return Err(laravel::Error::msg(format!(
                "matchup {} has no region to allocate a game server in: its tickets named none, so give its queue's hand-off one, such as GameServerHandOff::new().region(\"eu\")",
                matchup.id
            )));
        };
        let teams: Vec<(String, &Vec<String>)> = (1_u32..)
            .zip(matchup.teams.iter())
            .map(|(name, team)| (name.to_string(), &team.players))
            .collect();
        let mut request = GameServers::allocate(region)
            .allocation_key(matchup.id.to_string())
            .session(matchup.properties.clone());
        if let Some(fleet) = &self.fleet {
            request = request.fleet(fleet);
        }
        for (key, value) in &self.labels {
            request = request.label(key, value);
        }
        for (name, players) in &teams {
            request = request.team(name, *players);
        }
        let allocation = central(|| request).await?;
        // The key is the matchup's id, which its players see: laravel-game-server answers a match
        // allocated with it before, for the same players, so one the app allocated with it, on
        // other teams or with another session, isn't this matchup's.
        let game_match = central(|| {
            unscoped(
                GameMatch::query()
                    .filter(
                        GameMatch::organization_id.eq(matchup.organization_id)
                            & GameMatch::id.eq(allocation.match_id),
                    )
                    .first(),
            )
        })
        .await?;
        let ours = game_match.is_some_and(|game_match| {
            game_match.session == matchup.properties
                && game_match
                    .teams
                    .iter()
                    .map(|team| (&team.name, &team.players))
                    .eq(teams.iter().map(|(name, players)| (name, *players)))
        });
        if !ours {
            return Err(laravel::Error::msg(format!(
                "match {} has matchup {}'s id as its allocation key but other teams or another session: the app allocated it with that key itself, so the matchup takes no seat in it",
                allocation.match_id, matchup.id
            )));
        }
        let mut assignment = Assignment::new(serde_json::to_value(&allocation)?);
        for player in matchup.players.iter() {
            if let Some(seat) = allocation.seat(player) {
                assignment = assignment.seat(player, serde_json::to_value(seat)?);
            }
        }
        Ok(assignment)
    }
}

/// The listeners on laravel-game-server's events: the matchup completed and the ratings, or the
/// tickets back.
pub(crate) fn register(app: &mut Registrar) {
    app.events()
        .listen(async |event: Event<MatchCompleted>| {
            completed(&event.game_match, &event.result).await
        })
        .listen(async |event: Event<MatchAbandoned>| abandoned(&event).await);
}

/// The matchup a [`GameServerHandOff`] placed on `game_match`, in the current organization, as
/// laravel-game-server dispatches its events: the one its allocation key names, whose connection
/// is that match. Any other match, the app's own, is `None`.
async fn placed(game_match: &GameMatch) -> laravel::Result<Option<Matchup>> {
    let Some(id) = game_match
        .allocation_key
        .as_deref()
        .and_then(|key| key.parse::<Ulid>().ok())
    else {
        return Ok(None);
    };
    let organization_id = current_organization("laravel-game-server's event")?;
    let matchup = Matchup::query()
        .filter(Matchup::organization_id.eq(organization_id) & Matchup::id.eq(id))
        .first()
        .await?;
    let match_id = game_match.id.to_string();
    Ok(matchup.filter(|matchup| {
        matchup
            .connection
            .as_ref()
            .and_then(|connection| connection["match_id"].as_str())
            == Some(match_id.as_str())
    }))
}

/// Marks `game_match`'s matchup `completed`, dropping its seats, and records `result` in its
/// queue's ratings, once: keyed by the match's id, so a second delivery changes nothing. Each
/// team's place is its best player's.
async fn completed(game_match: &GameMatch, result: &MatchResult) -> laravel::Result<()> {
    let Some(matchup) = placed(game_match).await? else {
        return Ok(());
    };
    Matchup::query()
        .filter(of(&matchup) & Matchup::status.eq(MatchupStatus::Assigned))
        .update()
        .status(MatchupStatus::Completed)
        .completed_at(Some(laravel::now().timestamp()))
        .seats(None::<&BTreeMap<String, Value>>)
        .await?;
    let mut ratings = Ratings::record(&matchup.queue, game_match.id.to_string());
    for team in matchup.teams.iter() {
        let place = result
            .placements
            .iter()
            .filter(|placement| team.players.contains(&placement.player))
            .map(|placement| placement.place)
            .min()
            .ok_or_else(|| {
                laravel::Error::msg(format!(
                    "match {} placed no player of team {:?} of matchup {}, so its ratings can't be recorded",
                    game_match.id, team.players, matchup.id
                ))
            })?;
        ratings.teams.push((team.players.clone(), place));
    }
    match ratings.await {
        Err(error) if error.is_unknown_queue() => {
            tracing::warn!(matchup = %matchup.id, "match {} ended in queue {:?}, which is gone, so its ratings weren't recorded", game_match.id, matchup.queue);
            Ok(())
        }
        recorded => recorded.map(drop),
    }
}

/// Ends the matchup that `event`'s match was, as a hand-off that ran out does: the matchup
/// `failed`, and each ticket back to searching at the front while its TTL lasts, keeping its
/// wait, or `expired` with `hand_off_failed` once it's past, or once a player of it has queued
/// again. Every step is conditional, so a second delivery finishes what the first left.
async fn abandoned(event: &MatchAbandoned) -> laravel::Result<()> {
    let Some(matchup) = placed(&event.game_match)
        .await?
        .filter(|matchup| matchup.status != MatchupStatus::Completed)
    else {
        return Ok(());
    };
    let now = laravel::now().timestamp();
    let failed = Matchup::query()
        .filter(of(&matchup) & Matchup::status.eq(MatchupStatus::Assigned))
        .update()
        .status(MatchupStatus::Failed)
        .last_error(Some(format!(
            "laravel-game-server abandoned match {} ({:?}) before its result",
            event.game_match.id, event.reason
        )))
        .await?;
    let mut back = 0;
    for ticket in matchup.tickets.iter() {
        back += u64::from(reopen(&matchup, *ticket, now).await?);
    }
    // On every delivery, so one whose note failed is noted by the next.
    note_work(matchup.organization_id).await?;
    let expired = TicketRow::query()
        .filter(assigned(&matchup))
        .update_values(values! {
            status: TicketStatus::Expired,
            reason: TicketReason::HandOffFailed,
            ended_at: now,
        })
        .await?;
    tickets_ended(matchup.organization_id, &matchup.tickets).await;
    if failed == 1 {
        tracing::warn!(
            matchup = %matchup.id,
            queue = %matchup.queue,
            "the match of matchup {} was abandoned ({:?}), so its players went back to searching at the front ({back} tickets), or expired ({expired} rows)",
            matchup.id,
            event.reason
        );
    }
    Ok(())
}

/// The rows of `matchup`'s tickets that are still `assigned` to it.
fn assigned(matchup: &Matchup) -> laravel::db::Condition {
    TicketRow::organization_id.eq(matchup.organization_id)
        & TicketRow::matchup_id.eq(matchup.id)
        & TicketRow::status.eq(TicketStatus::Assigned)
}

/// Puts `ticket` of `matchup` back to searching, open again and at the front, if it's still
/// assigned to it and inside its TTL: whether it did. A player of it who queued again since holds
/// the queue's one open ticket, so the statement fails on the unique index and the ticket stays.
async fn reopen(matchup: &Matchup, ticket: Ulid, now: Timestamp) -> laravel::Result<bool> {
    let reopened = TicketRow::query()
        .filter(assigned(matchup) & TicketRow::ticket_id.eq(ticket) & TicketRow::expires_at.gt(now))
        .update_values(values! {
            status: TicketStatus::Searching,
            reason: TicketReason::HandOffFailed,
            queued: true,
            matchup_id: None::<Ulid>,
            team: None::<u32>,
            matched_at: None::<Timestamp>,
            ended_at: None::<Timestamp>,
        })
        .await;
    match reopened {
        Ok(rows) => Ok(rows > 0),
        Err(error) if db::is_unique_violation(&error) => Ok(false),
        Err(error) => Err(error),
    }
}
