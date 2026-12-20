//! The rules a matchup keeps: a rating window that widens, equal properties, overlapping lists.
//! The builders and their checks; the matcher (step 2) applies them.

use std::time::Duration;

use laravel::time::ExactDuration;

use crate::models::queue::is_name;

/// One rule of a queue: a [`Rating`] window, an [`Equal`] property or an [`Overlap`] of lists.
/// [`Queue::rule`](crate::Queue::rule) takes any of them.
///
/// ```
/// use laravel::time::ToSpan;
/// use laravel_matchmaking::prelude::*;
///
/// let queue = Queue::define("ranked-2v2")
///     .teams(2, 2)
///     .rule(Rating::within(100).widen_by(50).every(10.seconds()).up_to(400))
///     .rule(Equal::on("version"))
///     .rule(Overlap::on("maps").optional_after(30.seconds()));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Rule(pub(crate) Kind);

/// What a rule compares.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind {
    Rating(RatingRule),
    Equal(EqualRule),
    Overlap(OverlapRule),
}

impl Rule {
    /// The property the rule reads from each ticket, if it reads one.
    pub(crate) fn property(&self) -> Option<&str> {
        match &self.0 {
            Kind::Rating(_) => None,
            Kind::Equal(rule) => Some(&rule.property),
            Kind::Overlap(rule) => Some(&rule.property),
        }
    }

    /// How long the anchor waits before the rule no longer applies to its matchup.
    pub(crate) fn optional_after(&self) -> Option<Duration> {
        match &self.0 {
            Kind::Rating(rule) => rule.optional_after,
            Kind::Equal(rule) => rule.optional_after,
            Kind::Overlap(rule) => rule.optional_after,
        }
    }

    /// The rule as its builder wrote it, for a message.
    pub(crate) fn describe(&self) -> String {
        match &self.0 {
            Kind::Rating(rule) => format!("Rating::within({})", rule.within),
            Kind::Equal(rule) => format!("Equal::on({:?})", rule.property),
            Kind::Overlap(rule) => format!("Overlap::on({:?})", rule.property),
        }
    }

    /// What's wrong with the rule, if anything, as a queue's boot error says it.
    pub(crate) fn check(&self) -> Result<(), String> {
        let describe = self.describe();
        if let Some(property) = self.property()
            && !is_name(property)
        {
            return Err(format!(
                "has {describe}: give a property name of 1 to 64 of a-z, 0-9, -, _ and ., such as \"version\""
            ));
        }
        if let Some(after) = self.optional_after()
            && !(1..=3_600).contains(&after.as_secs())
        {
            return Err(format!(
                "has {describe}.optional_after({after:?}): give 1 second to 1 hour, such as 60.seconds()"
            ));
        }
        if let Kind::Rating(rule) = &self.0 {
            rule.check()?;
        }
        Ok(())
    }
}

/// The rating rule's builder: [`Rating::within`].
///
/// ```
/// use laravel::time::ToSpan;
/// use laravel_matchmaking::Rating;
///
/// let rule = Rating::within(100).widen_by(50).every(10.seconds()).up_to(400);
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub struct Rating;

impl Rating {
    /// Tickets whose ratings are at most `points` apart, the highest to the lowest of a matchup.
    /// The window widens by [`widen_by`](RatingRule::widen_by) points every
    /// [`every`](RatingRule::every) the matchup's longest-waiting ticket has waited, up to
    /// [`up_to`](RatingRule::up_to). The points are the queue's rating system's: Glicko-2 starts
    /// players at 1,500, Elo at 1,000 and Weng-Lin at 25.
    ///
    /// ```
    /// let rule = laravel_matchmaking::Rating::within(100);
    /// ```
    pub fn within(points: impl Into<f64>) -> RatingRule {
        RatingRule {
            within: points.into(),
            widen_by: None,
            every: None,
            up_to: None,
            optional_after: None,
        }
    }
}

/// A rating window: [`Rating::within`] starts one.
///
/// ```
/// use laravel::time::ToSpan;
/// use laravel_matchmaking::Rating;
///
/// let rule = Rating::within(100).widen_by(50).every(10.seconds()).up_to(400);
/// ```
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct RatingRule {
    pub(crate) within: f64,
    pub(crate) widen_by: Option<f64>,
    pub(crate) every: Option<Duration>,
    pub(crate) up_to: Option<f64>,
    pub(crate) optional_after: Option<Duration>,
}

impl RatingRule {
    /// How many points the window widens by each [`every`](Self::every): give both.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    ///
    /// let rule = laravel_matchmaking::Rating::within(100).widen_by(50).every(10.seconds());
    /// ```
    pub fn widen_by(mut self, points: impl Into<f64>) -> Self {
        self.widen_by = Some(points.into());
        self
    }

    /// How often the window widens, by the longest-waiting ticket's wait: whole seconds.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    ///
    /// let rule = laravel_matchmaking::Rating::within(100).widen_by(50).every(10.seconds());
    /// ```
    pub fn every(mut self, period: impl Into<ExactDuration>) -> Self {
        self.every = Some(*period.into());
        self
    }

    /// The widest the window gets: no limit but the wait unless it's set.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    ///
    /// let rule = laravel_matchmaking::Rating::within(100).widen_by(50).every(10.seconds()).up_to(400);
    /// ```
    pub fn up_to(mut self, points: impl Into<f64>) -> Self {
        self.up_to = Some(points.into());
        self
    }

    /// No window at all once the matchup's longest-waiting ticket has waited `wait`, as PlayFab's
    /// `SecondsUntilOptional`.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    ///
    /// let rule = laravel_matchmaking::Rating::within(100).optional_after(2.minutes());
    /// ```
    pub fn optional_after(mut self, wait: impl Into<ExactDuration>) -> Self {
        self.optional_after = Some(*wait.into());
        self
    }

    /// The window after a wait of `waited`: `within + widen_by × ⌊waited ÷ every⌋`, never past
    /// `up_to`.
    #[cfg_attr(not(test), expect(dead_code, reason = "step 2's matcher applies it"))]
    pub(crate) fn window(&self, waited: Duration) -> f64 {
        let steps = match self.every {
            Some(every) if !every.is_zero() => (waited.as_secs() / every.as_secs().max(1)) as f64,
            _ => 0.0,
        };
        let widened = self.within + self.widen_by.unwrap_or(0.0) * steps;
        self.up_to.map_or(widened, |up_to| widened.min(up_to))
    }

    fn check(&self) -> Result<(), String> {
        let within = self.within;
        if !within.is_finite() || within <= 0.0 {
            return Err(format!(
                "has Rating::within({within}): give a window of more than 0 points, such as 100"
            ));
        }
        match (self.widen_by, self.every) {
            (Some(points), Some(every)) => {
                if !points.is_finite() || points < 0.0 {
                    return Err(format!(
                        "has Rating::within({within}).widen_by({points}): give 0 points or more, such as 50"
                    ));
                }
                if every.subsec_nanos() != 0 || !(1..=3_600).contains(&every.as_secs()) {
                    return Err(format!(
                        "has Rating::within({within}).every({every:?}): give whole seconds, 1 to 3,600, such as 10.seconds()"
                    ));
                }
            }
            (None, None) => {}
            _ => {
                return Err(format!(
                    "has Rating::within({within}) with only one of .widen_by(..) and .every(..): give both, such as .widen_by(50).every(10.seconds())"
                ));
            }
        }
        if let Some(up_to) = self.up_to
            && (!up_to.is_finite() || up_to < within)
        {
            return Err(format!(
                "has Rating::within({within}).up_to({up_to}): give {within} points or more"
            ));
        }
        Ok(())
    }
}

impl From<RatingRule> for Rule {
    fn from(rule: RatingRule) -> Self {
        Self(Kind::Rating(rule))
    }
}

/// The equal rule's builder: [`Equal::on`].
///
/// ```
/// let rule = laravel_matchmaking::Equal::on("version");
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub struct Equal;

impl Equal {
    /// Tickets whose property `property` is the same, such as the game's version. Every ticket
    /// of the queue must have it: a join without it is refused.
    ///
    /// ```
    /// let rule = laravel_matchmaking::Equal::on("version");
    /// ```
    pub fn on(property: impl Into<String>) -> EqualRule {
        EqualRule {
            property: property.into(),
            optional_after: None,
        }
    }
}

/// An equal property: [`Equal::on`] starts one.
///
/// ```
/// let rule = laravel_matchmaking::Equal::on("version");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct EqualRule {
    pub(crate) property: String,
    pub(crate) optional_after: Option<Duration>,
}

impl EqualRule {
    /// The rule no longer applies once the matchup's longest-waiting ticket has waited `wait`.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    ///
    /// let rule = laravel_matchmaking::Equal::on("mode").optional_after(60.seconds());
    /// ```
    pub fn optional_after(mut self, wait: impl Into<ExactDuration>) -> Self {
        self.optional_after = Some(*wait.into());
        self
    }
}

impl From<EqualRule> for Rule {
    fn from(rule: EqualRule) -> Self {
        Self(Kind::Equal(rule))
    }
}

/// The overlap rule's builder: [`Overlap::on`].
///
/// ```
/// let rule = laravel_matchmaking::Overlap::on("maps");
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub struct Overlap;

impl Overlap {
    /// Tickets whose property `property`, a list such as the maps a player will play, shares one
    /// element at least. Every ticket of the queue must have it, as a list of strings or
    /// numbers. The matchup's `properties[property]` is the shared elements, in its
    /// longest-waiting ticket's order.
    ///
    /// ```
    /// let rule = laravel_matchmaking::Overlap::on("maps");
    /// ```
    pub fn on(property: impl Into<String>) -> OverlapRule {
        OverlapRule {
            property: property.into(),
            optional_after: None,
        }
    }
}

/// Overlapping lists: [`Overlap::on`] starts one.
///
/// ```
/// let rule = laravel_matchmaking::Overlap::on("maps");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct OverlapRule {
    pub(crate) property: String,
    pub(crate) optional_after: Option<Duration>,
}

impl OverlapRule {
    /// The rule no longer applies once the matchup's longest-waiting ticket has waited `wait`.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    ///
    /// let rule = laravel_matchmaking::Overlap::on("maps").optional_after(30.seconds());
    /// ```
    pub fn optional_after(mut self, wait: impl Into<ExactDuration>) -> Self {
        self.optional_after = Some(*wait.into());
        self
    }
}

impl From<OverlapRule> for Rule {
    fn from(rule: OverlapRule) -> Self {
        Self(Kind::Overlap(rule))
    }
}

#[cfg(test)]
mod tests {
    use laravel::time::ToSpan;

    use super::*;

    #[test]
    fn a_rating_window_widens_with_the_wait_up_to_its_limit() {
        let rule = Rating::within(100.0)
            .widen_by(50.0)
            .every(10.seconds())
            .up_to(400.0);
        assert_eq!(rule.window(Duration::from_secs(0)), 100.0);
        assert_eq!(rule.window(Duration::from_secs(9)), 100.0);
        assert_eq!(rule.window(Duration::from_secs(10)), 150.0);
        assert_eq!(rule.window(Duration::from_secs(59)), 350.0);
        assert_eq!(rule.window(Duration::from_secs(600)), 400.0);
        assert_eq!(
            Rating::within(100.0).window(Duration::from_secs(600)),
            100.0
        );
    }

    #[test]
    fn a_rule_that_cant_work_says_what_to_fix() {
        let refused = |rule: Rule| rule.check().unwrap_err();
        assert!(refused(Rating::within(0.0).into()).contains("more than 0 points"));
        assert!(refused(Rating::within(f64::NAN).into()).contains("more than 0 points"));
        assert!(refused(Rating::within(100.0).widen_by(50.0).into()).contains("give both"));
        assert!(
            refused(
                Rating::within(100.0)
                    .widen_by(50.0)
                    .every(1_500.milliseconds())
                    .into()
            )
            .contains("whole seconds")
        );
        assert!(refused(Rating::within(100.0).up_to(50.0).into()).contains(".up_to(50)"));
        assert!(refused(Equal::on("Version").into()).contains("property name"));
        assert!(
            refused(Overlap::on("maps").optional_after(0.seconds()).into())
                .contains("1 second to 1 hour")
        );
        assert!(
            Rule::from(Rating::within(100.0).widen_by(0.0).every(5.seconds()))
                .check()
                .is_ok()
        );
    }
}
