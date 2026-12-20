# API sketch

**The design of pass 1**: the public API, the tables, the HTTP route, the errors, what each call
does and why. Written as the owner's rule 1 asks, before the code, and built in steps; where a
step changed the design, its section says how and why. Where the shipped code differs, the
README and `docs/api.md` win. It is kept as the design record of 0.1.0, not the reference.

laravel-matchmaking is the third of the game back end crates and the glue between them: players
and parties join queues, the matcher puts them into matchups by skill rating and region, and a
hand-off places each matchup where it plays (laravel-game-server with the `game-server` feature,
or the app's own). Ratings update from match results.

## The whole pass in one screen

```rust,ignore
use laravel_matchmaking::prelude::*;

providers.add(                                                       // src/app.rs; then `laravel migrate`
    MatchmakingServiceProvider::new()
        .queue(
            Queue::define("ranked-2v2")
                .teams(2, 2)                                         // two teams of two
                .rule(Rating::within(100).widen_by(50).every(10.seconds()).up_to(400))
                .rule(Equal::on("version"))
                .ticket_ttl(2.minutes())
                .hand_off(PeerToPeer),                               // or the game-server feature's
        )
        .queue(Queue::define("free-for-all").players(4, 8).rule(Overlap::on("maps")))
        .routes::<User>()                                            // GET /matchmaking/tickets/{ticket}
        .broadcast(),                                                // TicketUpdated to each player
);
// impl Matchable for User {}

let ticket = Matchmaking::queue("ranked-2v2").join(&user).await?;   // one line for the common case
let ticket = Matchmaking::queue("ranked-2v2")
    .join(Party::of([&alice, &bob]))                                // a party stays on one team
    .regions(["eu", "us-east"])
    .property("version", "1.4.2")
    .await?;
ticket.cancel().await?;                                              // Err(already_matched) once matched
let ticket = Ticket::find(ticket.id).await?;                         // status: searching .. assigned

#[listener]                                                          // the matcher, every second
async fn found(event: Event<MatchFound>) -> laravel::Result<()> { /* event.matchup.teams */ Ok(()) }
// MatchAssigned { matchup } once its hand-off placed it: matchup.connection, matchup.seat(player)

let rating = Ratings::of(&user, "ranked-2v2").await?;               // Glicko-2 unless the queue says
Ratings::record("ranked-2v2", match_id).team([&alice, &bob], 1).team([&carol, &dave], 2).await?;
```

## Concepts, and only these

| Concept | What it is |
| --- | --- |
| `Queue` | A queue, defined in code: its shape (teams or free-for-all), rules, ticket TTL, rating system and hand-off |
| `Matchmaking` | The facade: `Matchmaking::queue(name)`, a handle with no I/O, to `join` and look up a player's ticket |
| `Matchable` | The trait a player model implements, as Laravel's `Billable`: its key is the player's id |
| `Party` | Several players on one ticket: they're matched together and stay on one team |
| `Ticket` | A player's or a party's place in a queue: status, players, regions, properties, matchup |
| `TicketStatus` | `searching`, `matched`, `assigned`, `cancelled`, `expired` |
| `TicketReason` | Why an expired ticket ended: `no_match` or `hand_off_failed` |
| `Rating`, `Equal`, `Overlap` | The rules: a rating window that widens, equal properties, overlapping lists |
| `Matchup` | A model: the matcher's match: its queue, region, teams, players, status and connection |
| `MatchupStatus` | `found`, `assigned`, `completed` (feature `game-server`: its match's result came), `failed` |
| `HandOff`, `Assignment` | The seam that places a matchup where it plays, and its answer: a connection for everyone, a seat for each player |
| `MatchFound`, `MatchAssigned` | The events: a matchup was found; its hand-off placed it |
| `Ratings`, `PlayerRating` | The ratings facade and a player's rating in a queue |
| `Glicko2`, `Elo`, `WengLin` | A queue's rating system, from the `skillratings` crate |

Left for later (the scope): lobbies, party invites, backfill, latency-based regions, a custom
match function, queue statistics and estimated wait, role rules, leaver penalties, placement
matches, an "Accept match" step.

## Names, and why

- **`Queue::define(name)`**: PlayFab's and Open Match's word, and the scope's. Queues are defined
  in code on the provider, as laravel-leaderboard's boards and laravel-game-server's fleets are:
  a typo is a boot error, not a row.
- **`Matchmaking::queue(name).join(..)`**: one line for the common case. A handle with no I/O,
  as laravel-leaderboard's `Leaderboard::of(name)`: an unknown queue is `UnknownQueue` when
  awaited.
- **`Ticket`**: PlayFab's, Open Match's and Nakama's word for one entry in a queue.
- **`Matchup`**, not `Match`: `match` is a keyword, so a field of that type would be `r#match`,
  and laravel-game-server has `GameMatch` already. The events keep the scope's names.
- **`Matchable`**: the adjective trait of Laravel's `Billable` and `Notifiable`, with an empty
  `impl`. Not `Player`: most game apps have a `Player` model of their own.
- **`PlayerRating`**: `Rating` is the rule's builder, as the scope writes it
  (`Rating::within(100)`).
- **`HandOff`**: the step after matchmaking, PlayFab's "server allocation", in a word that also
  fits a peer-to-peer game or a lobby host.
- **`MatchmakingError`** checks (`is_already_queued()`, ..) share no name with
  laravel-game-server's or laravel-leaderboard's, so all three can be in scope.

## Setup

```rust,ignore
MatchmakingServiceProvider::new() -> Self
    .queue(Queue) -> Self                                                      // boot refuses two of one name
    .routes::<U: Matchable + Authenticatable>() -> Self                        // the ticket route, web group
    .tokens::<G: RequestGuard<User: Matchable>>() -> Self                      // the same under /api, no session
    .middleware(impl IntoMiddleware) -> Self                                   // in front of both
    .broadcast() -> Self                                                       // TicketUpdated to each player

Queue::define(name: impl Into<String>) -> Queue
Queue .teams(count: u32, size: u32)                                            // `count` teams of `size` players
      .players(min: u32, max: u32)                                             // free-for-all: min to max players
      .rule(impl Into<Rule>)                                                   // Rating, Equal or Overlap
      .ticket_ttl(impl Into<ExactDuration>)                                    // 5 minutes unless set
      .ratings(impl Into<RatingSystem>)                                        // Glicko2::new() unless set
      .hand_off(impl HandOff)                                                  // none: tickets stop at matched
      .hand_off_timeout(impl Into<ExactDuration>)                              // 30 s unless set
```

Boot refuses, with an error that names the queue and what to fix:

- a name that isn't 1 to 64 of `a-z`, `0-9`, `-`, `_` and `.`; two queues of one name;
- a queue with neither `teams` nor `players`, or both;
- `teams(count, size)` outside 2 to 8 teams of 1 to 50, or more than 100 players in all;
- `players(min, max)` outside 2 ≤ min ≤ max ≤ 100;
- a ticket TTL outside 10 s to 1 hour, or not whole seconds; a hand-off timeout outside 1 s to
  10 minutes, or not shorter than the TTL;
- two `Rating` rules; two rules on one property; a rule's property that isn't a name; a rating
  window that isn't a finite number above 0, a `widen_by` without `every` (or the reverse), an
  `up_to` below `within`, an `optional_after` outside 1 s to 1 hour;
- a `MATCHMAKING_*` setting out of range.

### Rules

```rust,ignore
Rating::within(points: f64) -> RatingRule
RatingRule .widen_by(points: f64) .every(impl Into<ExactDuration>) .up_to(points: f64)
Equal::on(property: impl Into<String>) -> EqualRule
Overlap::on(property: impl Into<String>) -> OverlapRule
every rule .optional_after(impl Into<ExactDuration>)                           // PlayFab's SecondsUntilOptional
```

A matchup is built around its **anchor**, its longest-waiting ticket:

- **`Rating`**: the spread of the matchup's ticket ratings (the highest minus the lowest) is at
  most the anchor's window: `within + widen_by × ⌊wait ÷ every⌋`, never past `up_to`. A ticket's
  rating is the mean of its players' ratings in the queue when it joined. The units are the
  queue's rating system's (Glicko-2 and Elo near 1,500 and 1,000, Weng-Lin near 25).
- **`Equal::on(p)`**: every ticket's property `p` is the same JSON value.
- **`Overlap::on(p)`**: every ticket's property `p` is a list, and the lists share one element at
  least. The matchup's `properties[p]` is the shared elements, in the anchor's order.
- **`.optional_after(span)`**: once the anchor has waited `span`, the rule no longer applies to
  its matchup, and adds nothing to its `properties` (the tickets' values may differ). A `Rating`
  rule is optional then too.
- **Regions** are part of every queue, not a rule: tickets share a region, or have none (a ticket
  without regions takes any). The matchup's region is the first of the anchor's regions that
  every ticket with regions has, `None` when none has any; with an anchor that has none, the
  order is the first ticket's that has some, oldest first. The hand-off allocates there.
- **A rule's property is required**: a join without it is `Invalid`, naming the property, so a
  ticket can't miss a rule silently. A ticket may carry other properties too; the hand-off reads
  them.

### Settings (`MatchmakingConfig`)

| Variable | Default | What it sets |
| --- | --- | --- |
| `MATCHMAKING_PATH` | `/matchmaking` | Where the ticket route is |
| `MATCHMAKING_PRUNE_AFTER_DAYS` | `7` | How long `matchmaking:prune` keeps a ticket that ended, a matchup, a published event and a result key: 1 to 3,650 |

## Players and parties

```rust,ignore
pub trait Matchable: Model {}                                                  // impl Matchable for User {}
Party::of(players: impl IntoIterator<Item = &M>) -> Party   where M: Matchable
impl<M: Matchable> From<&M> for Party; impl From<&Party> for Party             // join takes either
```

A player's id is its model's key as text: `7` for a `u64` key, the ULID for a `Ulid` key, 1 to
64 characters with no control character and no space at either end. It's the id
laravel-game-server's matches and results carry, so ratings from a result need no mapping. One
model a queue: two models whose keys are equal are one player.

## Tickets

```rust,ignore
Matchmaking::queue(name: impl Into<String>) -> Matchmaking                     // no I/O
Matchmaking .join(impl Into<Party>) -> PendingJoin
PendingJoin .regions(impl IntoIterator<Item: Into<String>>)                    // in order of preference
            .property(key: impl Into<String>, value: impl Into<serde_json::Value>)
            .await -> laravel::Result<Ticket>
Matchmaking .ticket_of(&impl Matchable).await -> laravel::Result<Option<Ticket>>     // the player's latest
Ticket::find(id: Ulid).await -> laravel::Result<Option<Ticket>>
ticket.cancel().await -> laravel::Result<Ticket>
ticket.matchup().await -> laravel::Result<Option<Matchup>>                     // by the ticket's matchup_id
Ticket { id, organization_id, queue, status, reason, players, rating, regions, properties,
         matchup_id, team, created_at, expires_at, ended_at }                  // Serialize
TicketStatus { Searching, Matched, Assigned, Cancelled, Expired }
TicketReason { NoMatch, HandOffFailed }, .message()
```

**Join** checks the request, then writes one row per player in one transaction:

- `UnknownQueue` for a queue that isn't defined; `Invalid` for a party of no players, the same
  player twice, more players than a team (or, free-for-all, than `max`), a player id that can't be
  one, more than 16 regions or a region that isn't a name, a property key that isn't a name, more
  than 32 properties or over 4 KB of them as JSON, a property nested more than 32 deep, or a rule's
  property missing (an `Overlap`'s not a list of 1 to 32 strings or numbers). The depth and the
  list's length are the security review's (the owner's call): past serde_json's 128 levels a
  ticket could be written but never read, so every run of its queue failed; and the matcher
  compares two `Overlap` lists element by element for each ticket it tries, so 200 tickets of
  800-element lists took one run 48 s.
- Each player's rating in the queue is read first (the system's starting rating for a player with
  none) and kept on the row; the ticket's `rating` is their mean.
- **One open ticket per player per queue** is a unique index on
  `(organization_id, queue, player_id, queued)`, where `queued` is `1` while the ticket is open
  and `NULL` after (every database lets `NULL`s repeat). The rows go in by player id order with
  `insert_or_ignore`, so two joins of one player wait on the index and one of them writes nothing:
  that one is `AlreadyQueued { queue, player, ticket_id }` (`409`), naming the open ticket. The
  order keeps two parties that share players from deadlocking; MySQL's deadlocks retry.
- A ticket past its TTL that the matcher hasn't expired yet doesn't block: the join rolls back,
  expires it (`no_match`) in a transaction of its own, and writes the new one. It used to expire
  it while holding the blocking row's shared lock, and every join of a stale party's players then
  deadlocked upgrading that lock: PostgreSQL finds each deadlock a second later, so 48 joins at
  once past a party of six took 175 s and 46 failed.
- The ticket's times are cut to the microsecond, as every database keeps them, so the ticket a
  join answers is the one `Ticket::find` reads back on Linux's nanosecond clock too.
- A ticket `matched` for a hand-off its queue no longer has (a deploy removed it) blocks a join
  of its player: the join fails its matchup as a hand-off that ran out does, so its tickets go
  back to searching at the front, then answers `AlreadyQueued` with that ticket. The matcher
  can't find such matchups cheaply in a queue without a hand-off, where every matchup stays
  `found`, so the join, the one place a player is held up by one, ends them.

**Open** means `searching`, or `matched` in a queue with a hand-off. A ticket's status moves
only by conditional `UPDATE`s of all its rows at once, so its rows never disagree:

| From | To | When | Who |
| --- | --- | --- | --- |
| `searching` | `matched` | the matcher claims it into a matchup | the matcher |
| `searching` | `cancelled` | `ticket.cancel()` | the player |
| `searching` | `expired` (`no_match`, or `hand_off_failed` if a hand-off of it failed before) | its TTL passed | the join, or the matcher |
| `matched` | `assigned` | its matchup's hand-off answered | the matcher |
| `matched` | `searching` | its matchup's hand-off timed out: back at the front, keeping its wait and TTL, `reason` set to `hand_off_failed` | the matcher |
| `matched` | `expired` (`hand_off_failed`) | its TTL passed while its matchup's hand-off kept failing | the matcher |

The TTL bounds the retries: a ticket whose matchup's hand-off keeps failing until its TTL runs
out ends `expired` with `reason` `hand_off_failed`, which a client shows as
`reason.message()`, "No game server was free in time." (the coordinator's decision 1). Only an
open ticket fails this way: a queue given a hand-off by a later deploy leaves the matchups it
made without one final, as their claim closed their tickets.

In a queue without a hand-off, `matched` is final: the app's `MatchFound` listener decides, and
the players may queue again at once.

**Cancel** is one conditional `UPDATE` from `searching` to `cancelled`. Once the matcher has the
ticket, it's `AlreadyMatched { ticket_id, matchup_id }` (`409`): the player goes to play. A ticket
that's cancelled or expired already answers as it is, so a cancel racing the TTL, or a retry, is
`Ok`.

## The matcher

```text
matchmaking:match        every second, on every app server; each queue under its own lease
```

```rust,ignore
pub trait HandOff: Send + Sync + 'static {                                     // the seam
    fn hand_off(&self, matchup: &Matchup) -> impl Future<Output = laravel::Result<Assignment>> + Send;
}
Assignment::new(connection: serde_json::Value) -> Assignment                   // what every player gets
Assignment .seat(player: impl ToString, seat: serde_json::Value)               // what one player alone gets
Matchup { id, organization_id, queue, status, region, teams, players, tickets, properties,
          connection, hand_off_attempts, hand_off_until, last_error, found_at, assigned_at,
          created_at, updated_at }                                             // model
matchup.seat(player: &str) -> Option<&serde_json::Value>                      // a player's own seat
Team { players: Vec<String>, rating: f64 }                                     // rating: the players' mean
MatchFound { matchup }
MatchAssigned { matchup }
testing::run_matcher().await                                                   // one run of every queue, now
```

Each run, for each queue and each organization with work in it:

1. **The lease.** One conditional `UPDATE` of the queue's `matchmaking_queues` row (written once
   with `insert_or_ignore`): `locked_until = now + 30 s`, its runner, `runs = runs + 1`, where
   `locked_until` is `NULL` or past. One row counted means this run has the queue; none, another
   server has it, and this run skips the queue. Released at the end of the run. No cache lock:
   the database cache store's lock deadlocks on MySQL (framework-bugs.md), and the scheduler's
   `on_one_runner()` takes one, so the command doesn't use it; on every app server, each queue's
   lease picks one runner, so different queues can run on different servers at once. The lease is
   for efficiency: correctness never depends on it (below).
2. **Expiry**: `searching` tickets past their TTL become `expired`
   (`reason = COALESCE(reason, 'no_match')`), in one statement, in a transaction so MySQL's
   deadlock with a party's cancel retries. A matchup whose hand-off is past its timeout, or one of
   whose tickets is past its TTL, `fails`: in one transaction its tickets past their TTL expire
   (`hand_off_failed`) and the others go back to `searching`, logged once at `warn`. With
   `.broadcast()`, both tell their players after the commit.
3. **Hand-offs left over** from an earlier run (a crash, an error): each `found` matchup whose
   hand-off is due, oldest first.
4. **Matching**: the queue's `searching` tickets, oldest first, up to 1,000 rows a run, grouped
   by ticket. For each anchor not yet used this run, in order: the tickets that the rules allow
   with it, oldest first, are added while the matchup stays within the rules and can still be
   filled; a ticket that breaks a rule or has no room is passed over. When the fill stalls before the
   matchup is full, **one backtrack**: the last ticket added comes out and the fill goes on with
   the tickets after it. Full (teams: every team exactly `size`; free-for-all: `max`, or `min` or
   more once the candidates run out), it's a matchup; otherwise the anchor waits for the next run.
   A ticket whose rows the 1,000-row limit cut waits whole for the next run: with half its rows
   its claim would fail and take its matchup's other tickets with it.
5. **Teams balanced by rating**: the tickets go to teams largest party first, then highest rating,
   each to the team with the lowest total rating that has room for it; a ticket is added only if
   that still places every ticket. Free-for-all: one team per ticket. A team's `rating` is its
   players' mean.
6. **The claim**, in one transaction per matchup: insert the matchup (`found`), then one
   conditional `UPDATE` of the tickets' rows from `searching` to `matched` (with the matchup and
   each row's team), which **must count every row of every ticket, or the transaction rolls back**
   (a ticket cancelled or claimed by another run meanwhile), and the outbox row for `MatchFound`.
   In a queue without a hand-off, the claim clears `queued`, and the matchup stays `found`, final.
7. **After the commit**: `MatchFound` (through the outbox, at least once), then the hand-off.
   The outbox row is claimed for 60 s, the matchup read again, the event dispatched, then marked
   published; a listener's error stays in `last_error`, and **fails `matchmaking:match`** once
   every queue ran (the coordinator's call), so `schedule:run` reports it; the row goes out again
   after its minute either way. Each run also publishes up to 200 rows earlier runs left. A
   queue's own error fails the run the same way, after the other queues ran: one queue that
   can't run doesn't stop the queues named after it.
8. **The hand-off**: `hand_off(&matchup)` outside any transaction, under the matchup's own lease
   (`locked_until`, up to `hand_off_until`, the call's own bound under `task::timeout`), so one
   runner calls it at a time; a server that dies mid-call leaves the matchup to fail at its
   timeout. A run's hand-offs go one after another. Its `Assignment` is written in one
   transaction: the matchup `assigned` with its connection and seats (the seats encrypted with
   the app key: they're the players' bearer credentials, such as join tokens), its tickets'
   rows `assigned` with `queued` cleared (counted: a matchup that failed meanwhile rolls it back;
   `assigned_at` and `ended_at` are the clock when it answered),
   and the outbox row for `MatchAssigned`. A seat for a player not in the matchup is the
   hand-off's bug: the assignment is refused and kept in `last_error`. `hand_off_attempts` counts
   every call. An error is kept in `last_error` (one line, 1,000 characters), logged at `debug` (a busy fleet's
   `NoServerReady` is routine), never reported; the next run tries again until
   `hand_off_until` (`found_at` + the queue's hand-off timeout), when the matchup fails (logged
   once at `warn`). It's called at least once per matchup, so a hand-off keys what it does
   by `matchup.id`: laravel-game-server's allocation key.

## Ratings

```rust,ignore
Ratings::of(&impl Matchable, queue).await -> laravel::Result<PlayerRating>     // the start rating if none
Ratings::record(queue, result_key: impl Into<String>) -> PendingRatings
PendingRatings .team(players: impl IntoIterator<Item = &M>, place: u32)        // place 1 is first; ties share
               .place(&impl Matchable, place: u32)                             // a team of one
               .await -> laravel::Result<Recorded { applied: bool, ratings: Vec<PlayerRating> }>
               // ratings: in the order the result named its players, team by team
PlayerRating { id, organization_id, queue, player_id, rating, deviation, volatility, games,
               created_at, updated_at }                                        // model
Glicko2::new() .tau(f64)                                                       // the default system
Elo::new() .k(f64)
WengLin::new() .beta(f64)
```

- One rating per player and queue in `matchmaking_ratings`, updated with `skillratings` (0.29):
  Glicko-2 by default (1,500, deviation 350, volatility 0.06 to start), Elo (1,000, `k` 32) and
  Weng-Lin (25, uncertainty 25 ÷ 3). `deviation` is Weng-Lin's uncertainty; Elo has none.
- **A result applies once**: its key (`result_key`, such as laravel-game-server's match id) is
  inserted first into `matchmaking_results`, unique on `(organization_id, queue, result_key)`;
  a repeat writes nothing and answers `applied: false` with the named players' ratings as they
  are, so laravel-game-server's at-least-once `MatchCompleted` can feed it. Keys and player ids
  have a binary collation on MySQL and MariaDB, whose default ignores case and accents: with it,
  "Bob" and "bob" were one player there, and "Match-1" and "match-1" one result.
- **Two results of one player at once are both applied**: in the result's transaction, the
  players' rating rows are written first if missing, in player id order, by an upsert that
  changes nothing, then locked `FOR UPDATE` one statement each in player id order, read,
  computed and written (`games + 1`). The fixed order keeps two results from deadlocking. Not
  `insert_or_ignore`: MySQL's `INSERT IGNORE` takes a shared lock on the duplicate it ignores, so
  two results of one player deadlocked upgrading it past the retries. The locking read
  stays, as MySQL's repeatable read would otherwise read the row from the transaction's snapshot.
- **Teams and free-for-all**: Weng-Lin rates any number of teams at once
  (`weng_lin_multi_team`). Glicko-2 and Elo rate pairs, so each player is rated against every
  other team as one opponent (the team's mean rating, and for Glicko-2 the root mean square of its
  deviations, and its mean volatility), all of it as one rating period (`glicko2_rating_period`),
  or for Elo the sum of the pairs' changes, each from the rating before the result. A lower place
  wins; an equal place is a draw. Elo writes `deviation` and `volatility` as 0.
- `UnknownQueue` first; then `Invalid` for no players, a team of no players (a team's mean needs
  one), one team, a place of 0, a player twice, more than 100 players (a matchup's most: each
  player is rated against every other team with every row locked), or a key that's empty, over
  128 characters or has a control character (the developer's message gives the key's length, not
  the key).
- A result is written at the microsecond, as the databases keep it, so its answer is what a read
  or a repeat answers.
- With the `game-server` feature (later step), a listener on laravel-game-server's
  `MatchCompleted` records the queue's matchup by the game match's id.

## Delivery

```text
GET {MATCHMAKING_PATH}/tickets/{ticket}            the signed-in player's ticket, or 404 unknown_ticket
200 {"data": {"id": "01k7..", "queue": "ranked-2v2", "status": "assigned", "reason": null,
              "players": ["7", "9"], "regions": ["eu"], "created_at": "..", "expires_at": "..",
              "matchup": {"id": "01k7..", "status": "assigned", "region": "eu",
                          "teams": [{"players": ["7", "9"]}, ..],
                          "connection": {"address": "203.0.113.7", "ports": {"game": 7777}},
                          "completed_at": null, "seat": {"token": "v1...."}}}}
404 {"message": "We can't find that ticket.", "error": "unknown_ticket", "ticket_id": ".."}
```

```rust,ignore
.routes::<User>()            // in the `web` group: the app's session guard signs the player in
.tokens::<GameTokens>()      // the same route under /api, behind Authenticate::via::<G>(), no session
.middleware(Throttle::per_minute(120))      // route middleware in front of both
.broadcast()                 // TicketUpdated on private-matchmaking.{player}, without the seat
Matchmaking::channels::<User>(channel)   // in the app's channels file: the player alone may listen
testing::assert_queued(&user, queue), assert_matched, assert_not_queued   // .in_organization(&org)
```

- The route answers only a ticket the signed-in player is on: any other id, or one that isn't a
  ULID, is `404 unknown_ticket`, so ids can't be probed. A player sees their own `seat` alone.
  `matchup` is `null` unless the ticket is `matched` or `assigned`; `connection` and `seat` are
  `null` until it's assigned, a stable shape for typed clients. The matchup's `status` tells "go
  and play" (`assigned`) from "you played" (`completed`, with `completed_at` and no seat: the
  `MatchCompleted` listener drops the seats, credentials no one needs any more; dogfood finding
  5). A guest is laravel's own `401`. The handler is a plain function behind a private middleware
  that signs the player in, as Laravel Rust 0.4's `route:list` can't name a generic handler.
- The teams are their players alone, in the route and the broadcast: a team's rating is in
  duels the opponent's exact rating, which apps usually keep hidden (the security review, the
  owner's call). The answer is `Cache-Control: no-store`, so no browser or proxy keeps a seat.
- Polling is the baseline; broadcasting is an extra (Laravel Rust's Reverb server is local-only;
  production needs a Pusher-protocol server). `TicketUpdated { player, ticket }` is broadcast
  per player when their ticket is matched, assigned, sent back to searching or expires, with the
  route's body **without the seat**: a queued broadcast keeps its payload in plain text in the
  job, and the `log` connection writes it at `info`, so the client reads its seat from the route
  (the coordinator's call). It's queued (`send`), so the matcher never waits on Reverb.
- The channel is authorised in the app's own channels file, `Matchmaking::channels::<User>`:
  Laravel Rust 0.4 has one `POST /broadcasting/auth`, the app's, and no way for a package to add a
  channel to it (the coordinator's call). Token clients poll.
- A broadcast never fails its event: a read, a send or a channel name that can't be one is logged
  at `warn` and the event goes on, since package listeners run before the app's and an error
  would skip the app's `MatchFound` listener. A player whose id a channel name can't hold
  (outside `A-Z a-z 0-9 _ - = @ , . ;`, or with a `.`, which `matchmaking.{player}` can't match)
  polls. It sends the tickets as they are then, read fresh.
- The token routes are in the `api` group, so a poll starts no session and sets no cookie
  (laravel-leaderboard's dogfood finding 11).
- `matchmaking:prune`, daily on every server (each statement is idempotent): tickets that ended
  and matchups made more than `MATCHMAKING_PRUNE_AFTER_DAYS` ago, published outbox rows and
  result keys of that age, 1,000 a statement (ids read, then deleted with the age condition
  again), across organizations. Ratings stay. A party's rows can go in two statements, and a
  matchup up to its tickets' TTL before them; a result key pruned lets that result apply again.

## The game-server and organization features

- **`game-server`**: `GameServerHandOff`, a `HandOff` that calls `GameServers::allocate` in the
  matchup's region (or the hand-off's own, for tickets that named none) with the matchup's teams
  (named `1`, `2`, ..) and properties as the session and `matchup.id` as the allocation key, and
  answers each player's `Seat` as their seat; `NoServerReady` is the routine retry above. A
  listener on `MatchCompleted` marks the matchup `completed` and records the ratings, keyed by
  the game match's id, and one on
  `MatchAbandoned` puts its tickets back to `searching` at the front, as a hand-off that ran out
  does, or expires them past their TTL. With a database for each organization, the allocation runs
  on the central database, where laravel-game-server's tables are. The allocation key is public
  (the matchup's players see the id), so a match allocated with it on other teams or with another
  session isn't the matchup's: the hand-off refuses it.
- **`organization`** puts the organization's id in the channel
  (`matchmaking.{organization}.{player}`), authorised only while it's current: two
  organizations' players of one id would share it otherwise.
- **`organization`**: queues' tickets, matchups and ratings per organization, the models behind
  laravel-organization's guard. Every table has `organization_id` (`0` without the feature) and
  every index starts with it; every call goes through `current_organization()`, which fails
  closed with no organization current (`Config`), as laravel-leaderboard and laravel-game-server
  do; the matcher runs each active organization's queues as that organization, and the prune each
  database. The outbox carries `organization_id` too, so each organization's run publishes its own.
  With a database for each organization, the central `matchmaking_organizations` lists the
  organizations with work (`noted`, a ULID each time work comes), so a run reaches theirs alone: a
  join and tickets sent back to searching note theirs after the commit, tried twice, and a run that
  leaves one nothing to do clears the note it read, unless a newer one came. The prune goes through
  every listed organization; one organization's failure doesn't stop the others'.

## Errors

| Variant | Status | Code |
| --- | --- | --- |
| `UnknownQueue { queue }` | 404 | `unknown_queue` |
| `UnknownTicket { ticket_id }` | 404 | `unknown_ticket` |
| `AlreadyQueued { queue, player, ticket_id }` | 409 | `already_queued` |
| `AlreadyMatched { ticket_id, matchup_id }` | 409 | `already_matched` |
| `Invalid { reason, message }` | 422 | `invalid_matchmaking_input` |
| `Config { setting, message }` | 500 | `matchmaking_misconfigured` |

Each has a check on `laravel::Error` (`MatchmakingError`: `is_unknown_queue()`, ..), a plain
`message()` for the player, and a `code()`. `Display` is the developer's and says what to do
next. A request that expects JSON gets `{"message", "error", ..fields}`. Only `Config` is a
failure that laravel logs and reports; the others are a client's `4xx`.

## Tables

Every table has `organization_id` (`0` without the `organization` feature) first in its indexes.

| Table | One row per | Columns | Indexes |
| --- | --- | --- | --- |
| `matchmaking_tickets` | player of a ticket (a party's rows share `ticket_id`) | `id`, `ticket_id` ULID, `organization_id`, `queue`, `player_id` (binary on MySQL), `queued` (1 or NULL), `status`, `reason`, `size`, `player_rating`, `rating`, `regions` JSON, `properties` JSON, `matchup_id` ULID, `team`, `expires_at`, `matched_at`, `ended_at`, timestamps | unique `(organization_id, queue, player_id, queued)`; `(ticket_id)`; `(organization_id, queue, status, created_at)`; `(queue, status, organization_id)`; `(matchup_id)`; `(ended_at)` |
| `matchmaking_matchups` | matchup | `id` ULID, `organization_id`, `queue`, `status`, `region`, `teams` JSON, `players` JSON, `tickets` JSON, `properties` JSON, `connection` JSON, `seats` (encrypted), `hand_off_attempts`, `hand_off_until`, `locked_until`, `last_error`, `found_at`, `assigned_at`, timestamps | `(organization_id, queue, status, found_at)`; `(created_at)` |
| `matchmaking_queues` | queue and organization: the matcher's lease | `id`, `organization_id`, `queue`, `runner`, `locked_until`, `runs`, `last_run_at` | unique `(organization_id, queue)` |
| `matchmaking_ratings` | player and queue | `id`, `organization_id`, `queue`, `player_id` (binary on MySQL), `rating`, `deviation`, `volatility`, `games`, timestamps | unique `(organization_id, queue, player_id)` |
| `matchmaking_results` | result applied to the ratings | `id`, `organization_id`, `queue`, `result_key` (binary on MySQL), `created_at` | unique `(organization_id, queue, result_key)`; `(created_at)` |
| `matchmaking_outbox` | event of a matchup | `id`, `organization_id`, `matchup_id` ULID, `event` (`found`, `assigned`), `attempts`, `locked_until`, `published_at`, `last_error`, `created_at` | unique `(matchup_id, event)`; `(published_at, id)`; `(organization_id, published_at, id)` |
| `matchmaking_organizations` | organization matchmaking has been in, with `DatabasePerOrganization` (central) | `organization_id`, `noted` ULID (`NULL` without work) | primary `organization_id` |

## Race-free on any number of app servers (owner's rule 4)

| Race | Design | Test |
| --- | --- | --- |
| A player joins twice at once, on two app servers | The unique index on open rows; `insert_or_ignore` in player id order | `tests/tickets.rs` |
| Two parties that share a player join at once | The same index; the fixed order means no deadlock, or MySQL's retries | `tests/tickets.rs` |
| Many joins past one stale ticket | The join rolls back, expires the stale ticket holding no lock, and writes again | `tests/tickets.rs` |
| A cancel races the matcher's claim | Both are conditional `UPDATE`s on `searching`: one wins; the claim must count every row, so it rolls back, or the cancel is `AlreadyMatched` | `src/models/ticket.rs`, `tests/matcher.rs`, `tests/distributed.rs` |
| Two app servers match the same tickets | The queue's lease, and under it the counted claim, which rolls a second claim back | `src/models/matcher.rs`, `tests/matcher.rs`, `tests/distributed.rs` |
| A hand-off on two servers at once | The matchup's own lease; the hand-off keyed by `matchup.id` | `src/models/matcher.rs` |
| A queue's hand-off added or removed by a deploy while matchups wait | Only open tickets fail; a join ends a matchup no hand-off will place | `tests/security.rs` |
| An assignment races its matchup's failure | Both conditional on `found`, and the assignment counts its tickets' rows | `src/models/matcher.rs` |
| An event published by two servers | The outbox row's 60 s claim, then `published_at` | `tests/matcher.rs`, `tests/distributed.rs` |
| Two results of one player at once | Rating rows written by an upsert that changes nothing, then locked in player id order inside each result's transaction | `tests/ratings.rs`, `tests/distributed.rs` |
| A result delivered twice | The result key inserted first, unique | `tests/ratings.rs`, `tests/distributed.rs` |
| Servers pruning at once | Each deletes ids it read with the age condition again, so each row goes once | `tests/prune.rs` |

The tests run several application instances on one database, as app servers, on SQLite,
PostgreSQL 16 and MySQL 8.4.
