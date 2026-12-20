# Reference

Everything public in `laravel-matchmaking`. Pass 1 is in progress: a row marked with a step is
designed (in [the API sketch](api-sketch.md)) and built by that step.

## Setup

```rust,ignore
MatchmakingServiceProvider::new() -> Self
    .queue(Queue) .routes::<U>() .tokens::<G>() .middleware(m) .broadcast()
Queue::define(name) -> Queue
Queue .teams(count, size) | .players(min, max) .rule(rule) .ticket_ttl(span) .ratings(system)
      .hand_off(impl HandOff) .hand_off_timeout(span)
```

| Queue setting | Default | Bounds |
| --- | --- | --- |
| name | | 1 to 64 of `a-z`, `0-9`, `-`, `_`, `.`; one queue per name |
| `teams(count, size)` | | 2 to 8 teams of 1 to 50, 100 players in all at most; a party has `size` players at most |
| `players(min, max)` | | 2 ≤ min ≤ max ≤ 100, each ticket its own team; one of `teams` or `players` |
| `rule` | none | one `Rating` rule; one rule per property |
| `ticket_ttl` | 5 minutes | whole seconds, 10 s to 1 hour |
| `ratings` | `Glicko2::new()` | `Glicko2::new().tau(t)`, `Elo::new().k(k)`, `WengLin::new().beta(b)`: each finite, above 0 |
| `hand_off` | none: tickets stop at `matched` | |
| `hand_off_timeout` | 30 s | whole seconds, 1 s to 10 minutes, shorter than the TTL |

| Provider setter | What it does |
| --- | --- |
| `.routes::<U: Matchable + Authenticatable>()` | The ticket route in the `web` group, for the signed-in `U` (step 4) |
| `.tokens::<G: RequestGuard<User: Matchable>>()` | The same route under `/api`, behind `Authenticate::via::<G>()`, no session (step 4) |
| `.middleware(m)` | Route middleware in front of both, such as a throttle (step 4) |
| `.broadcast()` | `TicketUpdated` on each player's private channel (step 4) |

## Rules

| Rule | What a matchup keeps |
| --- | --- |
| `Rating::within(points)` `.widen_by(points)` `.every(span)` `.up_to(points)` | Its ticket ratings' spread at most the longest-waiting ticket's window: `within + widen_by × ⌊wait ÷ every⌋`, never past `up_to`; `widen_by` and `every` together, `every` whole seconds of 1 s to 1 hour, `up_to` ≥ `within` |
| `Equal::on(property)` | Every ticket's `property` the same JSON value |
| `Overlap::on(property)` | Every ticket's `property` a list of strings or numbers, sharing one element at least |
| any rule `.optional_after(span)` | The rule no longer applies once the longest-waiting ticket waited `span`: 1 s to 1 hour |

## Settings (`MatchmakingConfig`)

| Variable | Default | What it sets |
| --- | --- | --- |
| `MATCHMAKING_PATH` | `/matchmaking` | Where the ticket route is (step 4) |
| `MATCHMAKING_PRUNE_AFTER_DAYS` | `7` | How long `matchmaking:prune` keeps a ticket that ended and a matchup (step 4): 1 to 3,650 |

## Types and calls

| Item | What it is |
| --- | --- |
| `Matchable` | The trait a player model implements, with no methods: its key, as text, is the player's id (1 to 64 characters, no control character, no space at either end) |
| `Party::of(players)`, `party.players()` | Several players on one ticket and one team; `join` takes a `&Party` or a `&M: Matchable` too |
| `Matchmaking::queue(name)` | A queue's handle, with no I/O |
| `.join(who) -> PendingJoin` `.regions(regions)` `.property(key, value)` `.await -> Ticket` | A `searching` ticket: up to 16 regions in order of preference, up to 32 properties in 4 KB of JSON, every rule's property given |
| `.ticket_of(&player).await -> Option<Ticket>` | The player's latest ticket in the queue, open or not |
| `Ticket::find(id).await -> Option<Ticket>` | A ticket, by its ULID |
| `ticket.cancel().await -> Ticket` | `searching` to `cancelled`; an ended ticket as it is; `AlreadyMatched` once matched |
| `ticket.matchup().await -> Option<Matchup>` | Its matchup, once matched |
| `Ticket { id, organization_id, queue, status, reason, players, rating, regions, properties, matchup_id, team, created_at, expires_at, ended_at }` | `Serialize`; `rating` is its players' mean; `team` is 1-based |
| `TicketStatus` | `Searching`, `Matched`, `Assigned`, `Cancelled`, `Expired` |
| `TicketReason`, `.message()` | Why it expired: `NoMatch` ("No match was found in time."), `HandOffFailed` ("No game server was free in time.") |
| `Matchup` | Model of `matchmaking_matchups`: `id`, `organization_id`, `queue`, `status`, `region`, `teams`, `players`, `tickets`, `properties`, `connection`, `hand_off_attempts`, `hand_off_until`, `last_error`, `found_at`, `assigned_at`, timestamps |
| `matchup.seat(player) -> Option<&Value>` | A player's own seat from the hand-off; never serialized |
| `MatchupStatus` | `Found`, `Assigned`, `Failed` |
| `Team { players, rating }` | A matchup's team and its total rating |
| `HandOff` | `async fn hand_off(&self, &Matchup) -> laravel::Result<Assignment>`: where a matchup plays (step 2 calls it) |
| `Assignment::new(connection)` `.seat(player, seat)` | What every player gets, and what one player alone gets |
| `MatchFound { matchup }` | A matchup was found, after its commit, at least once (step 2 sends it) |
| `MatchAssigned { matchup }` | Its hand-off placed it, at least once (step 2 sends it) |
| `Ratings::of(&player, queue).await -> PlayerRating` | The player's rating, the system's start if none (step 3) |
| `Ratings::record(queue, key)` `.team(players, place)` `.place(&player, place)` `.await -> Recorded { applied, ratings }` | A result, applied once per key (step 3) |
| `PlayerRating` | Model of `matchmaking_ratings`: `rating`, `deviation`, `volatility`, `games` |
| `testing::run_matcher().await` | One run of every queue, now (step 2) |
| `testing::assert_queued`, `assert_matched`, `assert_not_queued` `(&player, queue).await` | Where a player's latest ticket is (step 4) |

## Commands

| Command | Schedule | What it does |
| --- | --- | --- |
| `matchmaking:match` | every second, on every server | Each queue under its own lease: expiry, hand-offs, matching (step 2) |
| `matchmaking:prune` | daily | Deletes ended tickets, matchups, published outbox rows and result keys older than `MATCHMAKING_PRUNE_AFTER_DAYS` (step 4) |

## Errors

| Variant | Status | Code | `message()` |
| --- | --- | --- | --- |
| `UnknownQueue { queue }` | 404 | `unknown_queue` | We can't find that queue. |
| `UnknownTicket { ticket_id }` | 404 | `unknown_ticket` | We can't find that ticket. |
| `AlreadyQueued { queue, player, ticket_id }` | 409 | `already_queued` | You're in this queue already. |
| `AlreadyMatched { ticket_id, matchup_id }` | 409 | `already_matched` | Your match is found already. |
| `Invalid { reason, message }` | 422 | `invalid_matchmaking_input` | the reason, such as "That party has a player twice." |
| `Config { setting, message }` | 500 | `matchmaking_misconfigured` | Matchmaking isn't set up yet. |

`MatchmakingError` checks each on a `laravel::Error`: `is_unknown_queue()`, `is_unknown_ticket()`,
`is_already_queued()`, `is_already_matched()`, `is_invalid_matchmaking_input()`,
`is_matchmaking_misconfigured()`. `Error::from_laravel(&error)` gets the error back. A request that
expects JSON gets `{"message", "error", ..fields}`; only `Config` is reported.

## Tables

Every table has `organization_id` (`0` without the `organization` feature) first in its indexes.

| Table | One row per | Unique |
| --- | --- | --- |
| `matchmaking_tickets` | player of a ticket; a party's rows share `ticket_id` | `(organization_id, queue, player_id, queued)`, `queued` 1 while open and `NULL` after |
| `matchmaking_matchups` | matchup; `seats` encrypted with the app key | `id` |
| `matchmaking_queues` | queue and organization: the matcher's lease | `(organization_id, queue)` |
| `matchmaking_ratings` | player and queue | `(organization_id, queue, player_id)` |
| `matchmaking_results` | result applied to the ratings | `(organization_id, queue, result_key)` |
| `matchmaking_outbox` | event of a matchup, published at least once | `(matchup_id, event)` |
