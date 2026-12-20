//! The crate's commands and their schedule.

mod match_queues;
mod prune;

use laravel::container::Registrar;

pub(crate) fn register(app: &mut Registrar) {
    match_queues::register(app);
    prune::register(app);
}
