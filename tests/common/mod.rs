//! A cluster of application instances in one process, sharing one database the way separate app
//! servers do: each `Application` has its own connection pool, container and clock, and the
//! database is the only thing they share. Every test gets a database of its own, migrated and
//! committed for real, so concurrent writes meet as they do in production.
//!
//! The database is SQLite in a file, or the server `TEST_DATABASE_URL` names, as CI's PostgreSQL
//! and MySQL jobs do: each test creates its own database there.

#![allow(dead_code, reason = "each test file uses some of these")]

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};

use laravel::db;
use laravel::event::{self, EventFake};
use laravel::foundation::ApplicationBuilder;
use laravel::model::model;
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use laravel_matchmaking::prelude::*;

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
