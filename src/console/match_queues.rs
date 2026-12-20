//! Step 2: `matchmaking:match`, every second on every app server, each queue under its lease.

use laravel::container::Registrar;

/// Step 2 registers `matchmaking:match` and its schedule here.
pub(crate) fn register(_app: &mut Registrar) {}
