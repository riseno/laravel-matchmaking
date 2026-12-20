//! Step 2: the outbox (`matchmaking_outbox`). `record` writes a matchup's event in the transaction
//! that made its change; the publisher dispatches it after the commit and again, after a lease,
//! when a publisher died or a listener failed, until it's published.

use laravel::container::Registrar;

/// Step 2 registers the outbox's tick here.
pub(crate) fn register(_app: &mut Registrar) {}
