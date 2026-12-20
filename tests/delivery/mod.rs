//! Step 4's helpers for the delivery tests: matchups as the matcher leaves them, written with SQL
//! (the matcher is another step's), and the harness's `User` as a player who signs in.

#![allow(dead_code, reason = "each test file uses some of these")]

use std::collections::BTreeMap;

use laravel::auth::{Authenticatable, RequestGuard, UserProvider};
use laravel::db::{self, Json, col, values};
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::http::Request;
use laravel::str::Ulid;
use laravel_matchmaking::prelude::*;
use serde_json::{Value, json};

use crate::common::{Cluster, User, user};

/// A player who signs in: the session guard's, or [`Tokens`]', with no password.
impl Authenticatable for User {
    type Id = u64;

    fn auth_id(&self) -> u64 {
        self.id
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

/// The session guard's players, who need no row: any id is the player of that id.
struct Players;

impl UserProvider for Players {
    type User = User;

    async fn find(&self, id: &u64) -> laravel::Result<Option<User>> {
        Ok(Some(user(*id)))
    }

    async fn find_for_login(&self, _: &str) -> laravel::Result<Option<User>> {
        Ok(None)
    }

    async fn update_password(&self, _: &User, _: &PasswordHash) -> laravel::Result<()> {
        Ok(())
    }

    async fn update_remember_token(&self, _: &User, _: &str) -> laravel::Result<()> {
        Ok(())
    }
}

/// A game client's guard: the bearer token `player-{id}` signs in the player `id`.
pub struct Tokens;

impl RequestGuard for Tokens {
    type User = User;

    async fn user(&self, request: &mut Request) -> laravel::Result<Option<User>> {
        Ok(request
            .bearer_token()
            .and_then(|token| token.strip_prefix("player-"))
            .and_then(|id| id.parse().ok())
            .map(user))
    }
}

/// `app` with the session guard of [`Players`] and the token guard [`Tokens`], as an app that
/// signs its players in has.
pub fn signing_in(app: ApplicationBuilder) -> ApplicationBuilder {
    app.with_auth(|auth, _| {
        auth.session::<Players>();
    })
    .with_services(|app| {
        app.instance(Tokens).instance(Players);
    })
}

/// Puts `tickets` into a new `found` matchup of `queue` in `eu`, a team each, as the matcher's
/// claim leaves them: `matched`, with the matchup, their team and `matched_at`.
pub async fn matched(cluster: &Cluster, queue: &str, tickets: &[&Ticket]) -> Ulid {
    let id = laravel::str::ulid();
    let teams: Vec<Value> = tickets
        .iter()
        .map(|ticket| json!({ "players": ticket.players, "rating": ticket.rating }))
        .collect();
    let players: Vec<&String> = tickets.iter().flat_map(|ticket| &ticket.players).collect();
    let ids: Vec<Ulid> = tickets.iter().map(|ticket| ticket.id).collect();
    let (queue, players) = (queue.to_owned(), json!(players));
    cluster
        .on(0, async move || {
            let now = laravel::now().timestamp();
            db::table("matchmaking_matchups")
                .insert(values! {
                    id: id,
                    queue: queue,
                    status: MatchupStatus::Found,
                    region: "eu",
                    teams: Json(json!(teams)),
                    players: Json(players),
                    tickets: Json(json!(ids)),
                    properties: Json(json!({})),
                    found_at: now,
                    created_at: now,
                    updated_at: now,
                })
                .await
                .unwrap();
            for (team, ticket) in (1_u32..).zip(ids) {
                db::table("matchmaking_tickets")
                    .filter(col("ticket_id").eq(ticket))
                    .update(values! {
                        status: TicketStatus::Matched,
                        matchup_id: id,
                        team: team,
                        matched_at: now,
                    })
                    .await
                    .unwrap();
            }
        })
        .await;
    id
}

/// Places the matchup `id` as its hand-off's assignment leaves it: `assigned` with `connection`
/// and each player's seat, encrypted with the app key, and its tickets `assigned` and closed.
pub async fn assigned(cluster: &Cluster, id: Ulid, connection: Value, seats: &[(&str, Value)]) {
    let seats: BTreeMap<String, Value> = seats
        .iter()
        .map(|(player, seat)| ((*player).to_owned(), seat.clone()))
        .collect();
    cluster
        .on(0, async move || {
            let now = laravel::now().timestamp();
            db::table("matchmaking_matchups")
                .filter(col("id").eq(id))
                .update(values! {
                    status: MatchupStatus::Assigned,
                    connection: Json(connection),
                    seats: laravel::crypt::encrypt(&seats).unwrap(),
                    assigned_at: now,
                })
                .await
                .unwrap();
            db::table("matchmaking_tickets")
                .filter(col("matchup_id").eq(id))
                .update(values! {
                    status: TicketStatus::Assigned,
                    queued: None::<bool>,
                    ended_at: now,
                })
                .await
                .unwrap();
        })
        .await;
}

/// A duel ticket of player `id`.
pub async fn duel(cluster: &Cluster, id: u64) -> Ticket {
    cluster
        .on(0, async || {
            Matchmaking::queue("duel").join(&user(id)).await.unwrap()
        })
        .await
}
