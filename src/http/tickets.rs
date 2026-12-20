//! `GET {MATCHMAKING_PATH}/tickets/{ticket}`, the signed-in player's ticket, in the `web` group
//! for `U`, and under `/api` behind `Authenticate::via::<G>()` with no session for `G`.

use laravel::auth::{Authenticatable, Authenticate, Authenticated, RequestGuard};
use laravel::container::Registrar;
use laravel::http::{IntoResponse, Json, MiddlewareGroup, Response};
use laravel::routing::Params;
use serde_json::{Value, json};

use crate::models::player::player_id;
use crate::{Error, Matchable, MatchmakingConfig, Matchup, Ticket, TicketStatus};

/// The route for the signed-in `U`, in the `web` group, behind `middleware`.
pub(crate) fn register<U: Matchable + Authenticatable>(
    app: &mut Registrar,
    middleware: &MiddlewareGroup,
) {
    let (uri, middleware) = (uri(app), middleware.clone());
    app.routing().web(move |route| {
        route.middleware(middleware).group(|route| {
            route.get(&uri, show::<U>);
        });
    });
}

/// The route for `G`'s users, in the `api` group, behind the guard, then `middleware`.
pub(crate) fn register_tokens<G: RequestGuard<User: Matchable>>(
    app: &mut Registrar,
    middleware: &MiddlewareGroup,
) {
    let (uri, middleware) = (uri(app), middleware.clone());
    app.routing().api(move |route| {
        route.middleware(Authenticate::via::<G>()).group(|route| {
            route.middleware(middleware).group(|route| {
                route.get(&uri, show::<G::User>);
            });
        });
    });
}

/// The route's URI, under `MATCHMAKING_PATH`.
fn uri(app: &Registrar) -> String {
    let path = &app.config().section::<MatchmakingConfig>().path;
    format!("{path}/tickets/{{ticket}}")
}

/// `GET {path}/tickets/{ticket}`: the ticket, to a player on it, with its matchup once it's
/// matched and their own seat once it's assigned, which no cache may keep. Any other id, a ULID
/// or not, is `404 unknown_ticket`, so ids can't be probed.
async fn show<U: Matchable + Authenticatable>(
    Params(id): Params<String>,
    Authenticated(player): Authenticated<U>,
) -> laravel::Result<Response> {
    let player = player_id(&player);
    let ticket = match id.parse() {
        Ok(ticket) => Ticket::find(ticket).await?,
        Err(_) => None,
    };
    let ticket = ticket
        .filter(|ticket| ticket.players.contains(&player))
        .ok_or(Error::UnknownTicket { ticket_id: id })?;
    let matchup = ticket.matchup().await?;
    Ok(
        Json(json!({ "data": ticket.shown(matchup.as_ref(), Some(&player)) }))
            .with_header("cache-control", "no-store"),
    )
}

impl Ticket {
    /// The ticket as its players see it: the route's `data`, and the broadcast's `ticket`. While
    /// it's `matched` or `assigned` it has its `matchup`, which is that one, with
    /// `seat_of`'s own seat when it's given; the broadcast gives none. Its teams are their players
    /// alone: a team's rating is the app's to show or keep.
    pub(crate) fn shown(&self, matchup: Option<&Matchup>, seat_of: Option<&str>) -> Value {
        let in_matchup = matches!(self.status, TicketStatus::Matched | TicketStatus::Assigned);
        let matchup = matchup
            .filter(|matchup| in_matchup && self.matchup_id == Some(matchup.id))
            .map(|matchup| {
                let mut shown = json!({
                    "id": matchup.id,
                    "region": matchup.region,
                    "teams": matchup
                        .teams
                        .iter()
                        .map(|team| json!({ "players": team.players }))
                        .collect::<Vec<_>>(),
                    "connection": matchup.connection,
                });
                if let Some(player) = seat_of {
                    shown["seat"] = json!(matchup.seat(player));
                }
                shown
            });
        json!({
            "id": self.id,
            "queue": self.queue,
            "status": self.status,
            "reason": self.reason,
            "players": self.players,
            "regions": self.regions,
            "created_at": self.created_at,
            "expires_at": self.expires_at,
            "matchup": matchup,
        })
    }
}
