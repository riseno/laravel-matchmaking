use laravel::errors::Status;
use serde::Serialize;
use serde_json::{Value, json};

/// Why a call was refused. Its `Display` is for the developer, and says what to do next;
/// [`message`](Self::message) says it in plain words for the player; [`code`](Self::code) names
/// it for a client.
///
/// The crate's async calls return a `laravel::Error` that carries it. Returned from a handler with
/// `?`, it answers its status: `404` for an unknown queue or ticket, `409` for a player who's
/// queued already or a ticket the matcher has, `422` for a wrong argument, and `500` for a setting
/// or a queue that's wrong. A request that expects JSON gets `{"message": .., "error": .., ..}`:
/// the plain message, the code and the error's fields. [`MatchmakingError`] checks which it is,
/// and [`Error::from_laravel`] gets it back to match on its fields:
///
/// ```no_run
/// use laravel_matchmaking::prelude::*;
///
/// # async fn example(user: impl Matchable) -> laravel::Result<()> {
/// match Matchmaking::queue("ranked-2v2").join(&user).await {
///     Ok(ticket) => println!("searching: {}", ticket.id),
///     Err(error) if error.is_already_queued() => { /* show the open ticket */ }
///     Err(error) => return Err(error),
/// }
/// # Ok(()) }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Status, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Error {
    /// No queue has the name `queue`.
    #[error(
        "No queue is named {queue:?}: define it with MatchmakingServiceProvider::new().queue(Queue::define({queue:?}).teams(..))"
    )]
    #[status(404)]
    UnknownQueue { queue: String },

    /// No ticket has that id, or none the player may see.
    #[error("No ticket {ticket_id:?} is the player's: give the id `join` answered")]
    #[status(404)]
    UnknownTicket { ticket_id: String },

    /// The player has an open ticket in the queue already: one at a time.
    #[error(
        "Player {player:?} is in queue {queue:?} already, on ticket {ticket_id}: cancel it first, or wait for its match"
    )]
    #[status(409)]
    AlreadyQueued {
        queue: String,
        player: String,
        ticket_id: String,
    },

    /// The matcher put the ticket into a matchup, so it can't be cancelled: the player goes to play.
    #[error(
        "Ticket {ticket_id} is in matchup {matchup_id} already, so it can't be cancelled: send its players to the match"
    )]
    #[status(409)]
    AlreadyMatched {
        ticket_id: String,
        matchup_id: String,
    },

    /// An argument isn't one the call can take. `reason` says what to fix in plain words, such as
    /// "That party is too big for this queue.", and is the `message` a JSON client gets;
    /// `message` says it for the developer, naming the call.
    ///
    /// ```
    /// use laravel_matchmaking::Error;
    ///
    /// let error = Error::Invalid {
    ///     reason: "That party is too big for this queue.".into(),
    ///     message: "Matchmaking::queue(\"ranked-2v2\").join(..) has 3 players: a team has 2".into(),
    /// };
    /// assert_eq!(error.message(), "That party is too big for this queue.");
    /// ```
    #[error("{message}")]
    #[status(422)]
    Invalid {
        #[serde(skip)]
        reason: String,
        message: String,
    },

    /// A setting or a queue's definition isn't one the crate can work with, as `message` says.
    #[error("{setting} {message}")]
    #[status(500)]
    Config { setting: String, message: String },
}

impl Error {
    /// The error of a setting or definition that's wrong, as `message` says.
    pub(crate) fn config(setting: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Config {
            setting: setting.into(),
            message: message.into(),
        }
    }

    /// The error of an argument that's wrong: `reason` in plain words, `message` for the
    /// developer.
    pub(crate) fn invalid(reason: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Invalid {
            reason: reason.into(),
            message: message.into(),
        }
    }

    /// What to tell a player, in plain words, unlike the developer's `Display`. It's the
    /// `message` a JSON client gets.
    ///
    /// ```
    /// use laravel_matchmaking::Error;
    ///
    /// let unknown = Error::UnknownQueue { queue: "ranked".into() };
    /// assert_eq!(unknown.message(), "We can't find that queue.");
    /// assert!(unknown.to_string().contains("Queue::define"));
    /// ```
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::UnknownQueue { .. } => "We can't find that queue.",
            Self::UnknownTicket { .. } => "We can't find that ticket.",
            Self::AlreadyQueued { .. } => "You're in this queue already.",
            Self::AlreadyMatched { .. } => "Your match is found already.",
            Self::Invalid { reason, .. } => return reason.clone(),
            Self::Config { .. } => "Matchmaking isn't set up yet.",
        }
        .to_owned()
    }

    /// The body a JSON client gets: the plain [`message`](Self::message), the
    /// [`code`](Self::code) as `error`, and the error's fields but a `message` of its own.
    pub(crate) fn body(&self) -> Value {
        let mut body = json!({ "message": self.message(), "error": self.code() });
        if let Ok(Value::Object(tagged)) = serde_json::to_value(self)
            && let Some((_, Value::Object(fields))) = tagged.into_iter().next()
        {
            for (field, value) in fields {
                if field != "message" {
                    body[field] = value;
                }
            }
        }
        body
    }

    /// The crate's error inside a `laravel::Error`, as the async calls return it.
    ///
    /// ```
    /// use laravel_matchmaking::Error;
    ///
    /// let error: laravel::Error = Error::UnknownQueue { queue: "duel".into() }.into();
    ///
    /// assert!(matches!(Error::from_laravel(&error), Some(Error::UnknownQueue { .. })));
    /// ```
    #[must_use]
    pub fn from_laravel(error: &laravel::Error) -> Option<&Self> {
        error.downcast_ref::<Self>()
    }
}

/// The checks of [`MatchmakingError`], one per variant, each with its doc comment and example.
macro_rules! checks {
    ($($method:ident => $variant:ident,)*) => {
        /// Checks on a `laravel::Error` for each error, so the common case needs no `match`:
        /// `error.is_already_queued()`. It's in the prelude. [`Error::from_laravel`] gets the
        /// error back, to match on its fields. No check shares a name with laravel-leaderboard's
        /// or laravel-game-server's, so their checks can be in scope with it.
        ///
        /// ```no_run
        /// use laravel_matchmaking::prelude::*;
        ///
        /// # async fn example(ticket: Ticket) -> laravel::Result<()> {
        /// match ticket.cancel().await {
        ///     Err(error) if error.is_already_matched() => { /* send the player to the match */ }
        ///     result => { result?; }
        /// }
        /// # Ok(()) }
        /// ```
        pub trait MatchmakingError {
            $(
                #[doc = concat!("Whether this is [`Error::", stringify!($variant), "`].")]
                ///
                /// ```
                /// use laravel_matchmaking::prelude::*;
                ///
                #[doc = concat!("fn refused(error: &laravel::Error) -> bool {\n    error.", stringify!($method), "()\n}")]
                /// ```
                fn $method(&self) -> bool;
            )*
        }

        impl Error {
            /// The error's name for a client, as JSON's `error` gives it: its check's name
            /// without `is_`, such as `already_queued` for
            /// [`is_already_queued`](MatchmakingError::is_already_queued).
            ///
            /// ```
            /// use laravel_matchmaking::Error;
            ///
            /// assert_eq!(Error::UnknownTicket { ticket_id: "x".into() }.code(), "unknown_ticket");
            /// ```
            #[must_use]
            pub fn code(&self) -> &'static str {
                match self {
                    $(Self::$variant { .. } => &stringify!($method)[3..],)*
                }
            }
        }

        impl MatchmakingError for laravel::Error {
            $(
                fn $method(&self) -> bool {
                    matches!(Error::from_laravel(self), Some(Error::$variant { .. }))
                }
            )*
        }
    };
}

checks! {
    is_unknown_queue => UnknownQueue,
    is_unknown_ticket => UnknownTicket,
    is_already_queued => AlreadyQueued,
    is_already_matched => AlreadyMatched,
    is_invalid_matchmaking_input => Invalid,
    is_matchmaking_misconfigured => Config,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_json_clients_a_code_a_plain_message_and_the_fields() {
        let queued = Error::AlreadyQueued {
            queue: "ranked-2v2".into(),
            player: "7".into(),
            ticket_id: "01k7".into(),
        };
        assert_eq!(
            queued.body(),
            json!({
                "message": "You're in this queue already.",
                "error": "already_queued",
                "queue": "ranked-2v2",
                "player": "7",
                "ticket_id": "01k7",
            })
        );
        assert_eq!(
            queued.to_string(),
            "Player \"7\" is in queue \"ranked-2v2\" already, on ticket 01k7: cancel it first, or wait for its match"
        );
        assert_eq!(
            Error::AlreadyMatched {
                ticket_id: "01k7".into(),
                matchup_id: "01k8".into()
            }
            .body(),
            json!({
                "message": "Your match is found already.",
                "error": "already_matched",
                "ticket_id": "01k7",
                "matchup_id": "01k8",
            })
        );
        assert_eq!(
            Error::invalid("That party is too big for this queue.", ".join(..) has 3").body(),
            json!({ "message": "That party is too big for this queue.", "error": "invalid_matchmaking_input" }),
            "the client is told why, and the developer's message stays in the log"
        );
        assert_eq!(
            Error::config("MATCHMAKING_PATH", "is \"mm\"").body(),
            json!({
                "message": "Matchmaking isn't set up yet.",
                "error": "matchmaking_misconfigured",
                "setting": "MATCHMAKING_PATH",
            })
        );
    }
}
