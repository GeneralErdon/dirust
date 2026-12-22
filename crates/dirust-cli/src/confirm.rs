//! Approval of non-destructive plans (y/N). Destructive plans need the PIN
//! flow, which arrives with the first destructive command (M4).

use std::io::{self, BufRead, IsTerminal, Write};

use dirust_core::plan::Plan;

use crate::output::printable;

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

/// What may approve a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovalOpts {
    /// `--yes` was given.
    pub yes: bool,
    /// `--no-input` was given.
    pub no_input: bool,
    /// `--json` was given (`auto_approve` is then ignored).
    pub json: bool,
    /// The config's `auto_approve`.
    pub auto_approve: bool,
}

/// A person can be asked: stdin and stdout are terminals and `--no-input`
/// is not set.
pub fn interactive(no_input: bool) -> bool {
    !no_input && io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Approve `plan`. Order: destructive plans never; `--yes`; nobody to ask;
/// `auto_approve` (interactive, not `--json`, and no hand placements in the
/// plan); otherwise print
/// `preview` and ask y/N on stderr, so stdout stays clean.
pub fn approve(plan: &Plan, preview: &str, opts: ApprovalOpts) -> Approval {
    if plan.is_destructive() {
        return Approval::NeedsConfirmation;
    }
    if opts.yes {
        return Approval::Approved;
    }
    if !interactive(opts.no_input) {
        return Approval::NeedsConfirmation;
    }
    if opts.auto_approve && !opts.json && !plan.has_pinned_moves() {
        return Approval::Approved;
    }
    if ask(&format!(
        "{preview}Apply {} action(s)? [y/N] ",
        plan.actions.len()
    )) {
        Approval::Approved
    } else {
        Approval::Declined
    }
}

/// Print `prompt` on stderr and read a yes/no answer (default no).
pub fn ask(prompt: &str) -> bool {
    let mut err = io::stderr().lock();
    let _ = write!(err, "{}", printable(prompt));
    let _ = err.flush();
    drop(err);
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer).is_ok()
        && matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}
