# laravel-matchmaking

Matchmaking for [Laravel Rust](https://github.com/laravel/rust-framework): queues defined in code,
players and parties that join them with one open ticket each on any number of app servers, a
matcher that builds matchups by skill rating, region and the queue's rules, a hand-off that places
each matchup where it plays, a route and a broadcast that tell the players, and Glicko-2, Elo or
Weng-Lin ratings from match results.

## At a glance

```rust,no_run
# use laravel::Application;
# use laravel::auth::{Authenticatable, RememberToken};
# use laravel::event::{Event, listener};
# use laravel::hash::PasswordHash;
# use laravel::model::model;
# use laravel::time::ToSpan;
# use laravel_matchmaking::prelude::*;
# #[model]
# #[derive(Authenticatable)]
# pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: PasswordHash, #[serde(skip)] pub remember_token: Option<RememberToken> }
# impl Matchable for User {}
# struct PeerToPeer;
# impl HandOff for PeerToPeer {
#     async fn hand_off(&self, _: &Matchup) -> laravel::Result<Assignment> { Ok(Assignment::new(serde_json::json!({}))) }
# }
# async fn example(alice: User, bob: User, carol: User, dave: User, match_id: String) -> laravel::Result<()> {
# Application::configure().with_providers(|providers| {
providers.add(                                                  // src/app.rs; then `laravel migrate`
    MatchmakingServiceProvider::new()
        .queue(
            Queue::define("ranked-2v2")
                .teams(2, 2)
                .rule(Rating::within(100).widen_by(50).every(10.seconds()).up_to(400))
                .rule(Equal::on("version"))
                .hand_off(PeerToPeer),                          // impl HandOff: where a matchup plays
        )
        .routes::<User>()                                       // GET /matchmaking/tickets/{ticket}
        .broadcast(),                                           // TicketUpdated to each player
);
# });
let ticket = Matchmaking::queue("ranked-2v2")
    .join(Party::of([&alice, &bob]))                            // or .join(&alice) alone
    .regions(["eu", "us-east"])
    .property("version", "1.4.2")
    .await?;                                                    // Err(already_queued) if one is in
ticket.cancel().await?;                                         // Err(already_matched) once matched
Ratings::record("ranked-2v2", match_id)                         // a result, applied once per key
    .team([&alice, &bob], 1)
    .team([&carol, &dave], 2)
    .await?;
# Ok(()) }

#[listener]                                                     // the matcher runs every second
async fn assigned(event: Event<MatchAssigned>) -> laravel::Result<()> { /* matchup.connection */ Ok(()) }
```

Every type, error, setting and table is in the [reference](docs/api.md); the design and why is
in [the API sketch](docs/api-sketch.md).

## Contents

- [Install](#install)
- [Define a queue](#define-a-queue)
- [Join a queue](#join-a-queue)
- [Find matchups](#find-matchups)
- [Hand a matchup off](#hand-a-matchup-off)
- [Play on laravel-game-server](#play-on-laravel-game-server)
- [Follow a ticket](#follow-a-ticket)
- [Record a result](#record-a-result)
- [When a call is refused](#when-a-call-is-refused)
- [Keep the tables small](#keep-the-tables-small)
- [Test your app](#test-your-app)
- [Organizations](#organizations)
- [Many app servers at once](#many-app-servers-at-once)
- [Testing the crate](#testing-the-crate)

## Install

```toml
[dependencies]
laravel-matchmaking = "0.1"                 # features: game-server, organization
```

```rust,no_run
# use laravel::Application;
# use laravel_matchmaking::prelude::*;
// src/app.rs
Application::configure().with_providers(|providers| {
    providers.add(MatchmakingServiceProvider::new().queue(Queue::define("duel").teams(2, 1)));
});
// src/models/user.rs
// impl Matchable for User {}
```

Run `laravel migrate` for its tables. A player is any model that implements `Matchable`, with no
methods: its key is the player's id. Every app server must share `APP_KEY`, as a Laravel app's
servers do: the players' seats are stored encrypted with it. The provider schedules
`matchmaking:match` every second and `matchmaking:prune` daily, on every server, so the app's
cron runs `laravel schedule:run` each minute.

## Define a queue

```rust,no_run
# use laravel_matchmaking::prelude::*;
use laravel::time::ToSpan;

let duel = Queue::define("duel").teams(2, 1).ticket_ttl(2.minutes());
let ranked = Queue::define("ranked-2v2")
    .teams(2, 2)
    .rule(Rating::within(100).widen_by(50).every(10.seconds()).up_to(400))
    .rule(Equal::on("version"))
    .ratings(Glicko2::new());
let brawl = Queue::define("brawl").players(4, 8).rule(Overlap::on("maps").optional_after(1.minutes()));
```

- **The shape**: `teams(count, size)` for team play, or `players(min, max)` for a free-for-all.
- **The rules**: a `Rating` window that widens while the longest-waiting ticket waits, an `Equal`
  property, an `Overlap` of lists; `optional_after` drops a rule for a ticket that waited that
  long. A rule's property is required on every ticket. Regions need no rule.
- **The ticket TTL**: 5 minutes unless it's set. **The ratings**: Glicko-2 unless it's `Elo` or
  `WengLin`, for the queue's life: ratings keep the numbers of the system that wrote them, and an
  Elo or Weng-Lin rating never moves under Glicko-2, so a new system takes a new queue name.
  **The hand-off**: none unless it's set, with a `hand_off_timeout` of 30 s.

Boot refuses a queue that can't work, with an error that names it and what to fix:
`Queue::define("q") has .players(4, 2): give 2 ≤ min ≤ max ≤ 100, such as .players(4, 8)`.

## Join a queue

```rust,no_run
# use laravel_matchmaking::prelude::*;
# async fn example<User: Matchable>(user: User, alice: User, bob: User) -> laravel::Result<()> {
let ticket = Matchmaking::queue("duel").join(&user).await?;
let ticket = Matchmaking::queue("ranked-2v2")
    .join(Party::of([&alice, &bob]))
    .regions(["eu", "us-east"])                                 // in order of preference
    .property("version", "1.4.2")
    .await?;
# Ok(()) }
```

- **One open ticket per player per queue**, on any number of app servers: a player who has one is
  `AlreadyQueued`, naming it, and nothing is written. A ticket whose TTL ran out doesn't block:
  the join expires it and writes the new one.
- **A party** is one ticket, matched together, on one team. Its rating is its players' mean, each
  read from their rating in the queue (the system's start for a player with none).
- **Regions** are the ticket's, in order: its matchup's tickets share one. A ticket with none takes
  any.
- A party of no players, a player twice, more than a team, a bad region, a rule's property
  missing, an `Overlap` list of more than 32 elements or a property nested more than 32 deep is
  `Invalid`, with a plain reason for the player and what to fix for the developer.
- **The app decides who joins and what with**: a party is whoever the app puts in it, so build one
  only of players who agreed to play together. Regions and properties are a ticket's pool, so map
  a client's choice onto your own list rather than passing its text on: two players who name a
  region nobody else names are matched only with each other, and in a ranked queue they can trade
  wins. Throttle your join route; each player has one open ticket per queue.

## Find matchups

```rust,no_run
use laravel::event::{Event, listener};
use laravel_matchmaking::MatchFound;

#[listener]
pub async fn found(event: Event<MatchFound>) -> laravel::Result<()> {
    let matchup = &event.matchup;                               // at least once: key by matchup.id
    for team in matchup.teams.iter() { /* team.players, team.rating: its mean */ }
    Ok(())
}
```

`matchmaking:match` runs each queue once a second, on whichever server takes its lease first:

- **Expiry**: tickets past their TTL end `expired` with `no_match`.
- **Matching**: up to 1,000 searching rows a run, the longest-waiting first. Each matchup is built
  around its anchor, the longest-waiting ticket left: the `Rating` window is the anchor's (the
  spread of the matchup's ticket ratings stays inside it), every ticket keeps every rule that
  still applies, and the region is the first of the anchor's regions that every ticket with
  regions has. A fill that stalls takes its last ticket out once and goes on.
- **Teams**: largest party first, then highest rating, each to the team with the lowest total
  that has room; `team.rating` is the team's mean. A free-for-all is a team per ticket, `max`
  players, or `min` or more once no one else fits.
- **`MatchFound`** goes out after the commit, at least once. A listener's error fails the run, so
  `schedule:run` reports it, and the event goes out again a minute later.
- `matchup.properties` has each `Equal`'s value and each `Overlap`'s shared elements, in the
  anchor's order, for the rules that applied.

In a queue without a hand-off, `matched` is final: the listener decides what happens next, and the
players may queue again at once.

## Hand a matchup off

```rust,no_run
# use laravel_matchmaking::prelude::*;
# fn sign(player: &str) -> String { player.to_owned() }
use serde_json::json;

struct PeerToPeer;

impl HandOff for PeerToPeer {
    async fn hand_off(&self, matchup: &Matchup) -> laravel::Result<Assignment> {
        let mut assignment = Assignment::new(json!({ "host": matchup.players[0] }));
        for player in matchup.players.iter() {
            assignment = assignment.seat(player, json!({ "token": sign(player) }));
        }
        Ok(assignment)
    }
}

let duel = Queue::define("duel").teams(2, 1).hand_off(PeerToPeer);
```

The matcher calls the hand-off with each matchup it finds, outside any transaction and under the
matchup's own lease, so one server calls it at a time. Its connection goes to every player, each
seat to its player alone (`matchup.seat(player)`), and `MatchAssigned` fires. A seat for a player
who isn't in the matchup is refused. An error is routine (no server was free): it's kept in
`last_error`, logged at `debug`, and retried each run until the queue's `hand_off_timeout`, when
the matchup fails and its tickets go back to searching at the front, keeping their wait and their
TTL. A ticket still failing when its TTL runs out expires with `hand_off_failed`, "No game server
was free in time." `hand_off_attempts` counts every call, and a call may come twice for one
matchup, so key what it does by `matchup.id`.

A queue may gain or lose its hand-off from one deploy to the next: a matchup found without one
stays final, and players matched for a hand-off the queue no longer has go back to searching, at
the front, as soon as one of them joins again.

## Play on laravel-game-server

With the `game-server` feature, `GameServerHandOff` gets each matchup a match from
[laravel-game-server](https://crates.io/crates/laravel-game-server), and the match's end comes
back: its result rates the players, and an abandoned match hands them back.

```rust,no_run
# #[cfg(feature = "game-server")] fn main() {
# use laravel::Application;
use laravel_game_server::{Fleet, GameServerServiceProvider};
use laravel_matchmaking::prelude::*;

# Application::configure().with_providers(|providers| {
providers.add(GameServerServiceProvider::new().fleet(Fleet::define("eu-ranked").region("eu")));
providers.add(MatchmakingServiceProvider::new().queue(
    Queue::define("ranked-2v2")
        .teams(2, 2)
        .hand_off(GameServerHandOff::new().region("eu").fleet("eu-ranked")),  // .label(k, v) too
));
# });
# }
# #[cfg(not(feature = "game-server"))] fn main() {}
```

- **The allocation** is in the matchup's region, the first its tickets share, or the hand-off's
  `region` when they named none; on its `fleet` and `label`s if it has them; with the teams `1`,
  `2`, .. and `matchup.properties` as the session. Its allocation key is `matchup.id`, so a
  hand-off called again for one matchup gets the same match. The id isn't a secret (the route
  shows it to the matchup's players), so a match the app allocated itself with that key, on other
  teams or with another session, is refused rather than handed to the matchup: never let a caller
  choose an allocation key.
- **The players**: the matchup's `connection` is the allocation, `match_id`, `server_id`,
  `fleet`, `region`, `address`, `ports` and `join_tokens_expire_at`, without the join tokens; each
  player's seat is their own `Seat`, `match_id`, `player`, `address`, `ports`, `token` and
  `expires_at`, which the ticket route shows that player alone, with `Cache-Control: no-store`.
  The match server checks the token with the client crate's `verify_join`.
- **No server ready** is routine: like any hand-off error it's kept in `last_error`, logged at
  `debug` and tried again each run until the queue's `hand_off_timeout`.
- **The result**, `MatchCompleted`, marks the matchup `completed` (`completed_at`, its seats
  dropped, so the route tells a player "you played" from "go and play") and records the players'
  ratings in the matchup's queue, keyed by the match's id, so a second delivery changes nothing.
  A team's place is its best player's. A completed match is never abandoned after.
- **An abandoned match**, `MatchAbandoned` (its server stopped beating or shut down before its
  result), fails the matchup, and each ticket goes back to searching at the front, keeping its wait
  and its TTL, with `hand_off_failed`; a ticket past its TTL, or of a player who queued again since,
  expires with `hand_off_failed`. Each step is conditional, so a second delivery finishes what the
  first left.
- A match that no `GameServerHandOff` placed, as one the app allocates itself, is the app's alone.
- **Your own listeners** on `MatchCompleted` and `MatchAbandoned` run as the match's organization
  with the `organization` feature, and with a database for each organization on its database:
  read central tables, such as your users, with laravel-organization's `central`, as in
  `central(|| User::find(id))`.

## Follow a ticket

```rust,no_run
# use laravel_matchmaking::prelude::*;
# async fn example(user: impl Matchable, ticket: Ticket) -> laravel::Result<()> {
let ticket = Ticket::find(ticket.id).await?;                    // Option<Ticket>, read again
let latest = Matchmaking::queue("duel").ticket_of(&user).await?;    // the player's latest
match ticket.as_ref().map(|ticket| ticket.status) {
    Some(TicketStatus::Searching) => { /* still waiting */ }
    Some(TicketStatus::Expired) => { /* ticket.reason: "No match was found in time." */ }
    _ => {}
}
# Ok(()) }
```

| Status | What it means |
| --- | --- |
| `searching` | Waiting for a matchup; `reason` is `hand_off_failed` if a matchup of it failed |
| `matched` | In a matchup, `matchup_id` and `team` set; final in a queue without a hand-off |
| `assigned` | Its matchup's hand-off placed it: `ticket.matchup()` says where to play, and its status whether it was played |
| `cancelled` | `ticket.cancel()`: only a `searching` ticket; once matched it's `AlreadyMatched` |
| `expired` | Its TTL passed: `reason` is `no_match`, or `hand_off_failed` when no server was free |

A ticket's `reason` says why it was sent back to searching or expired, and it stays once the
ticket is matched again: a ticket `assigned` with `hand_off_failed` had a matchup that failed
first.

| Matchup status | What it means |
| --- | --- |
| `found` | The matcher made it; its hand-off is running, or, in a queue without one, it's final |
| `assigned` | Its hand-off placed it: go and play, with `connection` and your own seat |
| `completed` | With the `game-server` feature, its match's result came: you played. Its seats are gone and `completed_at` is set |
| `failed` | Its hand-off ran out, or its match was abandoned: its tickets went back to searching, or expired |

A cancel of a ticket that ended already answers it as it is, so a retry is `Ok`. `Ticket::find`
and `ticket.cancel()` don't know who's asking: before an app's own route shows or cancels a
ticket, it checks that `ticket.players` has the signed-in player. A ticket id isn't a secret: a
party's `already_queued` names the open ticket of the member who has one.

**Players poll the route.** `.routes::<User>()` serves it in the `web` group for the session's
player; `.tokens::<G>()` serves it again under `/api` for game clients that sign in with a bearer
token through the app's guard `G`, with no session and no cookie.

```rust,no_run
# use laravel::auth::{Authenticatable, RememberToken, RequestGuard};
# use laravel::hash::PasswordHash;
# use laravel::model::model;
# use laravel_matchmaking::prelude::*;
# #[model]
# #[derive(Authenticatable)]
# pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: PasswordHash, #[serde(skip)] pub remember_token: Option<RememberToken> }
# impl Matchable for User {}
# pub struct GameTokens;
# impl RequestGuard for GameTokens {
#     type User = User;
#     async fn user(&self, _: &mut laravel::http::Request) -> laravel::Result<Option<User>> { Ok(None) }
# }
use laravel::http::middleware::Throttle;

let provider = MatchmakingServiceProvider::new()
    .queue(Queue::define("duel").teams(2, 1))
    .routes::<User>()                                           // GET /matchmaking/tickets/{ticket}
    .tokens::<GameTokens>()                                     // GET /api/matchmaking/tickets/{ticket}
    .middleware(Throttle::per_minute(120));                     // in front of both
```

```text
200 {"data": {"id": "01k7..", "queue": "duel", "status": "assigned", "reason": null, "players": ["7"],
              "regions": ["eu"], "created_at": "..", "expires_at": "..",
              "matchup": {"id": "01k7..", "status": "assigned", "region": "eu",
                          "teams": [{"players": ["7"]}, {"players": ["9"]}],
                          "connection": {"address": "203.0.113.7"}, "completed_at": null,
                          "seat": {"token": ".."}}}}
404 {"message": "We can't find that ticket.", "error": "unknown_ticket", "ticket_id": ".."}
```

It answers a ticket only to a player on it, with that player's own seat alone, and
`Cache-Control: no-store`, so no cache keeps the seat; any other id is `404`, so ids can't be
probed. `matchup` is `null` until the ticket is matched, and `connection` and `seat` are `null`
until it's assigned; once its match was played, its `status` is `completed`, with `completed_at`,
and `seat` is `null` again. The teams are their players alone: a team's rating (`Matchup.teams`) is the
app's to show or keep hidden. A guest gets laravel's own `401`.

**Or listen.** With `.broadcast()`, each player gets `TicketUpdated` on
`private-matchmaking.{player}` when their ticket is matched, assigned, sent back to searching or
expired: `{"player": "7", "ticket": ..}`, the route's body without the seat, which the player
then reads from the route. Authorise the channel in the app's channels file, for that player
alone:

```rust,no_run
# use laravel::auth::{Authenticatable, RememberToken};
# use laravel::hash::PasswordHash;
# use laravel::model::model;
# use laravel_matchmaking::prelude::*;
# #[model]
# #[derive(Authenticatable)]
# pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: PasswordHash, #[serde(skip)] pub remember_token: Option<RememberToken> }
# impl Matchable for User {}
// src/routes/channels.rs
use laravel::broadcast::Channels;

pub fn routes(channel: &mut Channels) {
    Matchmaking::channels::<User>(channel);
}
```

Broadcasts go through the queue and carry no seat, so no credential is at rest in a job or in a
log. A broadcast that fails is logged at `warn` and never fails the matcher; a player whose id a
channel name can't hold (outside `A-Z a-z 0-9 _ - = @ , ;`, or with a `.`) polls. Polling is the
baseline: a Pusher-protocol server is needed in production.

## Record a result

```rust,no_run
# use laravel_matchmaking::prelude::*;
# async fn example<User: Matchable>(alice: User, bob: User, carol: User, dave: User) -> laravel::Result<()> {
let rating = Ratings::of(&alice, "ranked-2v2").await?;          // 1,500 until a result
let recorded = Ratings::record("ranked-2v2", "match-01k7")      // the result's key: it applies once
    .team([&alice, &bob], 1)
    .team([&carol, &dave], 2)                                   // .place(&player, n) for a team of one
    .await?;
assert_eq!(recorded.ratings[0].player_id, rating.player_id);    // in the order the result named them
# Ok(()) }
```

One rating per player and queue, updated with [skillratings](https://docs.rs/skillratings):
Glicko-2 (1,500), Elo (1,000) or Weng-Lin (25). A lower place wins and an equal place draws.
Weng-Lin rates every team at once; Glicko-2 and Elo rate each player against every other team as
one opponent, as one rating period for Glicko-2 and the sum of the changes for Elo.

- **A result applies once**: a repeat of its key is `applied: false` with the ratings as they
  are, so an at-least-once event can feed it. Keys and player ids compare exactly on every
  database, MySQL too. Feed it from the game server's result, not from a player's client.
- **Two results of one player at once are both applied**: each locks its players' rating rows in
  player id order.
- No players, a team of none, one team, a player twice, more than 100 players, a place of 0, or a
  key that's empty, over 128 characters or has a control character is `Invalid`, and nothing is
  written.

## When a call is refused

```rust,no_run
# use laravel_matchmaking::prelude::*;
# async fn example(user: impl Matchable) -> laravel::Result<()> {
match Matchmaking::queue("duel").join(&user).await {
    Ok(ticket) => { /* show the player they're searching */ }
    Err(error) if error.is_already_queued() => { /* show them their open ticket */ }
    Err(error) => return Err(error),
}
# Ok(()) }
```

```text
409 {"message": "You're in this queue already.", "error": "already_queued",
     "queue": "duel", "player": "7", "ticket_id": "01K7.."}
```

Each refusal is an `Error` with a check on `laravel::Error` (`is_already_queued()`, ..), a plain
`message()` for the player, and a `code()`. A request that expects JSON gets that body; it's a
client's `4xx`, never reported. Only `Config`, a setup the app must fix, is a `500`.

## Keep the tables small

`matchmaking:prune` runs daily on every server and deletes, in every organization, ticket rows
that ended, matchups, published events and result keys older than `MATCHMAKING_PRUNE_AFTER_DAYS`
(7), 1,000 a statement. Ratings stay. A result key pruned lets that result apply again, so keep
results from arriving later than that.

## Test your app

```rust,no_run
# use laravel_matchmaking::prelude::*;
use laravel_matchmaking::testing;

# async fn example<User: Matchable>(alice: User, bob: User) -> laravel::Result<()> {
Matchmaking::queue("duel").join(&alice).await?;
testing::assert_queued(&alice, "duel").await;
Matchmaking::queue("duel").join(&bob).await?;
testing::run_matcher().await;                                   // one run of every queue, now
testing::assert_matched(&alice, "duel").await;                  // matched or assigned
# Ok(()) }
```

A failed assertion says where the ticket is: `player "1" isn't searching in queue "duel": their
latest ticket, 01.., is matched, in matchup 01.. on team 1`. Move the test's clock to see a rating
window widen or a TTL run out. With the `organization` feature an assertion checks the current
organization, or the one it names:
`testing::assert_queued(&alice, "duel").in_organization(&acme).await`.

## Organizations

With the `organization` feature, each [laravel-organization](https://crates.io/crates/laravel-organization)
organization has its own queues: tickets, matchups, ratings, result keys, leases and events carry
its `organization_id`, every index starts with it, and one player id is a different player in each
organization, with their own open ticket and rating.

- **It fails closed**: every call runs in the current organization, and with none current, as on
  a route without laravel-organization's middleware, it's `Config` (a `500`) naming the call, not
  every organization's. A route takes `IdentifyOrganization`, or `IdentifyOrganization::guests()`
  before sign-in, and a command or job `organization.execute(..)`.
- **The guard**: `Matchup` and `PlayerRating` are `#[belongs_to_organization]`, so laravel-organization
  refuses an app's own query of them that names no organization.
- **The matcher** runs each organization that isn't trashed or suspended as that organization:
  its hand-off, its listeners and their queries see it current, and its failure doesn't stop the
  others. A suspended organization's tickets wait, neither matched nor expired, until it's back.
  `matchmaking:prune` prunes every organization's.
- **The route and the channel** take the organization's middleware. The channel is
  `private-matchmaking.{organization}.{player}`, with the organization's id, and
  `Matchmaking::channels` authorises it only while that organization is current, so the app routes
  its channels behind `IdentifyOrganization` rather than with `routing.channels(..)`:

```rust,no_run
# #[cfg(feature = "organization")] fn main() {
# use laravel::Application;
# use laravel::auth::{Authenticatable, RememberToken};
# use laravel::hash::PasswordHash;
# use laravel::model::model;
# #[model]
# #[derive(Authenticatable)]
# pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: PasswordHash, #[serde(skip)] pub remember_token: Option<RememberToken> }
# impl Matchable for User {}
use laravel::broadcast::Channels;
use laravel_matchmaking::prelude::*;
use laravel_organization::IdentifyOrganization;

# Application::configure().with_providers(|providers| {
providers.add(
    MatchmakingServiceProvider::new()
        .queue(Queue::define("duel").teams(2, 1))
        .routes::<User>()
        .middleware(IdentifyOrganization)
        .broadcast(),
);
# }).with_routing(|routing, _| {
routing.web(|routes| {                                          // POST /broadcasting/auth
    let mut channels = Channels::default();
    Matchmaking::channels::<User>(&mut channels);
    routes.post("/broadcasting/auth", channels).middleware(IdentifyOrganization);
});
# });
# }
# #[cfg(not(feature = "organization"))] fn main() {}
```

**A database for each organization**: with laravel-organization's `DatabasePerOrganization`, each
organization's tables are in its own database, so give it the crate's migrations beside your own:
each `.migrations(..)` adds a set. The provider migrates the central database with them too,
where they stay empty.

```rust,no_run
# #[cfg(feature = "organization")] fn main() {
# use laravel::auth::{Authenticatable, RememberToken};
# use laravel::hash::PasswordHash;
# use laravel::model::model;
# #[model]
# #[derive(Authenticatable)]
# pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: PasswordHash, #[serde(skip)] pub remember_token: Option<RememberToken> }
# impl laravel_organization::HasOrganizations for User {}
use laravel_organization::{DatabasePerOrganization, OrganizationServiceProvider};

# fn organization_migrations() -> laravel::db::Migrations { laravel_matchmaking::migrations() }
let organizations = OrganizationServiceProvider::<User>::new().isolation(
    DatabasePerOrganization::new()
        .migrations(laravel_matchmaking::migrations())
        .migrations(organization_migrations()),                  // your own, such as database/tenant
);
# }
# #[cfg(not(feature = "organization"))] fn main() {}
```

The central database lists the organizations with matchmaking work, so the matcher reaches
their databases alone, each in its own as that organization, not every organization's every
second on every server: a join, and a matchup that sends its tickets back to searching, list their
organization right after their commit (tried twice), and a run that leaves an organization nothing
to do takes it off. A server that dies between a join's commit and that write leaves its ticket
unmatched until its TTL, when the player's next join expires it and lists the organization again.
`matchmaking:prune` goes through every organization matchmaking has been in, and one whose
database fails doesn't keep the others from theirs.

laravel-game-server keeps its tables in the central database, where `GameServerHandOff`
allocates. **Don't use `DatabasePerOrganization` with laravel-game-server 0.1.0**: its
organization guard refuses a match server's registration (`POST /game/servers` is a `500`), and
`FleetKey::issue`, `fleet_key.revoke()` and `game-server:fleet-key` write in the organization's
database. Isolation is one choice for the whole app, so with laravel-game-server 0.1.0 every
organization shares the database. A test that does use a database for each organization issues an
organization's key, or its `testing::ready_server`, on the central database with
`central(|| without_organization_scope(FleetKey::issue("eu-ranked")))` inside the organization,
and revokes one with `central(|| without_organization_scope(key.revoke().now()))`.

## Many app servers at once

Every write is one conditional statement, or rows a unique index admits once, in a transaction:
one open ticket per player is a unique index on the open rows, and a ticket's status moves only
by an `UPDATE` of all its rows from the status it had, counted, so a cancel racing the matcher's
claim ends one way or the other, never half, and no ticket is ever in two matchups. Each queue's
lease only saves the servers work, and a queue whose run fails doesn't keep the others from
theirs. Events go through an outbox, written with the change. Nothing uses a cache lock, which
deadlocks on MySQL's database store. Each server's clock decides when a ticket expires and how
far a window has widened, so keep them on NTP: a server whose clock runs ahead expires tickets
early. The tests race several apps as servers on SQLite, PostgreSQL 16 and MySQL 8.4.

## Testing the crate

```text
cargo test --features laravel/database-sqlite
cargo test --all-features --features laravel/database-sqlite
TEST_DATABASE_URL=postgres://postgres:password@127.0.0.1:5432/matchmaking cargo test --all-features --features laravel/database-postgres --lib --tests
TEST_DATABASE_URL=mysql://root:password@127.0.0.1:3306/matchmaking cargo test --all-features --features laravel/database-mysql --lib --tests
```

Each test makes a database of its own, and with a database for each organization one for each of
its organizations, which the server's user needs permission to do.

MIT licensed.
