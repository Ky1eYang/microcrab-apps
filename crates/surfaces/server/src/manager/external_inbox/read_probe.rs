//! Count calls at the authenticated observer boundary without instrumenting production.
//! Keep independent tests and background Session work out of the observed request.
use std::cell::Cell;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Reads {
    pub(crate) checkpoint: usize,
    pub(crate) alias_list: usize,
    pub(crate) keyed: usize,
    pub(crate) reply: usize,
}

tokio::task_local! {
    pub(crate) static READS: Cell<Reads>;
}

pub(super) fn record(change: impl FnOnce(&mut Reads)) {
    let _ = READS.try_with(|reads| {
        let mut next = reads.get();
        change(&mut next);
        reads.set(next);
    });
}

pub(crate) fn take() -> Reads {
    READS.with(Cell::take)
}
