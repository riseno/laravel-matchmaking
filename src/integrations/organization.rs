//! The `organization` feature: each laravel-organization `Organization` has its own tickets,
//! matchups, ratings and leases, in the shared database or in a database of its own. Without the
//! feature, everything is organization `0`.

use std::future::IntoFuture;

use laravel::str::Ulid;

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

/// Runs `work` on the central database: laravel-game-server's tables, and the list of the
/// organizations with work, are there whatever laravel-organization's isolation. `work` builds its
/// queries there, as a query takes its connection when it's built.
#[cfg(feature = "organization")]
pub(crate) async fn central<F: IntoFuture>(work: impl FnOnce() -> F) -> F::Output {
    laravel_organization::central(work).await
}

/// Runs `work`.
#[cfg(all(feature = "game-server", not(feature = "organization")))]
pub(crate) async fn central<F: IntoFuture>(work: impl FnOnce() -> F) -> F::Output {
    work().await
}

/// An organization the matcher runs as: laravel-organization's.
#[cfg(feature = "organization")]
pub(crate) type Tenant = laravel_organization::Organization;

/// Organization `0`, the only one without the `organization` feature.
#[cfg(not(feature = "organization"))]
pub(crate) struct Tenant {
    pub id: i64,
}

/// With a database for each organization, the central database lists the organizations
/// matchmaking has been in, so the matcher and the prune reach theirs alone, not every
/// organization's database every second. `noted` is set while the organization has work, a new
/// ULID each time some comes, and `NULL` once a run left it none.
#[cfg(feature = "organization")]
const LISTED: &str = "matchmaking_organizations";

#[cfg(feature = "organization")]
#[derive(laravel::db::FromRow)]
struct Listed {
    organization_id: i64,
    noted: Ulid,
}

/// The organizations to run that aren't trashed or suspended: in a shared database those that
/// `working` finds work for, and with a database for each, those the list has with work, each
/// with its note, for [`idle`].
#[cfg(feature = "organization")]
pub(crate) async fn tenants<F>(
    working: impl FnOnce() -> F,
) -> laravel::Result<Vec<(Tenant, Option<Ulid>)>>
where
    F: IntoFuture<Output = laravel::Result<Vec<i64>>>,
{
    use laravel::db::{self, col};
    use laravel_organization::Organization;

    let (ids, notes) = if own_databases() {
        let listed: Vec<Listed> = central(|| {
            db::table(LISTED)
                .select(["organization_id", "noted"])
                .filter(col("noted").is_not_null())
                .get()
        })
        .await?;
        let ids = listed.iter().map(|listed| listed.organization_id).collect();
        (ids, listed)
    } else {
        (working().await?, Vec::new())
    };
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let organizations = Organization::query()
        .filter(
            Organization::deleted_at.is_null()
                & Organization::suspended_at.is_null()
                & Organization::id.is_in(ids),
        )
        .order_by(Organization::id.asc())
        .get()
        .await?;
    Ok(organizations
        .into_iter()
        .map(|organization| {
            let noted = notes
                .iter()
                .find(|listed| listed.organization_id == organization.id)
                .map(|listed| listed.noted);
            (organization, noted)
        })
        .collect())
}

/// Organization `0`, if `working` finds work for it.
#[cfg(not(feature = "organization"))]
pub(crate) async fn tenants<F>(
    working: impl FnOnce() -> F,
) -> laravel::Result<Vec<(Tenant, Option<Ulid>)>>
where
    F: IntoFuture<Output = laravel::Result<Vec<i64>>>,
{
    Ok(if working().await?.contains(&0) {
        vec![(Tenant { id: 0 }, None)]
    } else {
        Vec::new()
    })
}

/// Lists `organization_id` as having work, with a database for each organization: call it right
/// after the commit that gave it a searching ticket. Tried twice; a server that dies between that
/// commit and this leaves the ticket unlisted, so unmatched, until its TTL, when its player's next
/// join expires it and lists the organization again.
#[cfg(feature = "organization")]
pub(crate) async fn note_work(organization_id: i64) -> laravel::Result<()> {
    use laravel::db::{self, values};

    if !own_databases() {
        return Ok(());
    }
    let note = || {
        let noted = laravel::str::ulid();
        central(move || {
            db::table(LISTED).upsert(
                values! { organization_id: organization_id, noted: noted },
                ["organization_id"],
                values! { noted: noted },
            )
        })
    };
    if note().await.is_err() {
        note().await?;
    }
    Ok(())
}

/// Nothing to list without the `organization` feature.
#[cfg(not(feature = "organization"))]
pub(crate) async fn note_work(_: i64) -> laravel::Result<()> {
    Ok(())
}

/// Takes `organization_id`'s work off the list, after a run that left it none, unless work came
/// since: its note is still `noted`, the one the run started with.
#[cfg(feature = "organization")]
pub(crate) async fn idle(organization_id: i64, noted: Ulid) -> laravel::Result<()> {
    use laravel::db::{self, col, values};

    central(|| {
        db::table(LISTED)
            .filter(col("organization_id").eq(organization_id) & col("noted").eq(noted))
            .update(values! { noted: None::<Ulid> })
    })
    .await?;
    Ok(())
}

/// Nothing is listed without the `organization` feature.
#[cfg(not(feature = "organization"))]
pub(crate) async fn idle(_: i64, _: Ulid) -> laravel::Result<()> {
    Ok(())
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
/// database, and with a database for each organization in each listed one's, as that
/// organization. One organization's failure doesn't keep the others from theirs: it fails once
/// every one ran, naming each that failed.
pub(crate) async fn each_database<T, F>(work: impl Fn() -> F) -> laravel::Result<Vec<T>>
where
    F: IntoFuture<Output = laravel::Result<T>>,
{
    #[cfg(feature = "organization")]
    if own_databases() {
        use laravel_organization::Organization;

        let listed: Vec<i64> =
            central(|| laravel::db::table(LISTED).pluck("organization_id")).await?;
        if listed.is_empty() {
            return Ok(Vec::new());
        }
        let (mut answers, mut failed) = (Vec::new(), Vec::new());
        let organizations = Organization::query()
            .filter(Organization::id.is_in(listed))
            .order_by(Organization::id.asc())
            .get()
            .await?;
        for organization in organizations {
            match organization.execute(|| unscoped(work())).await {
                Ok(answer) => answers.push(answer),
                Err(error) => {
                    failed.push(format!("organization {} failed: {error}", organization.id))
                }
            }
        }
        if !failed.is_empty() {
            return Err(laravel::Error::msg(format!(
                "every other organization's database was done, and {}",
                failed.join("; and ")
            )));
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
/// The provider migrates the central database with them too, where they stay empty but for the
/// list of the organizations matchmaking has been in.
#[cfg(feature = "organization")]
#[must_use]
pub fn migrations() -> laravel::db::Migrations {
    crate::service_provider::migrations()
}

#[cfg(all(test, feature = "organization"))]
mod tests {
    use laravel::model::create;
    use laravel_organization::{
        DatabasePerOrganization, Organization, OrganizationServiceProvider,
    };

    use super::*;
    use crate::Matchmaking;
    use crate::common::{User, bare, cluster_with, queues, user, within};

    #[tokio::test]
    async fn work_noted_while_a_run_had_the_list_keeps_its_organization_on_it() {
        let cluster =
            cluster_with(1, |url, _| {
                bare(url)
                    .with_env("ORGANIZATION_PROJECTS", "false")
                    .with_providers(|providers| {
                        providers.add(OrganizationServiceProvider::<User>::new().isolation(
                            DatabasePerOrganization::new().migrations(crate::migrations()),
                        ));
                        providers.add(queues());
                    })
            })
            .await;
        let acme = cluster
            .app()
            .scope(async || {
                create!(Organization {
                    name: "Acme",
                    owner_id: 1
                })
                .await
                .unwrap()
            })
            .await;
        let join = async |player: u64| {
            cluster
                .app()
                .scope(async || {
                    within(&acme, async || {
                        Matchmaking::queue("duel")
                            .join(&user(player))
                            .await
                            .unwrap();
                    })
                    .await;
                })
                .await;
        };
        let listed = async || {
            cluster
                .app()
                .scope(async || {
                    tenants(async || Ok(Vec::new()))
                        .await
                        .unwrap()
                        .into_iter()
                        .map(|(tenant, noted)| (tenant.id, noted.unwrap()))
                        .collect::<Vec<_>>()
                })
                .await
        };
        join(1).await;
        let [(id, read)] = listed().await[..] else {
            panic!("Acme isn't listed");
        };
        // A join after the run read the list: the run's note is out of date, so Acme stays.
        join(2).await;
        cluster
            .app()
            .scope(async || idle(id, read).await.unwrap())
            .await;
        let [(_, now)] = listed().await[..] else {
            panic!("Acme came off the list though work came after the run read it");
        };
        assert_ne!(now, read);
        cluster
            .app()
            .scope(async || idle(id, now).await.unwrap())
            .await;
        assert_eq!(listed().await, []);
    }
}
