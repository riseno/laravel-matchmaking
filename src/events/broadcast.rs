//! With `MatchmakingServiceProvider::broadcast()`, `TicketUpdated` on
//! `private-matchmaking.{player}` when a player's ticket is matched, assigned or ends: the
//! route's body without the seat, which a player reads from the route alone.

use laravel::auth::{Authenticatable, Authenticated};
use laravel::broadcast::{self, Channels};
use laravel::container::Registrar;
use laravel::event::Event;
use laravel::routing::Params;
use laravel::str::Ulid;
use serde_json::json;

use crate::models::player::player_id;
use crate::models::ticket::TicketRow;
use crate::{MatchAssigned, MatchFound, Matchable, Matchmaking, Matchup, Ticket};

/// The broadcast's listeners: a matchup found or assigned, and tickets that ended.
pub(crate) fn register(app: &mut Registrar) {
    app.events()
        .listen(async |event: Event<MatchFound>| matchup_changed(&event.matchup).await)
        .listen(async |event: Event<MatchAssigned>| matchup_changed(&event.matchup).await)
        .listen(async |event: Event<TicketsEnded>| {
            changed(event.organization_id, &event.tickets, None).await;
        });
}

/// Send `matchup`'s tickets to their players.
async fn matchup_changed(matchup: &Matchup) {
    changed(matchup.organization_id, &matchup.tickets, Some(matchup)).await;
}

/// Tickets that ended or went back to searching, for [`tickets_ended`]'s listener, which only
/// `.broadcast()` registers.
#[derive(Event)]
pub(crate) struct TicketsEnded {
    organization_id: i64,
    tickets: Vec<Ulid>,
}

/// Broadcast `tickets` of `organization_id` to their players as they are now, with
/// `.broadcast()`; nothing without it. Inside a transaction it waits for the commit, as an event
/// does. Expiry and a failed hand-off call it.
pub(crate) async fn tickets_ended(organization_id: i64, tickets: &[Ulid]) {
    let ended = TicketsEnded {
        organization_id,
        tickets: tickets.to_vec(),
    };
    if let Err(error) = laravel::event::dispatch(ended).await {
        tracing::warn!("couldn't broadcast the tickets that ended: {error}");
    }
}

/// Send each of `tickets` to its players, as the route shows it then, with `matchup` (the one
/// that changed) if they're in it. Polling is the baseline, so a failure is logged and the event
/// goes on to the app's own listeners.
async fn changed(organization_id: i64, tickets: &[Ulid], matchup: Option<&Matchup>) {
    let rows = TicketRow::query()
        .filter(
            TicketRow::organization_id.eq(organization_id)
                & TicketRow::ticket_id.is_in(tickets.to_vec()),
        )
        .order_by(TicketRow::ticket_id.asc())
        .order_by(TicketRow::id.asc())
        .get()
        .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!("couldn't read the tickets to broadcast: {error}");
            return;
        }
    };
    for rows in rows.chunk_by(|a, b| a.ticket_id == b.ticket_id) {
        let Some(ticket) = Ticket::from_rows(rows.to_vec()) else {
            continue;
        };
        let shown = ticket.shown(matchup, None);
        for player in &ticket.players {
            let sent = broadcast::private(channel(organization_id, player))
                .send(
                    "TicketUpdated",
                    json!({ "player": player, "ticket": shown }),
                )
                .await;
            if let Err(error) = sent {
                tracing::warn!(ticket = %ticket.id, player, "couldn't broadcast the ticket: {error}");
            }
        }
    }
}

/// `player`'s channel: `matchmaking.{player}`, or with the `organization` feature
/// `matchmaking.{organization}.{player}`, as two organizations' players may share an id.
fn channel(organization_id: i64, player: &str) -> String {
    if cfg!(feature = "organization") {
        format!("matchmaking.{organization_id}.{player}")
    } else {
        format!("matchmaking.{player}")
    }
}

impl Matchmaking {
    /// Authorise `private-matchmaking.{player}`, where
    /// [`broadcast()`](crate::MatchmakingServiceProvider::broadcast) sends each player's ticket as
    /// `TicketUpdated`, for that player alone: the signed-in `U` whose id is `{player}`. Call it
    /// in your app's `src/routes/channels.rs`, which `routing.channels(..)` serves at
    /// `POST /broadcasting/auth`.
    ///
    /// ```no_run
    /// # use laravel::auth::{Authenticatable, RememberToken};
    /// # use laravel::hash::PasswordHash;
    /// # use laravel::model::model;
    /// # use laravel_matchmaking::prelude::*;
    /// # #[model]
    /// # #[derive(Authenticatable)]
    /// # pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: PasswordHash, #[serde(skip)] pub remember_token: Option<RememberToken> }
    /// # impl Matchable for User {}
    /// use laravel::broadcast::Channels;
    ///
    /// pub fn routes(channel: &mut Channels) {
    ///     Matchmaking::channels::<User>(channel);
    /// }
    /// ```
    ///
    /// A client listens for `TicketUpdated`, whose payload is `{"player": .., "ticket": ..}`, the
    /// ticket as the route answers it without the seat: once it's `assigned`, the client reads
    /// its seat from the route.
    ///
    /// With the `organization` feature the channel is
    /// `private-matchmaking.{organization}.{player}`, the organization's id, and only while that
    /// organization is current: route the channels behind laravel-organization's
    /// `IdentifyOrganization`, as
    /// `route.post("/broadcasting/auth", channels).middleware(IdentifyOrganization)`.
    pub fn channels<U: Matchable + Authenticatable>(channel: &mut Channels) {
        #[cfg(not(feature = "organization"))]
        channel.private("matchmaking.{player}", own_channel::<U>);
        #[cfg(feature = "organization")]
        channel.private("matchmaking.{organization}.{player}", own_channel::<U>);
    }
}

/// Whether the signed-in player is `{player}`.
#[cfg(not(feature = "organization"))]
async fn own_channel<U: Matchable + Authenticatable>(
    Params(player): Params<String>,
    Authenticated(user): Authenticated<U>,
) -> bool {
    player_id(&user) == player
}

/// Whether the signed-in player is `{player}`, in the current organization, `{organization}`.
#[cfg(feature = "organization")]
async fn own_channel<U: Matchable + Authenticatable>(
    Params((organization, player)): Params<(String, String)>,
    Authenticated(user): Authenticated<U>,
) -> bool {
    player_id(&user) == player
        && crate::integrations::organization::current_organization("Matchmaking::channels")
            .is_ok_and(|current| current.to_string() == organization)
}

#[cfg(test)]
mod tests {
    use laravel::broadcast;
    use serde_json::Value;

    use super::*;
    use crate::common::{ORGANIZATION, cluster_of, queues, user};
    use crate::models::ticket::expire;

    #[tokio::test]
    async fn tickets_that_expire_go_to_their_players_with_broadcast_alone() {
        for (provider, sends) in [(queues().broadcast(), 1), (queues(), 0)] {
            let cluster = cluster_of(1, provider).await;
            cluster.travel_to("2026-12-20T09:00:00Z");
            let ticket = cluster
                .on(0, async || {
                    Matchmaking::queue("duel").join(&user(7)).await.unwrap()
                })
                .await;
            cluster.travel_to("2026-12-20T09:01:00Z");
            let sent = cluster
                .on(0, async || {
                    let fake = broadcast::fake();
                    expire(ORGANIZATION, "duel", None, laravel::now().timestamp())
                        .await
                        .unwrap();
                    expire(
                        ORGANIZATION,
                        "duel",
                        Some(ticket.id),
                        laravel::now().timestamp(),
                    )
                    .await
                    .unwrap();
                    fake.broadcast_named("TicketUpdated")
                })
                .await;
            assert_eq!(sent.len(), sends);
            if let Some(sent) = sent.first() {
                assert_eq!(sent.channels, [crate::common::channel("7")]);
                let ticket = &sent.payload["ticket"];
                assert_eq!(
                    (&ticket["status"], &ticket["reason"], &ticket["matchup"]),
                    (&"expired".into(), &"no_match".into(), &Value::Null)
                );
            }
        }
    }
}
