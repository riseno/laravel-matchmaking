use std::fmt;
use std::sync::Arc;

use laravel::auth::{Authenticatable, RequestGuard};
use laravel::config::{Config, Env, Section};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;
use laravel::http::{
    IntoMiddleware, IntoResponse, Json, MiddlewareGroup, Request, Response, StatusCode,
};

use crate::models::queue::Queues;
use crate::{Error, Matchable, Queue};

laravel::db::migrations!(pub(crate) fn migrations = "database/migrations");

/// A route registration the provider keeps until `register`.
type Routes = Arc<dyn Fn(&mut Registrar, &MiddlewareGroup) + Send + Sync>;

/// Registers matchmaking: the `matchmaking_*` migrations, the queues, the matcher every second
/// (`matchmaking:match`) and the prune daily, the ticket route if it's asked for, and renders the
/// crate's refusals as JSON. Booting fails, with an error that names what to fix, for a queue that
/// can't work and a setting out of range.
///
/// ```no_run
/// use laravel::Application;
/// use laravel::time::ToSpan;
/// use laravel_matchmaking::prelude::*;
///
/// let app = Application::configure().with_providers(|providers| {
///     providers.add(
///         MatchmakingServiceProvider::new()
///             .queue(Queue::define("ranked-2v2").teams(2, 2).rule(Rating::within(100).widen_by(50).every(10.seconds())))
///             .queue(Queue::define("brawl").players(4, 8)),
///     );
/// });
/// # let _ = app;
/// ```
#[derive(Clone, Default)]
pub struct MatchmakingServiceProvider {
    queues: Vec<Queue>,
    routes: Option<Routes>,
    tokens: Option<Routes>,
    middleware: MiddlewareGroup,
    broadcast: bool,
}

impl MatchmakingServiceProvider {
    /// The provider, with no queues yet.
    ///
    /// ```
    /// let provider = laravel_matchmaking::MatchmakingServiceProvider::new();
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add `queue`, which players join by its name. Boot refuses two queues of one name.
    ///
    /// ```
    /// use laravel_matchmaking::prelude::*;
    ///
    /// let provider = MatchmakingServiceProvider::new().queue(Queue::define("duel").teams(2, 1));
    /// ```
    #[must_use]
    pub fn queue(mut self, queue: Queue) -> Self {
        self.queues.push(queue);
        self
    }

    /// Register `GET {MATCHMAKING_PATH}/tickets/{ticket}` in the `web` group, where the app's
    /// session guard signs in the player, a `U`: it answers a ticket the player is on, with their
    /// own seat once it's assigned.
    ///
    /// ```no_run
    /// # use laravel::auth::{Authenticatable, RememberToken};
    /// # use laravel::hash::PasswordHash;
    /// # use laravel::model::model;
    /// # use laravel_matchmaking::prelude::*;
    /// # #[model]
    /// # #[derive(Authenticatable)]
    /// # pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: PasswordHash, #[serde(skip)] pub remember_token: Option<RememberToken> }
    /// # impl Matchable for User {}
    /// let provider = MatchmakingServiceProvider::new()
    ///     .queue(Queue::define("duel").teams(2, 1))
    ///     .routes::<User>();
    /// ```
    #[must_use]
    pub fn routes<U: Matchable + Authenticatable>(mut self) -> Self {
        self.routes = Some(Arc::new(crate::http::register::<U>));
        self
    }

    /// Register the ticket route again for game clients that sign in with a bearer token through
    /// the app's guard `G`: under `/api`, behind `Authenticate::via::<G>()`, with no session and
    /// no cookie.
    ///
    /// ```no_run
    /// # use laravel::auth::{Authenticatable, RememberToken, RequestGuard};
    /// # use laravel::hash::PasswordHash;
    /// # use laravel::model::model;
    /// # use laravel_matchmaking::prelude::*;
    /// # #[model]
    /// # #[derive(Authenticatable)]
    /// # pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: PasswordHash, #[serde(skip)] pub remember_token: Option<RememberToken> }
    /// # impl Matchable for User {}
    /// # pub struct GameTokens;
    /// # impl RequestGuard for GameTokens {
    /// #     type User = User;
    /// #     async fn user(&self, _: &mut laravel::http::Request) -> laravel::Result<Option<User>> { Ok(None) }
    /// # }
    /// let provider = MatchmakingServiceProvider::new()
    ///     .queue(Queue::define("duel").teams(2, 1))
    ///     .tokens::<GameTokens>();
    /// ```
    #[must_use]
    pub fn tokens<G: RequestGuard<User: Matchable>>(mut self) -> Self {
        self.tokens = Some(Arc::new(crate::http::register_tokens::<G>));
        self
    }

    /// Route middleware in front of the ticket route, both the `web` one and the token one, such
    /// as a rate limit for clients that poll it.
    ///
    /// ```no_run
    /// # use laravel::auth::{Authenticatable, RememberToken};
    /// # use laravel::hash::PasswordHash;
    /// # use laravel::model::model;
    /// # use laravel_matchmaking::prelude::*;
    /// # #[model]
    /// # #[derive(Authenticatable)]
    /// # pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: PasswordHash, #[serde(skip)] pub remember_token: Option<RememberToken> }
    /// # impl Matchable for User {}
    /// use laravel::http::middleware::Throttle;
    ///
    /// let provider = MatchmakingServiceProvider::new()
    ///     .queue(Queue::define("duel").teams(2, 1))
    ///     .routes::<User>()
    ///     .middleware(Throttle::per_minute(120));
    /// ```
    #[must_use]
    pub fn middleware(mut self, middleware: impl IntoMiddleware) -> Self {
        self.middleware.append(middleware);
        self
    }

    /// Broadcast each player's ticket on `private-matchmaking.{player}` when it's matched,
    /// assigned, sent back to searching or expires, for clients that listen rather than poll: the
    /// route's body without the seat, which the player reads from the route.
    ///
    /// ```
    /// let provider = laravel_matchmaking::MatchmakingServiceProvider::new().broadcast();
    /// ```
    #[must_use]
    pub const fn broadcast(mut self) -> Self {
        self.broadcast = true;
        self
    }
}

impl fmt::Debug for MatchmakingServiceProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MatchmakingServiceProvider")
            .field("queues", &self.queues)
            .field("routes", &self.routes.is_some())
            .field("tokens", &self.tokens.is_some())
            .field("broadcast", &self.broadcast)
            .finish_non_exhaustive()
    }
}

impl ServiceProvider for MatchmakingServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.migrations().add(migrations());
        app.instance(Queues::new(&self.queues));
        // A refusal tells a JSON client what it is and why, in plain words, and leaves the
        // developer's message, which names the calls to make, to the debug log.
        app.errors().render(render);
        crate::console::register(app);
        if self.broadcast {
            crate::events::broadcast::register(app);
        }
        #[cfg(feature = "game-server")]
        crate::integrations::game_server::register(app);
        if let Some(routes) = &self.routes {
            routes(app, &self.middleware);
        }
        if let Some(tokens) = &self.tokens {
            tokens(app, &self.middleware);
        }
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        app.config().section::<MatchmakingConfig>().check()?;
        Queues::check(&self.queues)?;
        Ok(())
    }
}

/// `refusal`'s answer to a request that expects JSON; a `Config` error renders as any failure.
fn render(refusal: &Error, request: &Request, status: StatusCode) -> Option<Response> {
    if matches!(refusal, Error::Config { .. }) {
        return None;
    }
    // The message may echo a player's or a ticket's id from a request: one line in the log.
    let message = refusal.to_string().replace(char::is_control, " ");
    tracing::debug!(error = refusal.code(), "{message}");
    request
        .expects_json()
        .then(|| (status, Json(refusal.body())).into_response())
}

/// The crate's settings, read from these variables, then changed in code if the app likes:
///
/// | Variable | Default | What it sets |
/// | --- | --- | --- |
/// | `MATCHMAKING_PATH` | `/matchmaking` | Where the ticket route is |
/// | `MATCHMAKING_PRUNE_AFTER_DAYS` | `7` | How long `matchmaking:prune` keeps a ticket that ended and a matchup: 1 to 3,650 |
///
/// Boot refuses a setting out of range.
///
/// ```no_run
/// use laravel::Application;
/// use laravel_matchmaking::prelude::*;
///
/// # fn example() {
/// Application::configure().with_config(|config, _env| {
///     let matchmaking = config.section_mut::<MatchmakingConfig>();
///     matchmaking.path = "/api/matchmaking".to_owned();
/// });
/// # }
/// ```
#[derive(Clone, Debug, Section)]
#[non_exhaustive]
pub struct MatchmakingConfig {
    /// Where the ticket route is, such as `/matchmaking`.
    #[env("MATCHMAKING_PATH", default = "/matchmaking")]
    pub path: String,
    /// How many days `matchmaking:prune` keeps a ticket that ended, and a matchup.
    #[env("MATCHMAKING_PRUNE_AFTER_DAYS", default = 7)]
    pub prune_after_days: u32,
}

impl MatchmakingConfig {
    /// The settings' error, if one is out of range.
    fn check(&self) -> Result<(), Error> {
        let path = &self.path;
        if !path.starts_with('/') || path.ends_with('/') || path.contains(char::is_whitespace) {
            return Err(Error::config(
                "MATCHMAKING_PATH",
                format!(
                    "is {path:?}: give a path that starts with / and doesn't end with one, such as /matchmaking"
                ),
            ));
        }
        if !(1..=3_650).contains(&self.prune_after_days) {
            return Err(Error::config(
                "MATCHMAKING_PRUNE_AFTER_DAYS",
                format!("is {}: give 1 to 3,650, such as 7", self.prune_after_days),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_settings_out_of_range() {
        let config = || MatchmakingConfig::default();
        assert!(config().check().is_ok());
        assert_eq!(config().path, "/matchmaking");
        assert_eq!(config().prune_after_days, 7);

        let mut path = config();
        path.path = "matchmaking".to_owned();
        assert_eq!(
            path.check().unwrap_err().to_string(),
            "MATCHMAKING_PATH is \"matchmaking\": give a path that starts with / and doesn't end with one, such as /matchmaking"
        );
        let mut prune = config();
        prune.prune_after_days = 0;
        assert!(prune.check().is_err());
    }
}
