//! Room for the `organization` feature, once laravel-organization 0.3.0 is out: every row has an
//! `organization_id`, and every call takes it from here.

use crate::Error;

/// The organization `call` acts in: `0` until the `organization` feature, which will answer the
/// current laravel-organization's id, or `Config` with none current, so a call that lost its
/// organization fails rather than act in none.
#[expect(
    clippy::unnecessary_wraps,
    reason = "the organization feature fails here with no organization current"
)]
pub(crate) fn current_organization(_call: &str) -> Result<i64, Error> {
    Ok(0)
}
