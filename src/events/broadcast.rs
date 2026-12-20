//! Step 4: with `MatchmakingServiceProvider::broadcast()`, `TicketUpdated` on
//! `private-matchmaking.{player}` when a player's ticket is matched, assigned or expires, each
//! player with their own seat.

use laravel::container::Registrar;

/// Step 4: the broadcast's listeners and its channel.
pub(crate) fn register(_app: &mut Registrar) {
    todo!("step 4: the broadcast")
}
