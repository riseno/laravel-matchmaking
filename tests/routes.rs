//! The ticket route, `GET {MATCHMAKING_PATH}/tickets/{ticket}`: in the `web` group for the
//! signed-in player, and under `/api` for game clients with a token, with no session.

mod common;

use common::{
    Cluster, Tokens, User, application, assigned, cluster_with, duel, matched, queues, signing_in,
    unscoped, user,
};
use laravel::db::{self, col, values};
use laravel::http::{HeaderValue, Next, Request, Response, middleware};
use laravel::testing::prelude::*;
use laravel_matchmaking::prelude::*;
use serde_json::{Value, json};

/// Tags each response it lets through, to show the provider's middleware runs.
#[middleware]
async fn tagged(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert("x-tagged", HeaderValue::from_static("yes"));
    response
}

/// One app with the web and token routes behind [`tagged`], and `envs`.
async fn app_with(envs: &'static [(&'static str, &'static str)]) -> Cluster {
    cluster_with(1, |url, _| {
        signing_in(application(url).with_envs(envs.iter().copied())).with_providers(|providers| {
            providers.add(
                queues()
                    .routes::<User>()
                    .tokens::<Tokens>()
                    .middleware(tagged),
            );
        })
    })
    .await
}

/// `uri`'s JSON as `player` sees it on the web route.
async fn shown(cluster: &Cluster, uri: &str, player: u64) -> Value {
    let response = cluster
        .app()
        .get(uri)
        .acting_as(&user(player))
        .header("accept", "application/json")
        .await;
    response.assert_ok();
    response.json()
}

#[tokio::test]
async fn a_player_sees_their_own_ticket_and_every_other_id_is_unknown() {
    let cluster = app_with(&[]).await;
    // A whole second: `join` answers the clock's nanoseconds, which the database cuts.
    cluster.travel_to("2026-12-20T09:00:00Z");
    let ticket = duel(&cluster, 1).await;
    let uri = format!("/matchmaking/tickets/{}", ticket.id);
    assert_eq!(
        shown(&cluster, &uri, 1).await,
        json!({ "data": {
            "id": ticket.id,
            "queue": "duel",
            "status": "searching",
            "reason": null,
            "players": ["1"],
            "regions": [],
            "created_at": ticket.created_at,
            "expires_at": ticket.expires_at,
            "matchup": null,
        }})
    );

    let unknown = |id: &str| json!({ "message": "We can't find that ticket.", "error": "unknown_ticket", "ticket_id": id });
    let another = laravel::str::ulid().to_string();
    for (id, player) in [
        (ticket.id.to_string(), 2),
        (another.clone(), 1),
        ("not-a-ticket".to_owned(), 1),
    ] {
        cluster
            .app()
            .get(format!("/matchmaking/tickets/{id}"))
            .acting_as(&user(player))
            .header("accept", "application/json")
            .await
            .assert_not_found()
            .assert_json(unknown(&id));
    }

    cluster
        .app()
        .get(&uri)
        .header("accept", "application/json")
        .await
        .assert_unauthorized();
}

#[tokio::test]
async fn a_matched_ticket_shows_its_matchup_and_once_assigned_each_player_their_own_seat_alone() {
    let cluster = app_with(&[]).await;
    let (a, b) = (duel(&cluster, 1).await, duel(&cluster, 2).await);
    let matchup = matched(&cluster, "duel", &[&a, &b]).await;
    let uri = format!("/matchmaking/tickets/{}", a.id);
    let found = shown(&cluster, &uri, 1).await;
    assert_eq!(found["data"]["status"], "matched");
    assert_eq!(
        found["data"]["matchup"],
        json!({
            "id": matchup,
            "status": "found",
            "region": "eu",
            "teams": [{ "players": ["1"] }, { "players": ["2"] }],
            "connection": null,
            "completed_at": null,
            "seat": null,
        })
    );

    let connection = json!({ "address": "203.0.113.7", "ports": { "game": 7777 } });
    assigned(
        &cluster,
        matchup,
        connection.clone(),
        &[
            ("1", json!({ "token": "seat-of-1" })),
            ("2", json!({ "token": "seat-of-2" })),
        ],
    )
    .await;
    for (ticket, player, own, other) in [
        (&a, 1, "seat-of-1", "seat-of-2"),
        (&b, 2, "seat-of-2", "seat-of-1"),
    ] {
        let response = cluster
            .app()
            .get(format!("/matchmaking/tickets/{}", ticket.id))
            .acting_as(&user(player))
            .await;
        response.assert_ok();
        let body = response.json();
        assert_eq!(body["data"]["status"], "assigned");
        assert_eq!(body["data"]["matchup"]["status"], "assigned");
        assert_eq!(body["data"]["matchup"]["connection"], connection);
        assert_eq!(body["data"]["matchup"]["seat"], json!({ "token": own }));
        assert!(
            !response.text().contains(other),
            "{other} is another player's"
        );
    }

    // A ticket that expired after its matchup's hand-off failed keeps the matchup's id, but shows
    // no matchup.
    let id = a.id;
    cluster
        .on(0, async || {
            unscoped(
                db::table("matchmaking_tickets")
                    .filter(col("ticket_id").eq(id))
                    .update(
                        values! { status: TicketStatus::Expired, reason: TicketReason::HandOffFailed },
                    ),
            )
            .await
            .unwrap();
        })
        .await;
    let expired = shown(&cluster, &uri, 1).await;
    assert_eq!(expired["data"]["reason"], "hand_off_failed");
    assert_eq!(expired["data"]["matchup"], Value::Null);
}

#[tokio::test]
async fn a_game_client_reads_its_ticket_with_a_token_and_gets_no_cookie() {
    let cluster = app_with(&[]).await;
    let ticket = duel(&cluster, 1).await;
    let uri = format!("/api/matchmaking/tickets/{}", ticket.id);
    let response = cluster.app().get(&uri).token("player-1").await;
    response
        .assert_ok()
        .assert_header("x-tagged", "yes")
        .assert_header_missing("set-cookie");
    assert_eq!(response.json()["data"]["id"], json!(ticket.id));

    // The web route starts a session; the token route never does.
    cluster
        .app()
        .get(format!("/matchmaking/tickets/{}", ticket.id))
        .acting_as(&user(1))
        .await
        .assert_ok()
        .assert_header_contains("set-cookie", "session");

    cluster
        .app()
        .get(&uri)
        .token("player-2")
        .await
        .assert_not_found()
        .assert_json(json!({ "error": "unknown_ticket" }));
    for token in [None, Some("not-a-token")] {
        let request = cluster.app().get(&uri).header("accept", "application/json");
        let request = match token {
            Some(token) => request.token(token),
            None => request,
        };
        request.await.assert_unauthorized();
    }
}

#[tokio::test]
async fn matchmaking_path_moves_both_routes() {
    let cluster = app_with(&[("MATCHMAKING_PATH", "/play")]).await;
    let ticket = duel(&cluster, 1).await;
    shown(&cluster, &format!("/play/tickets/{}", ticket.id), 1).await;
    cluster
        .app()
        .get(format!("/api/play/tickets/{}", ticket.id))
        .token("player-1")
        .await
        .assert_ok();
    cluster
        .app()
        .get(format!("/matchmaking/tickets/{}", ticket.id))
        .acting_as(&user(1))
        .await
        .assert_not_found();
}

#[tokio::test]
async fn route_list_names_both_routes_handler() {
    let cluster = app_with(&[]).await;
    let listed = cluster.app().command("route:list").await;
    listed.assert_successful();
    let routes: Vec<&str> = listed
        .output()
        .lines()
        .filter(|line| line.contains("tickets/{ticket}"))
        .collect();
    assert_eq!(routes.len(), 2, "{}", listed.output());
    for route in routes {
        assert!(
            route.contains("laravel_matchmaking::tickets::show"),
            "{route}"
        );
    }
}
