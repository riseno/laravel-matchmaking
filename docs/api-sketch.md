# API sketch

**This is the design every step of pass 1 builds against**: the public API, the tables, the HTTP
route, the errors, what each call does and why. Written as the owner's rule 1 asks, before the
code. `✓` marks what the foundation built; the steps build the rest, each named on its section.
Where the shipped code differs, the README and `docs/api.md` win.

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
        .routes::<User>(),                                           // GET /matchmaking/tickets/{ticket}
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
| `MatchupStatus` | `found`, `assigned`, `failed` |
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

## Setup (foundation, ✓)

```rust,ignore
MatchmakingServiceProvider::new() -> Self                                      // ✓
    .queue(Queue) -> Self                                                      // ✓ boot refuses two of one name
    .routes::<U: Matchable + Authenticatable>() -> Self                        // ✓ setter; the route is step 4's
    .tokens::<G: RequestGuard<User: Matchable>>() -> Self                      // ✓ setter; step 4
    .middleware(impl IntoMiddleware) -> Self                                       // ✓ setter; step 4
    .broadcast() -> Self                                                       // ✓ setter; step 4

Queue::define(name: impl Into<String>) -> Queue                                // ✓
Queue .teams(count: u32, size: u32)                                            // ✓ `count` teams of `size` players
      .players(min: u32, max: u32)                                             // ✓ free-for-all: min to max players
      .rule(impl Into<Rule>)                                                   // ✓ Rating, Equal or Overlap
      .ticket_ttl(impl Into<ExactDuration>)                                    // ✓ 5 minutes unless set
      .ratings(impl Into<RatingSystem>)                                        // ✓ Glicko2::new() unless set
      .hand_off(impl HandOff)                                                  // ✓ none: tickets stop at matched
      .hand_off_timeout(impl Into<ExactDuration>)                              // ✓ 30 s unless set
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

### Rules (foundation ✓ for the builders and their checks; step 2 for what they do)

```rust,ignore
Rating::within(points: f64) -> RatingRule                                      // ✓
RatingRule .widen_by(points: f64) .every(impl Into<ExactDuration>) .up_to(points: f64)   // ✓
Equal::on(property: impl Into<String>) -> EqualRule                            // ✓
Overlap::on(property: impl Into<String>) -> OverlapRule                        // ✓
every rule .optional_after(impl Into<ExactDuration>)                           // ✓ PlayFab's SecondsUntilOptional
```

A matchup is built around its **anchor**, its longest-waiting ticket (step 2):

- **`Rating`**: the spread of the matchup's ticket ratings (the highest minus the lowest) is at
  most the anchor's window: `within + widen_by × ⌊wait ÷ every⌋`, never past `up_to`. A ticket's
  rating is the mean of its players' ratings in the queue when it joined. The units are the
  queue's rating system's (Glicko-2 and Elo near 1,500 and 1,000, Weng-Lin near 25).
- **`Equal::on(p)`**: every ticket's property `p` is the same JSON value.
- **`Overlap::on(p)`**: every ticket's property `p` is a list, and the lists share one element at
  least. The matchup's `properties[p]` is the shared elements, in the anchor's order.
- **`.optional_after(span)`**: once the anchor has waited `span`, the rule no longer applies to
  its matchup. A `Rating` rule is optional then too.
- **Regions** are part of every queue, not a rule: tickets share a region, or have none (a ticket
  without regions takes any). The matchup's region is the first of the anchor's regions that
  every ticket with regions has, `None` when none has any. The hand-off allocates there.
- **A rule's property is required**: a join without it is `Invalid`, naming the property, so a
  ticket can't miss a rule silently. A ticket may carry other properties too; the hand-off reads
  them.

### Settings (`MatchmakingConfig`, ✓)

| Variable | Default | What it sets |
| --- | --- | --- |
| `MATCHMAKING_PATH` | `/matchmaking` | Where the ticket route is (step 4) |
| `MATCHMAKING_PRUNE_AFTER_DAYS` | `7` | How long `matchmaking:prune` keeps a ticket that ended and a matchup (step 4): 1 to 3,650 |

## Players and parties (foundation, ✓)

```rust,ignore
pub trait Matchable: Model {}                                                  // ✓ impl Matchable for User {}
Party::of(players: impl IntoIterator<Item = &M>) -> Party   where M: Matchable  // ✓
impl<M: Matchable> From<&M> for Party; impl From<&Party> for Party             // ✓ join takes either
```

A player's id is its model's key as text: `7` for a `u64` key, the ULID for a `Ulid` key, 1 to
64 characters with no control character and no space at either end. It's the id
laravel-game-server's matches and results carry, so ratings from a result need no mapping. One
model a queue: two models whose keys are equal are one player.

## Tickets (foundation, ✓)

```rust,ignore
Matchmaking::queue(name: impl Into<String>) -> Matchmaking                     // ✓ no I/O
Matchmaking .join(impl Into<Party>) -> PendingJoin                             // ✓
PendingJoin .regions(impl IntoIterator<Item: Into<String>>)                    // ✓ in order of preference
            .property(key: impl Into<String>, value: impl Into<serde_json::Value>)   // ✓
            .await -> laravel::Result<Ticket>                                  // ✓
Matchmaking .ticket_of(&impl Matchable).await -> laravel::Result<Option<Ticket>>     // ✓ the player's latest
Ticket::find(id: Ulid).await -> laravel::Result<Option<Ticket>>                // ✓
ticket.cancel().await -> laravel::Result<Ticket>                               // ✓
ticket.matchup().await -> laravel::Result<Option<Matchup>>                     // ✓
Ticket { id, organization_id, queue, status, reason, players, rating, regions, properties,
         matchup_id, team, created_at, expires_at, ended_at }                  // ✓ Serialize
TicketStatus { Searching, Matched, Assigned, Cancelled, Expired }              // ✓
TicketReason { NoMatch, HandOffFailed }, .message()                            // ✓
```

**Join** checks the request, then writes one row per player in one transaction:

- `UnknownQueue` for a queue that isn't defined; `Invalid` for a party of no players, the same
  player twice, more players than a team (or, free-for-all, than `max`), a player id that can't be
  one, more than 16 regions or a region that isn't a name, a property key that isn't a name, more
  than 32 properties or over 4 KB of them as JSON, or a rule's property missing (an `Overlap`'s
  not a list of strings or numbers).
- Each player's rating in the queue is read first (the system's starting rating for a player with
  none) and kept on the row; the ticket's `rating` is their mean.
- **One open ticket per player per queue** is a unique index on
  `(organization_id, queue, player_id, queued)`, where `queued` is `1` while the ticket is open
  and `NULL` after (every database lets `NULL`s repeat). The rows go in by player id order with
  `insert_or_ignore`, so two joins of one player wait on the index and one of them writes nothing:
  that one is `AlreadyQueued { queue, player, ticket_id }` (`409`), naming the open ticket. The
  order keeps two parties that share players from deadlocking; MySQL's deadlocks retry.
- A ticket past its TTL that the matcher hasn't expired yet doesn't block: the join expires it
  (`no_match`) and writes the new one.

**Open** means `searching`, or `matched` in a queue with a hand-off. A ticket's status moves
only by conditional `UPDATE`s of all its rows at once, so its rows never disagree:

| From | To | When | Who |
| --- | --- | --- | --- |
| `searching` | `matched` | the matcher claims it into a matchup | step 2 |
| `searching` | `cancelled` | `ticket.cancel()` | ✓ |
| `searching` | `expired` (`no_match`, or `hand_off_failed` if a hand-off of it failed before) | its TTL passed | ✓ join; step 2 the matcher |
| `matched` | `assigned` | its matchup's hand-off answered | step 2 |
| `matched` | `searching` | its matchup's hand-off timed out: back at the front, keeping its wait and TTL, `reason` set to `hand_off_failed` | step 2 |
| `matched` | `expired` (`hand_off_failed`) | its TTL passed while its matchup's hand-off kept failing | step 2 |

The TTL bounds the retries: a ticket whose matchup's hand-off keeps failing until its TTL runs
out ends `expired` with `reason` `hand_off_failed`, which a client shows as
`reason.message()`, "No game server was free in time." (the coordinator's decision 1).

In a queue without a hand-off, `matched` is final: the app's `MatchFound` listener decides, and
the players may queue again at once.

**Cancel** is one conditional `UPDATE` from `searching` to `cancelled`. Once the matcher has the
ticket, it's `AlreadyMatched { ticket_id, matchup_id }` (`409`): the player goes to play. A ticket
that's cancelled or expired already answers as it is, so a cancel racing the TTL, or a retry, is
`Ok`.

## The matcher (step 2)

```text
matchmaking:match        every second, on every app server; each queue under its own lease
```

```rust,ignore
pub trait HandOff: Send + Sync + 'static {                                     // ✓ the seam
    fn hand_off(&self, matchup: &Matchup) -> impl Future<Output = laravel::Result<Assignment>> + Send;
}
Assignment::new(connection: serde_json::Value) -> Assignment                   // ✓ what every player gets
Assignment .seat(player: impl ToString, seat: serde_json::Value)               // ✓ what one player alone gets
Matchup { id, organization_id, queue, status, region, teams, players, tickets, properties,
          connection, hand_off_attempts, hand_off_until, last_error, found_at, assigned_at,
          created_at, updated_at }                                             // ✓ model
matchup.seat(player: &str) -> Option<&serde_json::Value>                      // ✓ a player's own seat
Team { players: Vec<String>, rating: f64 }                                     // ✓
MatchFound { matchup }                                                          // ✓ type; step 2 sends it
MatchAssigned { matchup }                                                       // ✓ type; step 2 sends it
testing::run_matcher().await                                                   // step 2: one run of every queue, now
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
   (`reason = COALESCE(reason, 'no_match')`), in one statement. A matchup whose hand-off is past
   its timeout, or one of whose tickets is past its TTL, `fails`: in one transaction its tickets
   past their TTL expire (`hand_off_failed`) and the others go back to `searching`.
3. **Hand-offs left over** from an earlier run (a crash, an error): each `found` matchup whose
   hand-off is due, oldest first.
4. **Matching**: the queue's `searching` tickets, oldest first, up to 1,000 rows a run, grouped
   by ticket. For each anchor not yet used this run, in order: the tickets that the rules allow
   with it, oldest first, are added while the matchup stays within the rules and can still be
   filled; a party that can't fit ends the fill for its team. When the fill stalls before the
   matchup is full, **one backtrack**: the last ticket added comes out and the fill goes on with
   the tickets after it. Full (teams: every team exactly `size`; free-for-all: `max`, or `min` or
   more once the candidates run out), it's a matchup; otherwise the anchor waits for the next run.
5. **Teams balanced by rating**: the tickets go to teams largest party first, then highest rating,
   each to the team with the lowest total rating that has room for it. Free-for-all: one team per
   ticket.
6. **The claim**, in one transaction per matchup: insert the matchup (`found`), then one
   conditional `UPDATE` of the tickets' rows from `searching` to `matched` (with the matchup and
   each row's team), which **must count every row of every ticket, or the transaction rolls back**
   (a ticket cancelled or claimed by another run meanwhile), and the outbox row for `MatchFound`.
   In a queue without a hand-off, the claim clears `queued`.
7. **After the commit**: `MatchFound` (through the outbox, at least once), then the hand-off.
8. **The hand-off**: `hand_off(&matchup)` outside any transaction, under the matchup's own lease
   (`locked_until`), so one runner calls it at a time. Its `Assignment` is written in one
   transaction: the matchup `assigned` with its connection and seats (the seats encrypted with
   the app key: they're the players' bearer credentials, such as join tokens), its tickets'
   rows `assigned` with `queued` cleared, and the outbox row for `MatchAssigned`. An error is kept
   in `last_error`, counted in `hand_off_attempts`, logged at `debug` (a busy fleet's
   `NoServerReady` is routine), never reported; the next run tries again until
   `hand_off_until` (`found_at` + the queue's hand-off timeout), when the matchup fails (step 2,
   logged once at `warn`). It's called at least once per matchup, so a hand-off keys what it does
   by `matchup.id`: laravel-game-server's allocation key.

## Ratings (step 3)

```rust,ignore
Ratings::of(&impl Matchable, queue).await -> laravel::Result<PlayerRating>     // the start rating if none
Ratings::record(queue, result_key: impl Into<String>) -> PendingRatings
PendingRatings .team(players: impl IntoIterator<Item = &M>, place: u32)        // place 1 is first; ties share
               .place(&impl Matchable, place: u32)                             // a team of one
               .await -> laravel::Result<Recorded { applied: bool, ratings: Vec<PlayerRating> }>
PlayerRating { id, organization_id, queue, player_id, rating, deviation, volatility, games,
               created_at, updated_at }                                        // ✓ model
Glicko2::new() .tau(f64)                                                       // ✓ the default system
Elo::new() .k(f64)                                                             // ✓
WengLin::new() .beta(f64)                                                      // ✓
```

- One rating per player and queue in `matchmaking_ratings`, updated with `skillratings` (0.29):
  Glicko-2 by default (1,500, deviation 350, volatility 0.06 to start), Elo (1,000, `k` 32) and
  Weng-Lin (25, uncertainty 25 ÷ 3). `deviation` is Weng-Lin's uncertainty; Elo has none.
- **A result applies once**: its key (`result_key`, such as laravel-game-server's match id) is
  inserted first into `matchmaking_results`, unique on `(organization_id, queue, result_key)`;
  a repeat writes nothing and answers `applied: false`, so laravel-game-server's at-least-once
  `MatchCompleted` can feed it.
- **Two results of one player at once are both applied**: in the result's transaction, the
  players' rating rows are written first if missing (`insert_or_ignore`, in player id order),
  then locked `FOR UPDATE` in player id order, read, computed and written. The fixed order keeps
  two results from deadlocking; MySQL's deadlocks retry.
- **Teams and free-for-all**: Weng-Lin rates any number of teams at once
  (`weng_lin_multi_team`). Glicko-2 and Elo rate pairs, so each player is rated against every
  other team as one opponent (the team's mean rating, and for Glicko-2 the root mean square of its
  deviations), all of it as one rating period (`glicko2_rating_period`), or for Elo the sum of the
  pairs' changes. A lower place wins; an equal place is a draw.
- `Invalid` for no players, one team, a player twice, a place of 0, or a key over 128
  characters; `UnknownQueue`.
- With the `game-server` feature (later step), a listener on laravel-game-server's
  `MatchCompleted` records the queue's matchup by the game match's id.

## Delivery (step 4)

```text
GET {MATCHMAKING_PATH}/tickets/{ticket}            the signed-in player's ticket, or 404 unknown_ticket
200 {"data": {"id": "01k7..", "queue": "ranked-2v2", "status": "assigned", "reason": null,
              "players": ["7", "9"], "regions": ["eu"], "created_at": "..", "expires_at": "..",
              "matchup": {"id": "01k7..", "region": "eu", "teams": [{"players": ["7", "9"], "rating": 1512.0}, ..],
                          "connection": {"address": "203.0.113.7", "ports": {"game": 7777}},
                          "seat": {"token": "v1...."}}}}
```

```rust,ignore
.routes::<User>()            // in the `web` group: the app's session guard signs the player in
.tokens::<GameTokens>()      // the same route under /api, behind Authenticate::via::<G>(), no session
.middleware(Throttle::per_minute(120))      // route middleware in front of both
.broadcast()                 // TicketUpdated on private-matchmaking.{player}, each player their own seat
testing::assert_queued(&user, queue), assert_matched, assert_not_queued   // step 4
```

- The route answers only a ticket the signed-in player is on: any other id, or one that isn't a
  ULID, is `404 unknown_ticket`, so ids can't be probed. A player sees their own `seat` alone.
- Polling is the baseline; broadcasting is an extra (Laravel Rust's Reverb server is local-only;
  production needs a Pusher-protocol server). `TicketUpdated { player, ticket }` is broadcast
  per player when their ticket is matched, assigned or expires, with the same body as the route.
- The token routes are in the `api` group, so a poll starts no session and sets no cookie
  (laravel-leaderboard's dogfood finding 11).
- `matchmaking:prune`, daily on every server (each statement is idempotent): tickets that ended
  and matchups made more than `MATCHMAKING_PRUNE_AFTER_DAYS` ago, published outbox rows and
  result keys of that age, 1,000 a statement. Ratings stay.

## The game-server and organization features (a later step)

- **`game-server`**, once laravel-game-server is on crates.io: `GameServerHandOff`, a `HandOff`
  that calls `GameServers::allocate(matchup.region)` with the matchup's teams (named `1`, `2`, ..)
  and properties as the session and `matchup.id` as the allocation key, and answers each player's
  `Seat` as their seat; `NoServerReady` is the routine retry above. A listener on `MatchCompleted`
  records the ratings, keyed by the game match's id, and one on `MatchAbandoned` puts its tickets
  back to `searching`.
- **`organization`**, once laravel-organization 0.3.0 is out: queues' tickets, matchups and
  ratings per organization. Every table has `organization_id` (`0` without the feature) and every
  index starts with it; every call goes through `current_organization()` (✓, `0` today). With
  the feature it fails closed with no organization current (`Config`), as laravel-leaderboard
  and laravel-game-server do; the matcher runs each organization's queue as that organization.

## Errors (foundation, ✓)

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

## Tables (foundation, ✓)

Every table has `organization_id` (`0` without the `organization` feature) first in its indexes.

| Table | One row per | Columns | Indexes |
| --- | --- | --- | --- |
| `matchmaking_tickets` | player of a ticket (a party's rows share `ticket_id`) | `id`, `ticket_id` ULID, `organization_id`, `queue`, `player_id`, `queued` (1 or NULL), `status`, `reason`, `size`, `player_rating`, `rating`, `regions` JSON, `properties` JSON, `matchup_id` ULID, `team`, `expires_at`, `matched_at`, `ended_at`, timestamps | unique `(organization_id, queue, player_id, queued)`; `(ticket_id)`; `(organization_id, queue, status, created_at)`; `(queue, status, organization_id)`; `(matchup_id)`; `(ended_at)` |
| `matchmaking_matchups` | matchup | `id` ULID, `organization_id`, `queue`, `status`, `region`, `teams` JSON, `players` JSON, `tickets` JSON, `properties` JSON, `connection` JSON, `seats` (encrypted), `hand_off_attempts`, `hand_off_until`, `locked_until`, `last_error`, `found_at`, `assigned_at`, timestamps | `(organization_id, queue, status, found_at)`; `(created_at)` |
| `matchmaking_queues` | queue and organization: the matcher's lease | `id`, `organization_id`, `queue`, `runner`, `locked_until`, `runs`, `last_run_at` | unique `(organization_id, queue)` |
| `matchmaking_ratings` | player and queue | `id`, `organization_id`, `queue`, `player_id`, `rating`, `deviation`, `volatility`, `games`, timestamps | unique `(organization_id, queue, player_id)` |
| `matchmaking_results` | result applied to the ratings | `id`, `organization_id`, `queue`, `result_key`, `created_at` | unique `(organization_id, queue, result_key)`; `(created_at)` |
| `matchmaking_outbox` | event of a matchup | `id`, `matchup_id` ULID, `event` (`found`, `assigned`), `attempts`, `locked_until`, `published_at`, `last_error`, `created_at` | unique `(matchup_id, event)`; `(published_at, id)` |

## Race-free on any number of app servers (owner's rule 4)

| Race | Design | Test |
| --- | --- | --- |
| A player joins twice at once, on two app servers | The unique index on open rows; `insert_or_ignore` in player id order | ✓ `tests/tickets.rs` |
| Two parties that share a player join at once | The same index; the fixed order means no deadlock, or MySQL's retries | ✓ |
| A cancel races the matcher's claim | Both are conditional `UPDATE`s on `searching`: one wins; the claim must count every row, so it rolls back, or the cancel is `AlreadyMatched` | ✓ against the claim's statement (`tickets::claim`); step 2 against the matcher |
| Two app servers match the same tickets | The queue's lease, and under it the counted claim, which rolls a second claim back | step 2 |
| A hand-off on two servers at once | The matchup's own lease; the hand-off keyed by `matchup.id` | step 2 |
| Two results of one player at once | Rating rows locked in player id order inside each result's transaction | step 3 |
| A result delivered twice | The result key inserted first, unique | step 3 |

The tests run several application instances on one database, as app servers, on SQLite,
PostgreSQL 16 and MySQL 8.4.
