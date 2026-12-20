use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use laravel::container::Inject;
use laravel::time::ExactDuration;

use crate::models::hand_off::DynHandOff;
use crate::models::rules::Kind;
use crate::{Error, HandOff, RatingSystem, Rule};

/// The most players a matchup can have.
pub(crate) const MOST_PLAYERS: u32 = 100;

/// A queue, defined in code: how many players a matchup has (two or more teams of a size, or a
/// free-for-all), the rules its tickets keep, how long a ticket waits, how its players are rated
/// and where its matchups play. [`Queue::define`] starts one and
/// [`MatchmakingServiceProvider::queue`](crate::MatchmakingServiceProvider::queue) registers it.
///
/// ```
/// use laravel::time::ToSpan;
/// use laravel_matchmaking::prelude::*;
///
/// let ranked = Queue::define("ranked-2v2")
///     .teams(2, 2)
///     .rule(Rating::within(100).widen_by(50).every(10.seconds()).up_to(400))
///     .rule(Equal::on("version"))
///     .ticket_ttl(2.minutes());
/// let brawl = Queue::define("brawl").players(4, 8).rule(Overlap::on("maps"));
/// ```
#[derive(Clone)]
#[must_use]
pub struct Queue {
    pub(crate) name: String,
    pub(crate) teams: Option<(u32, u32)>,
    pub(crate) players: Option<(u32, u32)>,
    pub(crate) rules: Vec<Rule>,
    pub(crate) ticket_ttl: Duration,
    pub(crate) ratings: RatingSystem,
    pub(crate) hand_off: Option<Arc<dyn DynHandOff>>,
    pub(crate) hand_off_timeout: Duration,
}

/// How many players a matchup of a queue has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// `count` teams of exactly `size` players.
    Teams { count: u32, size: u32 },
    /// One team per ticket, `min` to `max` players in all.
    Players { min: u32, max: u32 },
}

impl Queue {
    /// The queue `name`: 1 to 64 of `a-z`, `0-9`, `-`, `_` and `.`. It needs its
    /// [`teams`](Self::teams) or its [`players`](Self::players); its tickets wait 5 minutes, its
    /// players are rated with Glicko-2, and it stops at `matched` (no hand-off), unless it says
    /// otherwise.
    ///
    /// ```
    /// let queue = laravel_matchmaking::Queue::define("ranked-2v2").teams(2, 2);
    /// ```
    pub fn define(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            teams: None,
            players: None,
            rules: Vec::new(),
            ticket_ttl: Duration::from_secs(300),
            ratings: RatingSystem::default(),
            hand_off: None,
            hand_off_timeout: Duration::from_secs(30),
        }
    }

    /// Matchups of `count` teams of exactly `size` players each, such as `teams(2, 2)` for 2v2:
    /// 2 to 8 teams of 1 to 50, 100 players at most. A party is on one team, so it has `size`
    /// players at most.
    ///
    /// ```
    /// let duel = laravel_matchmaking::Queue::define("duel").teams(2, 1);
    /// ```
    pub const fn teams(mut self, count: u32, size: u32) -> Self {
        self.teams = Some((count, size));
        self
    }

    /// Free-for-all matchups of `min` to `max` players, each ticket its own team: 2 ≤ min ≤ max ≤
    /// 100. The matcher fills a matchup up to `max`, and makes one of `min` or more when no other
    /// ticket fits.
    ///
    /// ```
    /// let brawl = laravel_matchmaking::Queue::define("brawl").players(4, 8);
    /// ```
    pub const fn players(mut self, min: u32, max: u32) -> Self {
        self.players = Some((min, max));
        self
    }

    /// A rule every matchup of the queue keeps: a [`Rating`](crate::Rating) window, an
    /// [`Equal`](crate::Equal) property, an [`Overlap`](crate::Overlap) of lists. Tickets share
    /// a region in every queue (or name none), with no rule for it.
    ///
    /// ```
    /// use laravel_matchmaking::prelude::*;
    ///
    /// let queue = Queue::define("ranked-2v2").teams(2, 2).rule(Rating::within(100)).rule(Equal::on("version"));
    /// ```
    pub fn rule(mut self, rule: impl Into<Rule>) -> Self {
        self.rules.push(rule.into());
        self
    }

    /// How long a ticket waits for a matchup before it expires: whole seconds, 10 s to 1 hour, 5
    /// minutes unless it's set. It counts from the join, through any hand-off.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    ///
    /// let queue = laravel_matchmaking::Queue::define("duel").teams(2, 1).ticket_ttl(2.minutes());
    /// ```
    pub fn ticket_ttl(mut self, ttl: impl Into<ExactDuration>) -> Self {
        self.ticket_ttl = *ttl.into();
        self
    }

    /// How the queue rates its players: [`Glicko2`](crate::Glicko2) unless it's set,
    /// [`Elo`](crate::Elo) or [`WengLin`](crate::WengLin). A ticket's rating, which the
    /// [`Rating`](crate::Rating) rule compares, is in its units.
    ///
    /// ```
    /// use laravel_matchmaking::prelude::*;
    ///
    /// let queue = Queue::define("ladder").teams(2, 1).ratings(Elo::new().k(24));
    /// ```
    pub fn ratings(mut self, system: impl Into<RatingSystem>) -> Self {
        self.ratings = system.into();
        self
    }

    /// Where the queue's matchups play: the [`HandOff`] the matcher calls with each one. Without
    /// one, a ticket stops at `matched`, and [`MatchFound`](crate::MatchFound)'s listener decides.
    ///
    /// ```
    /// # use laravel_matchmaking::prelude::*;
    /// # struct PeerToPeer;
    /// # impl HandOff for PeerToPeer {
    /// #     async fn hand_off(&self, _: &Matchup) -> laravel::Result<Assignment> { Ok(Assignment::new(serde_json::json!({}))) }
    /// # }
    /// let queue = Queue::define("duel").teams(2, 1).hand_off(PeerToPeer);
    /// ```
    pub fn hand_off(mut self, hand_off: impl HandOff) -> Self {
        self.hand_off = Some(Arc::new(hand_off));
        self
    }

    /// How long the matcher tries a matchup's hand-off before it gives up and sends the tickets
    /// back to searching: whole seconds, 1 s to 10 minutes and shorter than the ticket TTL, 30
    /// seconds unless it's set.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    ///
    /// let queue = laravel_matchmaking::Queue::define("duel").teams(2, 1).hand_off_timeout(1.minutes());
    /// ```
    pub fn hand_off_timeout(mut self, timeout: impl Into<ExactDuration>) -> Self {
        self.hand_off_timeout = *timeout.into();
        self
    }

    /// The queue's name.
    ///
    /// ```
    /// assert_eq!(laravel_matchmaking::Queue::define("duel").name(), "duel");
    /// ```
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// How many players its matchups have; boot refused a queue without a shape.
    pub(crate) fn shape(&self) -> Shape {
        match (self.teams, self.players) {
            (Some((count, size)), _) => Shape::Teams { count, size },
            (None, Some((min, max))) => Shape::Players { min, max },
            (None, None) => Shape::Players { min: 2, max: 2 },
        }
    }

    /// The most players one ticket can have: a team's size, or a free-for-all's `max`.
    pub(crate) fn largest_party(&self) -> u32 {
        match self.shape() {
            Shape::Teams { size, .. } => size,
            Shape::Players { max, .. } => max,
        }
    }

    /// The error that names what to fix, if the definition can't work.
    fn check(&self) -> Result<(), Error> {
        let setting = format!("Queue::define({:?})", self.name);
        let refuse = |message: String| Err(Error::config(&setting, message));
        if !is_name(&self.name) {
            return refuse(
                "isn't a name a queue can have: give 1 to 64 of a-z, 0-9, -, _ and ., such as \"ranked-2v2\"".to_owned(),
            );
        }
        match (self.teams, self.players) {
            (None, None) => {
                return refuse(
                    "has no shape: give it .teams(count, size), such as .teams(2, 2), or .players(min, max)".to_owned(),
                );
            }
            (Some(_), Some(_)) => {
                return refuse(
                    "has both .teams(..) and .players(..): give one, .teams for team play or .players for a free-for-all".to_owned(),
                );
            }
            (Some((count, size)), None) => {
                if !(2..=8).contains(&count)
                    || !(1..=50).contains(&size)
                    || count * size > MOST_PLAYERS
                {
                    return refuse(format!(
                        "has .teams({count}, {size}): give 2 to 8 teams of 1 to 50 players, {MOST_PLAYERS} players in all at most, such as .teams(2, 5)"
                    ));
                }
            }
            (None, Some((min, max))) => {
                if min < 2 || min > max || max > MOST_PLAYERS {
                    return refuse(format!(
                        "has .players({min}, {max}): give 2 ≤ min ≤ max ≤ {MOST_PLAYERS}, such as .players(4, 8)"
                    ));
                }
            }
        }
        let ttl = self.ticket_ttl;
        if ttl.subsec_nanos() != 0 || !(10..=3_600).contains(&ttl.as_secs()) {
            return refuse(format!(
                "has .ticket_ttl({ttl:?}): give whole seconds, 10 seconds to 1 hour, such as 2.minutes()"
            ));
        }
        let timeout = self.hand_off_timeout;
        if timeout.subsec_nanos() != 0 || !(1..=600).contains(&timeout.as_secs()) || timeout >= ttl
        {
            return refuse(format!(
                "has .hand_off_timeout({timeout:?}): give whole seconds, 1 second to 10 minutes and shorter than its ticket TTL ({ttl:?}), such as 30.seconds()"
            ));
        }
        self.ratings
            .check()
            .map_err(|message| Error::config(&setting, message))?;
        for (i, rule) in self.rules.iter().enumerate() {
            rule.check()
                .map_err(|message| Error::config(&setting, message))?;
            let before = &self.rules[..i];
            if matches!(rule.0, Kind::Rating(_))
                && before.iter().any(|rule| matches!(rule.0, Kind::Rating(_)))
            {
                return refuse(
                    "has two Rating rules: give one, with .widen_by(..) for a window that grows"
                        .to_owned(),
                );
            }
            if let Some(property) = rule.property()
                && before.iter().any(|rule| rule.property() == Some(property))
            {
                return refuse(format!(
                    "has two rules on the property {property:?}: give one rule a property"
                ));
            }
        }
        Ok(())
    }
}

impl fmt::Debug for Queue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Queue")
            .field("name", &self.name)
            .field("shape", &self.shape())
            .field("rules", &self.rules)
            .field("ticket_ttl", &self.ticket_ttl)
            .field("ratings", &self.ratings)
            .field("hand_off", &self.hand_off.is_some())
            .field("hand_off_timeout", &self.hand_off_timeout)
            .finish()
    }
}

/// Whether `name` is 1 to 64 of `a-z`, `0-9`, `-`, `_` and `.`: a queue's, a region's or a
/// property's.
pub(crate) fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_.".contains(&byte)
        })
}

/// The registered queues, by name: a container instance.
#[derive(Clone, Debug, Default)]
pub(crate) struct Queues(HashMap<String, Arc<Queue>>);

impl Queues {
    pub(crate) fn new(queues: &[Queue]) -> Self {
        Self(
            queues
                .iter()
                .map(|queue| (queue.name.clone(), Arc::new(queue.clone())))
                .collect(),
        )
    }

    /// The registered queues, or `Config` when the provider isn't registered.
    pub(crate) async fn current() -> laravel::Result<Inject<Self>> {
        laravel::resolve::<Self>().await.map_err(|_| {
            Error::config(
                "MatchmakingServiceProvider",
                "isn't registered: add it with providers.add(MatchmakingServiceProvider::new().queue(Queue::define(..).teams(..)))",
            )
            .into()
        })
    }

    /// The queue named `name`.
    pub(crate) fn get(&self, name: &str) -> Result<Arc<Queue>, Error> {
        self.0
            .get(name)
            .cloned()
            .ok_or_else(|| Error::UnknownQueue {
                queue: name.to_owned(),
            })
    }

    /// Every queue, by name.
    #[expect(dead_code, reason = "step 2's matcher runs each")]
    pub(crate) fn all(&self) -> Vec<Arc<Queue>> {
        let mut queues: Vec<_> = self.0.values().cloned().collect();
        queues.sort_by(|a, b| a.name.cmp(&b.name));
        queues
    }

    /// The error that names the queue that can't work, if any: `queues` are the provider's, in
    /// its order, as two of one name are one here.
    pub(crate) fn check(queues: &[Queue]) -> Result<(), Error> {
        for (i, queue) in queues.iter().enumerate() {
            queue.check()?;
            if queues[..i].iter().any(|before| before.name == queue.name) {
                return Err(Error::config(
                    format!("Queue::define({:?})", queue.name),
                    "defines a queue twice: give each queue a name of its own",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use laravel::time::ToSpan;

    use super::*;
    use crate::{Elo, Equal, Overlap, Rating};

    fn refused(queue: Queue) -> String {
        Queues::check(&[queue]).unwrap_err().to_string()
    }

    #[test]
    fn a_queue_waits_five_minutes_and_rates_with_glicko2_unless_it_says_otherwise() {
        let queue = Queue::define("ranked-2v2").teams(2, 2);
        assert!(Queues::check(std::slice::from_ref(&queue)).is_ok());
        assert_eq!(queue.ticket_ttl, Duration::from_secs(300));
        assert_eq!(queue.hand_off_timeout, Duration::from_secs(30));
        assert_eq!(queue.ratings.start().rating, 1500.0);
        assert_eq!(queue.shape(), Shape::Teams { count: 2, size: 2 });
        assert_eq!(queue.largest_party(), 2);
        let brawl = Queue::define("brawl").players(4, 8);
        assert_eq!(brawl.shape(), Shape::Players { min: 4, max: 8 });
        assert_eq!(brawl.largest_party(), 8);
    }

    #[test]
    fn boot_refuses_a_queue_that_cant_work() {
        assert!(refused(Queue::define("Ranked").teams(2, 2)).contains("isn't a name"));
        assert!(refused(Queue::define("q")).contains("has no shape"));
        assert!(refused(Queue::define("q").teams(2, 2).players(2, 4)).contains("has both"));
        assert!(refused(Queue::define("q").teams(1, 5)).contains(".teams(1, 5)"));
        assert!(refused(Queue::define("q").teams(8, 13)).contains("100 players in all"));
        assert!(refused(Queue::define("q").teams(2, 0)).contains(".teams(2, 0)"));
        assert!(refused(Queue::define("q").players(1, 4)).contains(".players(1, 4)"));
        assert!(refused(Queue::define("q").players(5, 4)).contains(".players(5, 4)"));
        assert!(refused(Queue::define("q").players(2, 101)).contains(".players(2, 101)"));
        assert!(
            refused(Queue::define("q").teams(2, 2).ticket_ttl(5.seconds()))
                .contains("10 seconds to 1 hour")
        );
        assert!(
            refused(
                Queue::define("q")
                    .teams(2, 2)
                    .ticket_ttl(1_500.milliseconds())
            )
            .contains("whole seconds")
        );
        assert!(
            refused(
                Queue::define("q")
                    .teams(2, 2)
                    .ticket_ttl(20.seconds())
                    .hand_off_timeout(20.seconds())
            )
            .contains("shorter than its ticket TTL")
        );
        assert!(refused(Queue::define("q").teams(2, 2).ratings(Elo::new().k(-1))).contains("Elo"));
        assert!(
            refused(
                Queue::define("q")
                    .teams(2, 2)
                    .rule(Rating::within(100))
                    .rule(Rating::within(200))
            )
            .contains("two Rating rules")
        );
        assert!(
            refused(
                Queue::define("q")
                    .teams(2, 2)
                    .rule(Equal::on("maps"))
                    .rule(Overlap::on("maps"))
            )
            .contains("two rules on the property \"maps\"")
        );
        assert!(
            refused(Queue::define("q").teams(2, 2).rule(Rating::within(-5)))
                .starts_with("Queue::define(\"q\") has Rating::within(-5)")
        );
        assert_eq!(
            Queues::check(&[
                Queue::define("q").teams(2, 2),
                Queue::define("q").players(2, 4)
            ])
            .unwrap_err()
            .to_string(),
            "Queue::define(\"q\") defines a queue twice: give each queue a name of its own"
        );
    }
}
