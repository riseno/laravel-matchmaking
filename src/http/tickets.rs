//! Step 4: `GET {MATCHMAKING_PATH}/tickets/{ticket}`, the signed-in player's ticket, in the `web`
//! group for `U`, and under `/api` behind `Authenticate::via::<G>()` with no session for `G`.

use laravel::auth::{Authenticatable, RequestGuard};
use laravel::container::Registrar;
use laravel::http::MiddlewareGroup;

use crate::Matchable;

/// Step 4: the route for the signed-in `U`, in the `web` group, behind `middleware`.
#[expect(
    clippy::extra_unused_type_parameters,
    reason = "step 4 registers the route for it"
)]
pub(crate) fn register<U: Matchable + Authenticatable>(
    _app: &mut Registrar,
    _middleware: &MiddlewareGroup,
) {
    todo!("step 4: the ticket route")
}

/// Step 4: the route for `G`'s users, in the `api` group, behind the guard, then `middleware`.
#[expect(
    clippy::extra_unused_type_parameters,
    reason = "step 4 registers the route for it"
)]
pub(crate) fn register_tokens<G: RequestGuard<User: Matchable>>(
    _app: &mut Registrar,
    _middleware: &MiddlewareGroup,
) {
    todo!("step 4: the token route")
}
