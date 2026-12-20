//! Step 4: `matchmaking:prune`, daily: tickets that ended and matchups made more than
//! `MATCHMAKING_PRUNE_AFTER_DAYS` ago, published outbox rows and result keys of that age.

use laravel::container::Registrar;

/// Step 4 registers `matchmaking:prune` and its schedule here.
pub(crate) fn register(_app: &mut Registrar) {}
