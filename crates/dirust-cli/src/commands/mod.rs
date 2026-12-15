//! Subcommand implementations.

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

use dirust_core::execute::validate::validate;
use dirust_core::execute::{ActionOutcome, ApplyContext, ApplyReport, apply};
use dirust_core::fsops::RealFs;
use dirust_core::journal::OperationStatus;
use dirust_core::paths::{AppDirs, ProtectedPaths, home_dir};
use dirust_core::plan::Plan;
use dirust_core::progress::{CancelToken, Event, ProgressSink};
use dirust_core::session::Session;
use serde_json::{Value, json};

use crate::cli::Command;
use crate::confirm::{Approval, approve};
use crate::exit::ExitStatus;
use crate::output::{CliError, ErrorCode, Success, describe, print_stderr};

pub mod apply;
pub mod history;
pub mod undo;

/// Global options every command sees.
pub struct Ctx {
    pub json: bool,
    pub quiet: bool,
    pub no_input: bool,
}

/// Run one subcommand.
pub fn dispatch(ctx: &Ctx, command: &Command) -> Result<Success, CliError> {
    match command {
        Command::Apply { plan, yes } => apply::run(ctx, plan, *yes),
        Command::History { limit } => history::run(*limit),
        Command::Undo {
            id,
            dry_run,
            plan_out,
            yes,
        } => undo::run(ctx, *id, *dry_run, plan_out.as_deref(), *yes),
    }
}

/// Standard dirs and the protected set for this user.
pub struct Engine {
    pub dirs: AppDirs,
    pub protected: ProtectedPaths,
}

impl Engine {
    pub fn discover() -> Result<Engine, CliError> {
        let dirs = AppDirs::discover()?;
        let protected = ProtectedPaths::new(&home_dir()?, &dirs);
        Ok(Engine { dirs, protected })
    }

    /// Lock → journal → reconcile. Tells the user about reconciled actions.
    pub fn session(&self, ctx: &Ctx) -> Result<Session, CliError> {
        let session = Session::open(&self.dirs, &RealFs)?;
        if !ctx.json && !session.reconciled().is_empty() {
            print_stderr(&format!(
                "note: recovered {} action(s) interrupted by an earlier crash (see `dirust history`)\n",
                session.reconciled().len()
            ));
        }
        Ok(session)
    }
}

/// Progress on stderr, only when it is a terminal and not `--quiet`.
struct StderrProgress {
    total: AtomicUsize,
    done: AtomicUsize,
}

impl ProgressSink for StderrProgress {
    fn on_event(&self, event: Event<'_>) {
        let mut err = io::stderr().lock();
        match event {
            Event::Started { total } => self.total.store(total, Ordering::Relaxed),
            Event::ActionFinished { .. } => {
                let done = self.done.fetch_add(1, Ordering::Relaxed) + 1;
                let _ = write!(err, "\r[{done}/{}]", self.total.load(Ordering::Relaxed));
            }
            Event::Finished => {
                let _ = writeln!(err);
            }
            Event::ActionStarted { .. } => {}
        }
        let _ = err.flush();
    }
}

struct Silent;
impl ProgressSink for Silent {
    fn on_event(&self, _event: Event<'_>) {}
}

/// Validate, ask for approval, apply with progress and Ctrl+C, and render the report.
pub fn approve_and_apply(
    ctx: &Ctx,
    engine: &Engine,
    session: &mut Session,
    plan: &Plan,
    yes: bool,
) -> Result<Success, CliError> {
    validate(plan, &engine.protected, session.journal(), &RealFs)?;
    match approve(plan, yes, ctx.no_input) {
        Approval::Approved => {}
        Approval::NeedsConfirmation => {
            return Err(CliError::new(
                ErrorCode::ConfirmationRequired,
                "approval required; nothing was applied",
            )
            .with_details(json!({ "summary": plan.summary() })));
        }
        Approval::Declined => {
            return Err(CliError::new(
                ErrorCode::ConfirmationRequired,
                "not approved; nothing was applied",
            ));
        }
    }

    // Installed only now: before this point, Ctrl+C simply ends the process.
    let cancel = CancelToken::default();
    let handler_token = cancel.clone();
    let _ = ctrlc::set_handler(move || handler_token.cancel());

    let show_progress = !ctx.json && !ctx.quiet && io::stderr().is_terminal();
    let stderr_progress = StderrProgress {
        total: AtomicUsize::new(0),
        done: AtomicUsize::new(0),
    };
    let progress: &dyn ProgressSink = if show_progress {
        &stderr_progress
    } else {
        &Silent
    };
    let report = apply(
        plan,
        ApplyContext {
            fs: &RealFs,
            session,
            protected: &engine.protected,
            progress,
            cancel: &cancel,
        },
    )?;
    Ok(render_report(plan, &report, session))
}

fn render_report(plan: &Plan, report: &ApplyReport, session: &Session) -> Success {
    let exit = match report.status {
        OperationStatus::Completed => ExitStatus::Success,
        OperationStatus::Partial | OperationStatus::Cancelled => ExitStatus::Partial,
        OperationStatus::Stopped | OperationStatus::Running => ExitStatus::Error,
    };
    let mut data = serde_json::to_value(report).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut data {
        map.insert(
            "reconciled".to_owned(),
            serde_json::to_value(session.reconciled()).unwrap_or(Value::Null),
        );
    }

    let (mut done, mut unchanged, mut skipped, mut failed) = (0, 0, 0, 0);
    let mut problems = String::new();
    for outcome in &report.outcomes {
        let action = usize::try_from(outcome.seq())
            .ok()
            .and_then(|i| plan.actions.get(i));
        let what = action.map(describe).unwrap_or_default();
        match outcome {
            ActionOutcome::Done { .. } => done += 1,
            ActionOutcome::Unchanged { .. } => unchanged += 1,
            ActionOutcome::Skipped { reason, .. } => {
                skipped += 1;
                problems.push_str(&format!("  skipped ({}): {what}\n", reason.as_str()));
            }
            ActionOutcome::Failed { error, .. } => {
                failed += 1;
                problems.push_str(&format!("  failed ({error}): {what}\n"));
            }
        }
    }
    let human = format!(
        "operation #{}: {}\n  done {done} · unchanged {unchanged} · skipped {skipped} · failed {failed}\n{problems}",
        report.operation.0,
        report.status.as_str(),
    );
    Success { data, human, exit }
}
