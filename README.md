# laravel-matchmaking

Matchmaking for [Laravel Rust](https://github.com/laravel/rust-framework): queues defined in code,
players and parties that join them with one open ticket each on any number of app servers, a
matcher that builds matchups by skill rating, region and the queue's rules, a hand-off that places
each matchup where it plays, and Glicko-2, Elo or Weng-Lin ratings from match results.

**Pass 1 is in progress.** Built: queues, tickets (join, cancel, status), errors and every table.
Each section marks what a later step of the pass builds.

## At a glance

```rust,no_run
# use laravel::Application;
# use laravel::event::{Event, listener};
# use laravel::time::ToSpan;
# use laravel_matchmaking::prelude::*;
# async fn example<User: Matchable>(alice: User, bob: User) -> laravel::Result<()> {
# Application::configure().with_providers(|providers| {
providers.add(                                                  // src/app.rs; then `laravel migrate`
    MatchmakingServiceProvider::new().queue(
        Queue::define("ranked-2v2")
            .teams(2, 2)
            .rule(Rating::within(100).widen_by(50).every(10.seconds()).up_to(400))
            .rule(Equal::on("version")),
    ),
);
# });
let ticket = Matchmaking::queue("ranked-2v2")
    .join(Party::of([&alice, &bob]))                            // or .join(&alice) alone
    .regions(["eu", "us-east"])
    .property("version", "1.4.2")
    .await?;                                                    // Err(already_queued) if one is in
ticket.cancel().await?;                                         // Err(already_matched) once matched
# Ok(()) }

#[listener]                                                     // the matcher, every second (step 2)
async fn found(event: Event<MatchFound>) -> laravel::Result<()> { /* event.matchup.teams */ Ok(()) }
```

Every type, error, setting and table is in the [reference](docs/api.md); the design of the whole
pass is in [the API sketch](docs/api-sketch.md).

## Contents

- [Install](#install)
- [Define a queue](#define-a-queue)
- [Join a queue](#join-a-queue)
- [Follow a ticket](#follow-a-ticket)
- [Hand a matchup off](#hand-a-matchup-off)
- [Ratings](#ratings)
- [When a call is refused](#when-a-call-is-refused)
- [Test your app](#test-your-app)
- [Many app servers at once](#many-app-servers-at-once)
- [Testing the crate](#testing-the-crate)

## Install

```toml
[dependencies]
laravel-matchmaking = "0.1"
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
servers do: the players' seats are stored encrypted with it.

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
  `WengLin`. **The hand-off**: none unless it's set.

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
  `AlreadyQueued`, naming it, and nothing is written. A ticket whose TTL ran out doesn't block.
- **A party** is one ticket, matched together, on one team. Its rating is its players' mean, each
  read from their rating in the queue (the system's start for a player with none).
- **Regions** are the ticket's, in order: its matchup's tickets share one. A ticket with none takes
  any.
- A party of no players, a player twice, more than a team, a bad region or a rule's property
  missing is `Invalid`, with a plain reason for the player and what to fix for the developer.

## Follow a ticket

```rust,no_run
# use laravel_matchmaking::prelude::*;
# async fn example(user: impl Matchable, ticket: Ticket) -> laravel::Result<()> {
let ticket = Ticket::find(ticket.id).await?;                    // Option<Ticket>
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
| `searching` | Waiting for a matchup |
| `matched` | In a matchup, `matchup_id` and `team` set; final in a queue without a hand-off |
| `assigned` | Its matchup's hand-off placed it (step 2) |
| `cancelled` | `ticket.cancel()`: only a `searching` ticket; once matched it's `AlreadyMatched` |
| `expired` | Its TTL passed: `reason` is `no_match`, or `hand_off_failed` when no server was free |

A cancel of a ticket that ended already answers it as it is, so a retry is `Ok`. The players'
route, `GET /matchmaking/tickets/{ticket}`, and broadcasting are step 4.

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

The matcher (step 2) calls the hand-off with each matchup it finds, outside any transaction: the
connection goes to every player, each seat to its player alone (`matchup.seat(player)`), and
`MatchAssigned` fires. An error is retried until the queue's `hand_off_timeout` (30 s), then the
tickets go back to searching at the front; a ticket still failing when its TTL runs out expires
with `hand_off_failed`. It may be called more than once for a matchup, so key what it does by
`matchup.id`. The `game-server` feature's hand-off, on laravel-game-server, is a later step.

## Ratings

```rust,no_run
# use laravel_matchmaking::prelude::*;
# async fn example<User: Matchable>(alice: User, bob: User, carol: User, dave: User) -> laravel::Result<()> {
let rating = Ratings::of(&alice, "ranked-2v2").await?;          // 1,500 until a result
let recorded = Ratings::record("ranked-2v2", "match-01k7")      // the result's key: it applies once
    .team([&alice, &bob], 1)
    .team([&carol, &dave], 2)
    .await?;
# Ok(()) }
```

Step 3. One rating per player and queue, updated with [skillratings](https://docs.rs/skillratings):
Glicko-2 (1,500), Elo (1,000) or Weng-Lin (25). A result's key applies it once, so an
at-least-once event can feed it; two results of one player at once are both applied.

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

## Test your app

```rust,no_run
# use laravel_matchmaking::prelude::*;
use laravel_matchmaking::testing;

# async fn example<User: Matchable>(alice: User, bob: User) -> laravel::Result<()> {
Matchmaking::queue("duel").join(&alice).await?;
Matchmaking::queue("duel").join(&bob).await?;
testing::run_matcher().await;                                   // one run of every queue (step 2)
testing::assert_matched(&alice, "duel").await;                  // (step 4)
# Ok(()) }
```

## Many app servers at once

Every write is one conditional statement, or rows a unique index admits once, in a transaction:
one open ticket per player is a unique index on the open rows, and a ticket's status moves only
by an `UPDATE` of all its rows from the status it had, so a cancel racing the matcher's claim
ends one way or the other, never half. Nothing uses a cache lock, which deadlocks on MySQL's
database store. The tests race several apps as servers on SQLite, PostgreSQL 16 and MySQL 8.4.

## Testing the crate

```text
cargo test --features laravel/database-sqlite
TEST_DATABASE_URL=postgres://postgres:password@127.0.0.1:5432/matchmaking cargo test --features laravel/database-postgres --lib --tests
TEST_DATABASE_URL=mysql://root:password@127.0.0.1:3306/matchmaking cargo test --features laravel/database-mysql --lib --tests
```

Each test makes a database of its own, which the server's user needs permission to do.

MIT licensed.
