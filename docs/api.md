# Reference

Everything public in `laravel-matchmaking`. Why each piece is the way it is: [the API
sketch](api-sketch.md).

## Setup

```rust,ignore
MatchmakingServiceProvider::new() -> Self
    .queue(Queue) .routes::<U>() .tokens::<G>() .middleware(m) .broadcast()
Queue::define(name) -> Queue
Queue .teams(count, size) | .players(min, max) .rule(rule) .ticket_ttl(span) .ratings(system)
      .hand_off(impl HandOff) .hand_off_timeout(span)
GameServerHandOff::new() .region(r) .fleet(f) .label(k, v)    // feature game-server
laravel_matchmaking::migrations() -> Migrations              // feature organization
```

| Feature | What it adds |
| --- | --- |
| `game-server` | `GameServerHandOff`, and the listeners on laravel-game-server's `MatchCompleted` (the ratings) and `MatchAbandoned` (the tickets back) |
| `organization` | Everything per laravel-organization organization, failing closed with none current; `migrations()` for `DatabasePerOrganization`; with `game-server`, laravel-game-server's own `organization` feature |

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
| `.routes::<U: Matchable + Authenticatable>()` | The ticket route in the `web` group, for the `U` the session signs in |
| `.tokens::<G: RequestGuard<User: Matchable>>()` | The same route under `/api` in the `api` group, behind `Authenticate::via::<G>()`: no session, no cookie |
| `.middleware(m)` | Route middleware in front of both, such as a throttle |
| `.broadcast()` | `TicketUpdated` on each player's private channel when their ticket is matched, assigned, sent back to searching or expired |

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
| `MATCHMAKING_PATH` | `/matchmaking` | Where the ticket route is; the token route is under `/api` before it |
| `MATCHMAKING_PRUNE_AFTER_DAYS` | `7` | How long `matchmaking:prune` keeps a ticket that ended, a matchup, a published event and a result key: 1 to 3,650 |

## Types and calls

| Item | What it is |
| --- | --- |
| `Matchable` | The trait a player model implements, with no methods: its key, as text, is the player's id (1 to 64 characters, no control character, no space at either end) |
| `Party::of(players)`, `party.players()` | Several players on one ticket and one team; `join` takes a `&Party` or a `&M: Matchable` too |
| `Matchmaking::queue(name)` | A queue's handle, with no I/O |
| `.join(who) -> PendingJoin` `.regions(regions)` `.property(key, value)` `.await -> Ticket` | A `searching` ticket: up to 16 regions in order of preference, up to 32 properties in 4 KB of JSON, each nested 32 deep at most, every rule's property given, an `Overlap`'s a list of 1 to 32 strings or numbers |
| `.ticket_of(&player).await -> Option<Ticket>` | The player's latest ticket in the queue, open or not |
| `Ticket::find(id).await -> Option<Ticket>` | A ticket, by its ULID, whoever asks: check `ticket.players` before showing it |
| `ticket.cancel().await -> Ticket` | `searching` to `cancelled`; an ended ticket as it is; `AlreadyMatched` once matched; whoever asks |
| `ticket.matchup().await -> Option<Matchup>` | Its matchup, once matched |
| `Ticket { id, organization_id, queue, status, reason, players, rating, regions, properties, matchup_id, team, created_at, expires_at, ended_at }` | `Serialize`; `players` and `regions` are `Vec<String>`, `properties` a JSON object; `rating` is its players' mean; `team` is 1-based |
| `TicketStatus` | `Searching`, `Matched`, `Assigned`, `Cancelled`, `Expired` |
| `TicketReason`, `.message()` | Why it was sent back to searching or expired, kept once it's matched again: `NoMatch` ("No match was found in time."), `HandOffFailed` ("No game server was free in time.") |
| `Matchup` | Model of `matchmaking_matchups` (below) |
| `matchup.seat(player) -> Option<&Value>` | A player's own seat from the hand-off; never serialized |
| `MatchupStatus` | `Found` (final without a hand-off), `Assigned` (go and play), `Completed` (with `game-server`, its match's result came: played, its seats gone), `Failed` (its hand-off ran out, or its laravel-game-server match was abandoned) |
| `Team { players, rating }` | A matchup's team: its players, and their mean rating |
| `HandOff` | `async fn hand_off(&self, &Matchup) -> laravel::Result<Assignment>`: where a matchup plays; called outside any transaction, one server at a time, until it answers or `hand_off_timeout` passes |
| `Assignment::new(connection)` `.seat(player, seat)` | What every player gets, and what one player alone gets; a seat for a player not in the matchup is refused |
| `MatchFound { matchup }` | A matchup was found, after its commit, at least once; a listener's error fails `matchmaking:match` and it's sent again a minute later |
| `MatchAssigned { matchup }` | Its hand-off placed it, at least once; the seats aren't serialized, so a queued listener reads the matchup again: `Matchup::query().find(id)`, or with the `organization` feature `Matchup::scoped().find(id)` (`use laravel_organization::prelude::*`), as the guard refuses an unscoped query |
| `Ratings::of(&player, queue).await -> PlayerRating` | The player's rating, or the system's start, not saved (`id` 0, `games` 0) |
| `Ratings::record(queue, key)` `.team(players, place)` `.place(&player, place)` `.await -> Recorded { applied, ratings }` | A result, applied once per key: `applied` is `false` for a key applied already, `ratings` are its players' now, in the order it named them; place 1 is first and equal places draw; `Invalid` for no players, a team of none, one team, a player twice, more than 100 players, a place of 0, or a key empty, over 128 characters or with a control character |
| `PlayerRating` | Model of `matchmaking_ratings`: `rating`, `deviation`, `volatility`, `games` |
| `Matchmaking::channels::<U>(channel)` | Authorises `private-matchmaking.{player}` for the signed-in `U` of that id alone, in the app's channels file; with `organization`, `private-matchmaking.{organization}.{player}`, only while that organization is current |
| `GameServerHandOff` | A `HandOff` that allocates on laravel-game-server: in the matchup's region, else `.region(r)`'s (a matchup with neither fails its call); `.fleet(f)` and `.label(k, v)` narrow the servers; teams `1`, `2`, ..; `matchup.properties` as the session; `matchup.id` as the allocation key, and a match allocated with it on other teams or with another session is refused. Its connection is the `Allocation` without the join tokens, each player's seat their `Seat` |
| `laravel_matchmaking::migrations()` | The crate's migrations, for `DatabasePerOrganization::new().migrations(..)` |
| `testing::run_matcher().await` | One run of every queue, now; panics with the run's error |
| `testing::assert_queued`, `assert_matched`, `assert_not_queued` `(&player, queue)` `.in_organization(&organization)` `.await` | The player's latest ticket `searching`, `matched` or `assigned`, or none open, in the current organization or (feature `organization`) the one named; a failure says where the test asked and where the ticket is |

`Matchup`'s fields (a `Json<T>` derefs to its `T`, so `matchup.players.iter()` and
`matchup.players[0]` work; compare its `Vec` with `*matchup.players == ["1", "2"]` or
`matchup.players.0`):

| Field | Type | What it is |
| --- | --- | --- |
| `id` | `Ulid` | The matchup, and its event's id |
| `organization_id` | `i64` | `0` without the `organization` feature |
| `queue` | `String` | |
| `status` | `MatchupStatus` | |
| `region` | `Option<String>` | The first region its tickets share; `None` when none named one |
| `teams` | `Json<Vec<Team>>` | Balanced by rating |
| `players` | `Json<Vec<String>>` | Every player's id, by team |
| `tickets` | `Json<Vec<Ulid>>` | Its tickets, oldest first |
| `properties` | `serde_json::Value` | Each applied `Equal`'s value and `Overlap`'s shared elements |
| `connection` | `Option<serde_json::Value>` | What its hand-off gave every player |
| `hand_off_attempts` | `u32` | Every call |
| `hand_off_until` | `Option<Timestamp>` | When its hand-off gives up |
| `last_error` | `Option<String>` | The hand-off's last error |
| `found_at`, `created_at`, `updated_at` | `Timestamp` | |
| `assigned_at`, `completed_at` | `Option<Timestamp>` | `completed_at` with `game-server`, when its match's result came |

Each player's seat is `matchup.seat(player)`, never a field.

## The ticket route and the broadcast

```text
GET {MATCHMAKING_PATH}/tickets/{ticket}        .routes::<U>(), the web group
GET /api{MATCHMAKING_PATH}/tickets/{ticket}    .tokens::<G>(), the api group
200 {"data": {"id", "queue", "status", "reason", "players", "regions", "created_at", "expires_at",
              "matchup": null | {"id", "status", "region", "teams": [{"players"}, ..], "connection",
                                 "completed_at", "seat"}}}
Cache-Control: no-store
404 {"message": "We can't find that ticket.", "error": "unknown_ticket", "ticket_id": ".."}
TicketUpdated on private-matchmaking.{player}: {"player", "ticket"}, the route's data without "seat"
               on private-matchmaking.{organization}.{player} with the organization feature
```

The route answers a ticket only to a player on it; any other id, a ULID or not, is `404`. The
`matchup` is shown while the ticket is `matched` or `assigned`, with the matchup's `status`:
`found`, `assigned` (go and play) or `completed` (played, with `completed_at`). `connection` and
`seat` are `null` until it's assigned, and `seat` is the signed-in player's own, until the match
was played. The teams are their players
alone, without their ratings. A guest is laravel's `401`.
The broadcast is queued and carries no seat; one that fails is logged at `warn`, and a player whose
id a channel name can't hold gets none.

## laravel-game-server's events

| Event | What the listener does |
| --- | --- |
| `MatchCompleted` | Marks the `assigned` matchup `completed`, with `completed_at` and its seats dropped, and records the result in its queue's ratings, keyed by the match's id, so once; a team's place is its best player's. A queue that's gone is skipped with a `warn` |
| `MatchAbandoned` | Leaves a `completed` matchup alone; fails the `assigned` matchup; each ticket goes back to `searching` at the front with `hand_off_failed` while its TTL lasts and its players have no other open ticket, and otherwise expires with `hand_off_failed`. Conditional, so a second delivery finishes the first |

Each acts only on a match a `GameServerHandOff` placed: its allocation key is a matchup of the
organization dispatched as, whose connection is that match. The app's own listeners on these
events run as that organization too, on its database with `DatabasePerOrganization`: read central
tables, such as the users, with laravel-organization's `central(|| User::find(id))`.

## Organizations

With the `organization` feature every call above runs in laravel-organization's current
organization, and with none current is `Config` naming the call: `join`, `ticket_of`,
`Ticket::find`, `ticket.cancel()`, `ticket.matchup()`, `Ratings::of`, `Ratings::record` and the
ticket route (a `500`); the `testing` assertions panic saying so. `Ticket`'s rows, `Matchup` and `PlayerRating` are
`#[belongs_to_organization]`, so the guard refuses a query of them that names no organization.
`matchmaking:match` runs each organization that isn't trashed or suspended as that organization,
and `matchmaking:prune` every organization's rows; with `DatabasePerOrganization`, each in the
organization's own database, and only the organizations `matchmaking_organizations` lists: a join
and tickets sent back to searching list theirs after their commit, and a run that leaves one
nothing to do takes it off. A ticket whose server died between its commit and that write waits
unmatched until its TTL. One organization's failure doesn't stop the others' runs or prunes.
Don't use `DatabasePerOrganization` with laravel-game-server 0.1.0: it refuses its match servers'
registration there (README "Organizations"). `DatabasePerOrganization::new()` takes
`.migrations(laravel_matchmaking::migrations())` beside your own `.migrations(..)`: each call adds
a set.

## Commands

| Command | Schedule | What it does |
| --- | --- | --- |
| `matchmaking:match` | every second, on every server | Each organization's queues, each under its own 30 s lease: expiry, failed hand-offs, hand-offs left over, matching, the claims, then `MatchFound` and the hand-offs; then the events earlier runs left. A queue's error or a listener's fails the run once every queue ran |
| `matchmaking:prune` | daily, on every server | Deletes ticket rows that ended, matchups, published outbox rows and result keys older than `MATCHMAKING_PRUNE_AFTER_DAYS`, 1,000 a statement; ratings stay |

Each prints one line, at `info`, which the console writes to stderr, so a test reads it with
`assert_error_output_contains`:

```text
matchmaking:match  Matchups found: 1; assigned: 1; failed their hand-off: 0. Players' tickets expired: 0. Queues run: 1; held by another server: 0.
matchmaking:prune  Pruned 5 ticket rows, 1 matchup, 2 published events and 2 result keys older than 7 days.
```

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

Every table has `organization_id` (`0` without the `organization` feature), first in the indexes
an organization's queries use.
`player_id` and `result_key` compare exactly on every database: on MySQL and MariaDB they have a
binary collation, as MySQL's default ignores case and accents.

| Table | One row per | Unique |
| --- | --- | --- |
| `matchmaking_tickets` | player of a ticket; a party's rows share `ticket_id` | `(organization_id, queue, player_id, queued)`, `queued` 1 while open and `NULL` after |
| `matchmaking_matchups` | matchup; `seats` encrypted with the app key | `id` |
| `matchmaking_queues` | queue and organization: the matcher's lease | `(organization_id, queue)` |
| `matchmaking_ratings` | player and queue | `(organization_id, queue, player_id)` |
| `matchmaking_results` | result applied to the ratings | `(organization_id, queue, result_key)` |
| `matchmaking_outbox` | event of a matchup, published at least once by its organization's run | `(matchup_id, event)` |
| `matchmaking_organizations` | organization matchmaking has been in, on the central database with `DatabasePerOrganization` (empty otherwise): `noted` while it has work | `organization_id` |
