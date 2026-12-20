//! A cluster of application instances in one process, sharing one database the way separate app
//! servers do: each `Application` has its own connection pool, container and clock, and the
//! database is the only thing they share. Every test gets a database of its own, migrated and
//! committed for real, so concurrent writes meet as they do in production.
//!
//! The database is SQLite in a file, or the server `TEST_DATABASE_URL` names, as CI's PostgreSQL
//! and MySQL jobs do: each test creates its own database there.
//!
//! Beside it, what the tests share: the queues, a player who signs in on the web or with a token,
//! hand-offs that place a matchup or never can, and matchups written as the matcher leaves them.

#![allow(dead_code, reason = "each test file uses some of these")]

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};

use laravel::auth::{Authenticatable, RequestGuard, UserProvider};
use laravel::db::{self, Json, col, values};
use laravel::event::{self, EventFake};
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::http::Request;
use laravel::model::model;
use laravel::str::Ulid;
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use laravel_matchmaking::prelude::*;
use serde_json::{Value, json};

/// The queues most tests use: a duel, a 2v2 by rating and version, a free-for-all on shared maps.
pub fn queues() -> MatchmakingServiceProvider {
    MatchmakingServiceProvider::new()
        .queue(Queue::define("duel").teams(2, 1).ticket_ttl(60.seconds()))
        .queue(
            Queue::define("ranked-2v2")
                .teams(2, 2)
                .rule(
                    Rating::within(100)
                        .widen_by(50)
                        .every(10.seconds())
                        .up_to(400),
                )
                .rule(Equal::on("version")),
        )
        .queue(
            Queue::define("brawl")
                .players(3, 6)
                .rule(Overlap::on("maps")),
        )
}

/// A player: the tests' users, which need no row to queue.
#[model(table = "users")]
#[derive(serde::Deserialize)]
pub struct User {
    pub id: u64,
}

impl Matchable for User {}

/// The player `id`, as a read of their row would give it.
pub fn user(id: u64) -> User {
    serde_json::from_value(serde_json::json!({ "id": id })).expect("a user")
}

/// Several instances of one application on one database.
pub struct Cluster {
    pub apps: Vec<Application>,
    pub url: String,
    database: Database,
}

/// Where a test's database lives, to delete it afterwards.
enum Database {
    File(String),
    /// The server's URL and the database's name.
    Server(String, String),
}

impl Cluster {
    /// The first instance, for work that any instance could do.
    pub fn app(&self) -> &Application {
        &self.apps[0]
    }

    /// Run `work` on instance `i`, as a request to that server would.
    pub async fn on<T>(&self, i: usize, work: impl AsyncFnOnce() -> T) -> T {
        self.apps[i % self.apps.len()].scope(work).await
    }

    /// Move every instance's clock to `time`, where it stands still.
    pub fn travel_to(&self, time: &str) {
        let at: Timestamp = time
            .parse()
            .expect("a timestamp such as 2026-12-20T09:00:00Z");
        for app in &self.apps {
            app.travel_to(at);
        }
    }

    /// Every result of `work`, run once for each of `n` requests, spread over the servers, all
    /// at once.
    pub async fn race<T: Send + 'static>(
        &self,
        n: usize,
        work: impl Fn(usize) -> Pin<Box<dyn Future<Output = T> + Send>>,
    ) -> Vec<T> {
        let tasks: Vec<_> = (0..n)
            .map(|i| {
                let app = self.apps[i % self.apps.len()].clone();
                let job = work(i);
                tokio::spawn(async move { app.scope(async || job.await).await })
            })
            .collect();
        let mut results = Vec::with_capacity(n);
        for task in tasks {
            results.push(task.await.expect("a request panicked"));
        }
        results
    }

    /// Opens every instance's connections, so a race's requests meet at once rather than each
    /// waiting to connect.
    pub async fn warm(&self) {
        self.race(self.apps.len() * 4, |_| {
            Box::pin(async {
                db::table("matchmaking_tickets").count().await.unwrap();
            })
        })
        .await;
    }

    /// A fake of every event on each instance.
    pub async fn fakes(&self) -> Vec<EventFake> {
        let mut fakes = Vec::new();
        for i in 0..self.apps.len() {
            fakes.push(self.on(i, async || event::fake()).await);
        }
        fakes
    }

    /// How many rows `table` has where `column` is `value`.
    pub async fn count(&self, table: &str, column: &str, value: &str) -> u64 {
        let (table, column, value) = (table.to_owned(), column.to_owned(), value.to_owned());
        self.on(0, async move || {
            db::table(table)
                .filter(db::col(column).eq(value))
                .count()
                .await
                .unwrap()
        })
        .await
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        match &self.database {
            Database::File(file) => {
                for suffix in ["", "-wal", "-shm"] {
                    let _ = std::fs::remove_file(format!("{file}{suffix}"));
                }
            }
            // A runtime of its own, as `Drop` can't await, connected to the server's own
            // database, as a database can't be dropped from inside it.
            Database::Server(server, name) => {
                let (server, name) = (server.clone(), name.clone());
                let dropped = std::thread::spawn(move || {
                    let (maintenance, sql) = if server.starts_with("postgres") {
                        (
                            "postgres",
                            format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"),
                        )
                    } else {
                        ("mysql", format!("DROP DATABASE IF EXISTS `{name}`"))
                    };
                    let app = Application::configure()
                        .for_testing(env!("CARGO_MANIFEST_DIR"))
                        .with_env("DATABASE_URL", format!("{server}/{maintenance}"))
                        .create();
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("a runtime to drop the database");
                    runtime.block_on(app.scope(async || {
                        db::default_connection()?
                            .query(db::AssertSqlSafe(sql))
                            .statement()
                            .await
                    }))
                });
                if let Ok(Err(error)) = dropped.join() {
                    eprintln!("couldn't drop the test database: {error}");
                }
            }
        }
    }
}

static DATABASES: AtomicU64 = AtomicU64::new(0);

/// A new database's URL: a file for SQLite, or a database on `TEST_DATABASE_URL`'s server. The
/// name is the crate's own, never `{database}_{n}` of an app's copies.
fn new_database() -> (String, Database) {
    let name = format!(
        "matchmaking_test_{}_{}",
        std::process::id(),
        DATABASES.fetch_add(1, Ordering::Relaxed)
    );
    match std::env::var("TEST_DATABASE_URL") {
        Ok(url) => {
            let (server, _) = url
                .rsplit_once('/')
                .expect("TEST_DATABASE_URL names a database");
            (
                format!("{server}/{name}"),
                Database::Server(server.to_owned(), name),
            )
        }
        Err(_) => {
            let file = std::env::temp_dir().join(format!("{name}.sqlite"));
            let file = file.to_string_lossy().into_owned();
            (
                format!("sqlite://{file}?mode=rwc&journal_mode=wal&busy_timeout=20000"),
                Database::File(file),
            )
        }
    }
}

/// The app key every instance shares, as an app's servers do: the matchups' seats are encrypted
/// with it. Not a secret: the bytes 0 to 31.
const APP_KEY: &str = "base64:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

/// An instance's settings, without the crate's provider.
pub fn application(url: &str) -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_KEY", APP_KEY),
            ("DATABASE_URL", url),
            ("DB_MAX_CONNECTIONS", "4"),
        ])
}

/// `n` instances on a new, migrated database, with [`queues`].
pub async fn cluster(n: usize) -> Cluster {
    cluster_of(n, queues()).await
}

/// `n` instances on a new, migrated database, with `provider`.
pub async fn cluster_of(n: usize, provider: MatchmakingServiceProvider) -> Cluster {
    cluster_with(n, |url, _| {
        let provider = provider.clone();
        application(url).with_providers(move |providers| {
            providers.add(provider);
        })
    })
    .await
}

/// `n` instances on a new, migrated database, each made by `make` from the database's URL and
/// the instance's number.
pub async fn cluster_with(n: usize, make: impl Fn(&str, usize) -> ApplicationBuilder) -> Cluster {
    let (url, database) = new_database();
    let apps: Vec<Application> = (0..n).map(|i| make(&url, i).create()).collect();
    apps[0]
        .command("migrate:fresh --force")
        .await
        .assert_successful();
    Cluster {
        apps,
        url,
        database,
    }
}

/// The crate's error inside a `laravel::Error`, or a panic naming the error that isn't one.
pub fn error(error: &laravel::Error) -> Error {
    Error::from_laravel(error)
        .cloned()
        .unwrap_or_else(|| panic!("not the crate's error: {error}"))
}

/// Every player plays at one address, each with a token of their own.
#[derive(Clone)]
pub struct Seats;

impl HandOff for Seats {
    async fn hand_off(&self, matchup: &Matchup) -> laravel::Result<Assignment> {
        let mut assignment = Assignment::new(json!({ "address": "203.0.113.7" }));
        for player in matchup.players.iter() {
            assignment = assignment.seat(player, json!({ "token": format!("secret-{player}") }));
        }
        Ok(assignment)
    }
}

/// No server is ever free.
#[derive(Clone)]
pub struct Busy;

impl HandOff for Busy {
    async fn hand_off(&self, _: &Matchup) -> laravel::Result<Assignment> {
        Err(laravel::Error::msg("no server is ready in eu"))
    }
}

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
