//! The `organization` feature: each laravel-organization `Organization` has its own tickets,
//! matchups, ratings and leases, in the shared database or in a database of its own. Without the
//! feature, everything is organization `0`.

use std::future::IntoFuture;

use crate::Error;

/// The current organization's id for `call`, or `Config` outside one: with the feature every
/// ticket, matchup and rating is an organization's, so a call that lost its organization fails
/// rather than act in none.
#[cfg(feature = "organization")]
pub(crate) fn current_organization(call: &str) -> Result<i64, Error> {
    laravel_organization::Organization::current()
        .map(|organization| organization.id)
        .ok_or_else(|| {
            Error::config(
                call,
                "ran with no organization current: run it inside organization.execute(..), or on a route behind laravel-organization's IdentifyOrganization",
            )
        })
}

/// `0`: without the `organization` feature there's one set of everything.
#[cfg(not(feature = "organization"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the organization feature fails here with no organization current"
)]
pub(crate) fn current_organization(_call: &str) -> Result<i64, Error> {
    Ok(0)
}

/// Runs `work`, which names its organization itself, past laravel-organization's guard: an
/// `insert_or_ignore` or upsert (which the guard refuses everywhere, as one that could meet another
/// organization's row; the unique keys start with `organization_id`, so these can't), and the
/// reads and deletes that span every organization.
#[cfg(feature = "organization")]
pub(crate) async fn unscoped<F: IntoFuture>(work: F) -> F::Output {
    laravel_organization::without_organization_scope(work).await
}

/// Runs `work`: without the `organization` feature there's no guard.
#[cfg(not(feature = "organization"))]
pub(crate) async fn unscoped<F: IntoFuture>(work: F) -> F::Output {
    work.await
}

/// An organization the matcher runs as: laravel-organization's.
#[cfg(feature = "organization")]
pub(crate) type Tenant = laravel_organization::Organization;

/// Organization `0`, the only one without the `organization` feature.
#[cfg(not(feature = "organization"))]
pub(crate) struct Tenant {
    pub id: i64,
}

/// The organizations to run, of `ids`, those with work in the shared database: the ones that
/// aren't trashed or suspended, and with a database for each organization every such one, since
/// their work is in their own databases.
#[cfg(feature = "organization")]
pub(crate) async fn tenants(ids: Vec<i64>) -> laravel::Result<Vec<Tenant>> {
    use laravel_organization::Organization;

    let mut active = Organization::deleted_at.is_null() & Organization::suspended_at.is_null();
    if !own_databases() {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        active &= Organization::id.is_in(ids);
    }
    // ponytail: with a database for each organization, every active one each run, on every
    // server; keep a central list of the organizations with open tickets if there are thousands.
    Organization::query()
        .filter(active)
        .order_by(Organization::id.asc())
        .get()
        .await
}

/// Organization `0`, if `ids` has it.
#[cfg(not(feature = "organization"))]
pub(crate) async fn tenants(ids: Vec<i64>) -> laravel::Result<Vec<Tenant>> {
    Ok(if ids.contains(&0) {
        vec![Tenant { id: 0 }]
    } else {
        Vec::new()
    })
}

/// Runs `work` as `tenant`, as its requests run: its queries, hand-offs and listeners are its
/// own, on its own database if it has one.
#[cfg(feature = "organization")]
pub(crate) async fn as_tenant<T, F>(tenant: &Tenant, work: impl FnOnce() -> F) -> laravel::Result<T>
where
    F: IntoFuture<Output = laravel::Result<T>>,
{
    tenant.execute(work).await
}

/// Runs `work`.
#[cfg(not(feature = "organization"))]
pub(crate) async fn as_tenant<T, F>(_: &Tenant, work: impl FnOnce() -> F) -> laravel::Result<T>
where
    F: IntoFuture<Output = laravel::Result<T>>,
{
    work().await
}

/// `work`'s answer for each database the crate's tables are in: past the guard, once in a shared
/// database, and in each organization's own as that organization with a database for each.
pub(crate) async fn each_database<T, F>(work: impl Fn() -> F) -> laravel::Result<Vec<T>>
where
    F: IntoFuture<Output = laravel::Result<T>>,
{
    #[cfg(feature = "organization")]
    if own_databases() {
        let mut answers = Vec::new();
        for organization in laravel_organization::Organization::query().get().await? {
            answers.push(organization.execute(|| unscoped(work())).await?);
        }
        return Ok(answers);
    }
    Ok(vec![unscoped(work()).await?])
}

/// Whether each organization has a database of its own: laravel-organization's provider sets it
/// from its isolation, and has no other way to ask.
#[cfg(feature = "organization")]
fn own_databases() -> bool {
    laravel::config()
        .section::<laravel_organization::OrganizationConfig>()
        .own_databases
}

/// The crate's tables, for each organization's database with laravel-organization's
/// `DatabasePerOrganization`, beside your own organizations' migrations:
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
/// # impl laravel_organization::HasOrganizations for User {}
/// use laravel_organization::{DatabasePerOrganization, OrganizationServiceProvider};
///
/// let provider = OrganizationServiceProvider::<User>::new()
///     .isolation(DatabasePerOrganization::new().migrations(laravel_matchmaking::migrations()));
/// ```
///
/// The provider migrates the central database with them too, where they stay empty.
#[cfg(feature = "organization")]
#[must_use]
pub fn migrations() -> laravel::db::Migrations {
    crate::service_provider::migrations()
}
