//! The ticket route, which `MatchmakingServiceProvider::routes::<U>()` registers for the player
//! model `U`, and `tokens::<G>()` for game clients that the app's guard `G` signs in.

mod tickets;

pub(crate) use tickets::{register, register_tokens};
