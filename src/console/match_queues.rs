//! `matchmaking:match`, every second on every app server: each queue runs under its own lease, so
//! the servers share the queues, and the matcher's counted writes keep it right whatever the
//! leases do.

use laravel::console::{Console, clap};
use laravel::container::Registrar;

use crate::models::matcher;

/// Match every queue's tickets once: expiry, hand-offs, matching.
#[derive(clap::Parser)]
#[command(name = "matchmaking:match")]
pub(crate) struct MatchQueues;

#[laravel::console::command]
impl MatchQueues {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let ran = matcher::run(laravel::now().timestamp()).await?;
        console.info(format!(
            "Matchups found: {}; assigned: {}; failed their hand-off: {}. Players' tickets expired: {}. Queues run: {}; held by another server: {}.",
            ran.found, ran.assigned, ran.failed, ran.expired, ran.queues, ran.skipped
        ));
        Ok(())
    }
}

/// The command, and its schedule. No `on_one_runner()`, whose cache lock deadlocks on MySQL's
/// database store: each queue's lease shares the work instead.
pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<MatchQueues>();
    app.schedule().command("matchmaking:match").every_second();
}
