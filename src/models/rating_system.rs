//! A queue's rating system, from the `skillratings` crate: Glicko-2 by default, Elo or Weng-Lin.
//! The systems' settings and starting ratings; `Ratings::record` applies them to results.

use skillratings::elo::{EloConfig, EloRating};
use skillratings::glicko2::{Glicko2Config, Glicko2Rating};
use skillratings::weng_lin::{WengLinConfig, WengLinRating};

/// How a queue rates its players: [`Glicko2`] (the default), [`Elo`] or [`WengLin`].
/// [`Queue::ratings`](crate::Queue::ratings) takes any of them.
///
/// ```
/// use laravel_matchmaking::prelude::*;
///
/// let ranked = Queue::define("ranked-2v2").teams(2, 2).ratings(Glicko2::new());
/// let ladder = Queue::define("ladder").teams(2, 1).ratings(Elo::new().k(24));
/// let brawl = Queue::define("brawl").players(4, 8).ratings(WengLin::new());
/// ```
#[derive(Clone, Copy, Debug)]
pub struct RatingSystem(pub(crate) System);

#[derive(Clone, Copy, Debug)]
pub(crate) enum System {
    Glicko2(Glicko2),
    Elo(Elo),
    WengLin(WengLin),
}

/// A player's rating before any result: the system's starting rating, deviation and volatility.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Start {
    pub(crate) rating: f64,
    pub(crate) deviation: f64,
    pub(crate) volatility: f64,
}

impl RatingSystem {
    /// A new player's rating: Glicko-2's 1,500 (deviation 350, volatility 0.06), Elo's 1,000, or
    /// Weng-Lin's 25 (uncertainty 25 ÷ 3), as `skillratings` starts them.
    pub(crate) fn start(&self) -> Start {
        match self.0 {
            System::Glicko2(_) => {
                let start = Glicko2Rating::new();
                Start {
                    rating: start.rating,
                    deviation: start.deviation,
                    volatility: start.volatility,
                }
            }
            System::Elo(_) => Start {
                rating: EloRating::new().rating,
                deviation: 0.0,
                volatility: 0.0,
            },
            System::WengLin(_) => {
                let start = WengLinRating::new();
                Start {
                    rating: start.rating,
                    deviation: start.uncertainty,
                    volatility: 0.0,
                }
            }
        }
    }

    /// What's wrong with the system's settings, if anything, as a queue's boot error says it.
    pub(crate) fn check(&self) -> Result<(), String> {
        let (setting, value) = match self.0 {
            System::Glicko2(glicko2) => ("Glicko2::new().tau", glicko2.config.tau),
            System::Elo(elo) => ("Elo::new().k", elo.config.k),
            System::WengLin(weng_lin) => ("WengLin::new().beta", weng_lin.config.beta),
        };
        if !value.is_finite() || value <= 0.0 {
            return Err(format!(
                "has .ratings({setting}({value})): give a number above 0, or leave the default"
            ));
        }
        Ok(())
    }
}

impl Default for RatingSystem {
    fn default() -> Self {
        Glicko2::new().into()
    }
}

/// Glicko-2, a queue's rating system unless it names another: a rating, its deviation and its
/// volatility per player, as `skillratings::glicko2` computes them.
///
/// ```
/// let system = laravel_matchmaking::Glicko2::new().tau(0.5);
/// ```
#[derive(Clone, Copy, Debug)]
#[must_use]
pub struct Glicko2 {
    pub(crate) config: Glicko2Config,
}

impl Glicko2 {
    /// Glicko-2 with `skillratings`' settings: τ 0.5.
    ///
    /// ```
    /// let system = laravel_matchmaking::Glicko2::new();
    /// ```
    pub fn new() -> Self {
        Self {
            config: Glicko2Config::new(),
        }
    }

    /// The system's τ, how much a player's volatility may change: Glickman suggests 0.3 to 1.2.
    ///
    /// ```
    /// let system = laravel_matchmaking::Glicko2::new().tau(0.75);
    /// ```
    pub fn tau(mut self, tau: impl Into<f64>) -> Self {
        self.config.tau = tau.into();
        self
    }
}

impl Default for Glicko2 {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Glicko2> for RatingSystem {
    fn from(system: Glicko2) -> Self {
        Self(System::Glicko2(system))
    }
}

/// Elo: one rating per player, as `skillratings::elo` computes it.
///
/// ```
/// let system = laravel_matchmaking::Elo::new().k(24);
/// ```
#[derive(Clone, Copy, Debug)]
#[must_use]
pub struct Elo {
    pub(crate) config: EloConfig,
}

impl Elo {
    /// Elo with `skillratings`' settings: K 32.
    ///
    /// ```
    /// let system = laravel_matchmaking::Elo::new();
    /// ```
    pub fn new() -> Self {
        Self {
            config: EloConfig::new(),
        }
    }

    /// The K-factor, the most a rating moves in one result.
    ///
    /// ```
    /// let system = laravel_matchmaking::Elo::new().k(24);
    /// ```
    pub fn k(mut self, k: impl Into<f64>) -> Self {
        self.config.k = k.into();
        self
    }
}

impl Default for Elo {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Elo> for RatingSystem {
    fn from(system: Elo) -> Self {
        Self(System::Elo(system))
    }
}

/// Weng-Lin (OpenSkill): a rating and its uncertainty per player, for any number of teams at
/// once, as `skillratings::weng_lin` computes them.
///
/// ```
/// let system = laravel_matchmaking::WengLin::new();
/// ```
#[derive(Clone, Copy, Debug)]
#[must_use]
pub struct WengLin {
    pub(crate) config: WengLinConfig,
}

impl WengLin {
    /// Weng-Lin with `skillratings`' settings: β 25 ÷ 6.
    ///
    /// ```
    /// let system = laravel_matchmaking::WengLin::new();
    /// ```
    pub fn new() -> Self {
        Self {
            config: WengLinConfig::new(),
        }
    }

    /// The system's β, how much a game's result is luck rather than skill.
    ///
    /// ```
    /// let system = laravel_matchmaking::WengLin::new().beta(4.0);
    /// ```
    pub fn beta(mut self, beta: impl Into<f64>) -> Self {
        self.config.beta = beta.into();
        self
    }
}

impl Default for WengLin {
    fn default() -> Self {
        Self::new()
    }
}

impl From<WengLin> for RatingSystem {
    fn from(system: WengLin) -> Self {
        Self(System::WengLin(system))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_system_starts_a_player_as_skillratings_does() {
        let start = RatingSystem::default().start();
        assert_eq!(
            (start.rating, start.deviation, start.volatility),
            (1500.0, 350.0, 0.06)
        );
        assert_eq!(RatingSystem::from(Elo::new()).start().rating, 1000.0);
        let weng_lin = RatingSystem::from(WengLin::new()).start();
        assert_eq!(weng_lin.rating, 25.0);
        assert!((weng_lin.deviation - 25.0 / 3.0).abs() < 1e-9);
        assert!(RatingSystem::from(Elo::new().k(0)).check().is_err());
        assert!(
            RatingSystem::from(Glicko2::new().tau(f64::NAN))
                .check()
                .is_err()
        );
        assert!(RatingSystem::from(WengLin::new().beta(4)).check().is_ok());
    }
}
