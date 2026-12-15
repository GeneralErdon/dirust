//! Approval of non-destructive plans (y/N). Destructive plans need the PIN
//! flow, which arrives with the first destructive command (M4).

use std::io::{self, BufRead, IsTerminal, Write};

use dirust_core::plan::Plan;

use crate::output::human_plan;

/// Result of asking for approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    /// Go ahead.
    Approved,
    /// The user answered no.
    Declined,
    /// No way to ask (no terminal, `--no-input`) or the plan needs a PIN.
    NeedsConfirmation,
}

/// Approve `plan`: `--yes` for non-destructive plans, otherwise ask on the
/// terminal. Prompt and summary go to stderr so stdout stays clean.
pub fn approve(plan: &Plan, yes: bool, no_input: bool) -> Approval {
    if plan.is_destructive() {
        return Approval::NeedsConfirmation;
    }
    if yes {
        return Approval::Approved;
    }
    if no_input || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Approval::NeedsConfirmation;
    }
    let mut err = io::stderr().lock();
    let _ = write!(
        err,
        "{}Apply {} action(s)? [y/N] ",
        human_plan(plan),
        plan.actions.len()
    );
    let _ = err.flush();
    drop(err);
    let mut answer = String::new();
    match io::stdin().lock().read_line(&mut answer) {
        Ok(_) if matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") => Approval::Approved,
        _ => Approval::Declined,
    }
}
