# Changelog

## 0.3.0

Released on 2026-12-27, for Laravel Rust 0.7. For Laravel Rust 0.5, stay on 0.2.

- **Laravel Rust 0.7.0**, skipping 0.6: `laravel-rust` is `=0.7.0`; the `game-server` feature needs
  laravel-game-server 0.3 and the `organization` feature laravel-organization 0.6. No public API of
  this crate changed, and there are no migrations: it built on 0.7.0 as it was.
- **Upgrading**: move the application to Laravel Rust 0.7.0 with its upgrade guide, its 0.6.0
  section first, with the releases of those packages above, and set `laravel-matchmaking = "0.3"`.

## 0.2.0

Released on 2026-12-23, for Laravel Rust 0.5. For Laravel Rust 0.4, stay on 0.1.

- **Laravel Rust 0.5.0**: `laravel-rust` is `=0.5.0`; the `game-server` feature needs
  laravel-game-server 0.2 and the `organization` feature laravel-organization 0.5 (they were 0.1
  and 0.3). No public API of this crate changed.
- **Writes outside a transaction**: Laravel 0.5 runs a write again after a dropped connection, so
  one the database already committed can apply twice. The lease takes (a queue's run, a matchup's
  hand-off, an outbox row's publish) are conditional, so a repeat finds the lease held and skips
  that run; it counts one `runs` or `attempts` and goes out again when the lease ends. Every other
  write outside a transaction is a conditional update, an `insert_or_ignore` or an upsert, so a
  repeat changes nothing.
- **Removed `RUST_MIN_STACK`** from `.cargo/config.toml` and CI: Laravel 0.5 keeps large futures
  off the stack of a debug build, and the suite passes without it on SQLite, PostgreSQL and MySQL.

## 0.1.0

Released on 2026-12-20, the first release, on Laravel Rust 0.4.

Matchmaking for games: players and parties join queues defined in code, the matcher puts them
into matchups by skill rating and region with rules that widen as they wait, a hand-off places
each matchup where it plays, and ratings update from the results.

- **Queues defined in code**: `Queue::define(name)` with `teams(count, size)` or `players(min, max)`,
  the rules `Rating::within(..).widen_by(..).every(..).up_to(..)`, `Equal::on(..)` and
  `Overlap::on(..)` with `optional_after`, a ticket TTL, a rating system and a hand-off. Boot
  refuses a queue that can't work, naming what to fix.
- **Tickets**: `Matchmaking::queue(name).join(&player)` or a `Party::of([..])`, with regions in
  order of preference and properties; one open ticket per player per queue on any number of app
  servers (`AlreadyQueued`); `ticket.cancel()` (`AlreadyMatched` once matched); `Ticket::find`,
  `ticket_of` and `ticket.matchup()`.
- **The matcher**, `matchmaking:match` every second on every server, each queue under its own
  lease: expiry, matchups built around the longest-waiting ticket with the rules, a shared region,
  one backtrack and teams balanced by rating, claimed so no ticket is ever in two matchups, and
  `MatchFound` through an outbox, at least once.
- **The hand-off**: `impl HandOff` places a matchup where it plays, with a connection for every
  player and a seat for each, encrypted with the app key, and `MatchAssigned`. A hand-off that
  fails is retried until its timeout, then the tickets go back to the front, or expire with
  `hand_off_failed` once their TTL runs out.
- **Delivery**: `GET {MATCHMAKING_PATH}/tickets/{ticket}` for the session's player
  (`.routes::<User>()`) and under `/api` for token clients (`.tokens::<G>()`), with each player's
  own seat alone; `.broadcast()` sends `TicketUpdated` on `private-matchmaking.{player}`, which
  `Matchmaking::channels::<User>` authorises.
- **Ratings**: `Ratings::of` and `Ratings::record(queue, key).team(..)` with Glicko-2, Elo or
  Weng-Lin from `skillratings`; a result applies once per key, and two results of one player at
  once are both applied.
- **`matchmaking:prune`**, daily: ended tickets, matchups, published events and result keys older
  than `MATCHMAKING_PRUNE_AFTER_DAYS`.
- **Limits from a security review**: a ticket's property nests 32 deep at most and an `Overlap`
  list has 32 elements at most; a result has 100 players at most; player ids and result keys
  compare exactly on MySQL too; the ticket route answers `Cache-Control: no-store` and shows teams
  without their ratings; a queue whose run fails doesn't stop the others; a queue may gain or lose
  its hand-off between deploys.
- **The `game-server` feature**: `GameServerHandOff` allocates each matchup a match on
  laravel-game-server 0.1.1 (which also runs under `DatabasePerOrganization`), keyed by
  `matchup.id`, with each player's `Seat` as their seat;
  `NoServerReady` is the routine retry. `MatchCompleted` marks the matchup `completed`
  (`completed_at`, its seats dropped), so the ticket route tells "you played" from "go and play",
  and records the players' ratings once per match; `MatchAbandoned` puts the tickets back at the
  front while their TTL lasts, or expires them with `hand_off_failed`.
- **The `organization` feature**: everything per laravel-organization 0.3 organization, behind its
  guard, failing closed (`Config`) with none current; the channel is
  `private-matchmaking.{organization}.{player}`; the matcher runs each organization that isn't
  trashed or suspended as itself; `migrations()` for `DatabasePerOrganization`, where the central
  database lists the organizations with work, so the matcher reaches their databases alone.
- **Testing**: `testing::run_matcher`, `assert_queued`, `assert_matched`, `assert_not_queued`,
  each with `.in_organization(&organization)` under the `organization` feature.
- Tested with several apps as servers on SQLite, PostgreSQL 16 and MySQL 8.4, with a real match
  server against a real app over HTTP.
