//! Progress events and cooperative cancellation.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::execute::ActionOutcome;
use crate::plan::Action;

/// Receives progress events from long operations.
pub trait ProgressSink: Sync {
    /// Called for every event, on the applying thread.
    fn on_event(&self, event: Event<'_>);
}

/// A progress event.
#[derive(Debug, Clone, Copy)]
pub enum Event<'a> {
    /// Apply started with `total` actions.
    Started {
        /// Number of actions in the plan.
        total: usize,
    },
    /// An action is about to run.
    ActionStarted {
        /// Position in the plan.
        seq: u32,
        /// The action.
        action: &'a Action,
    },
    /// An action finished.
    ActionFinished {
        /// Position in the plan.
        seq: u32,
        /// What happened.
        outcome: &'a ActionOutcome,
    },
    /// Apply finished (also after cancellation or a stop).
    Finished,
}

/// Ignores every event.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProgress;

impl ProgressSink for NoProgress {
    fn on_event(&self, _event: Event<'_>) {}
}

/// Shared flag: the current action finishes, then apply stops cleanly.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// Request cancellation.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether cancellation was requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}
