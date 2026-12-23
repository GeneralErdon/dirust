//! Subcommand implementations.

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

use dirust_core::config::Config;
use dirust_core::execute::validate::validate;
use dirust_core::execute::{ActionOutcome, ApplyContext, ApplyReport, apply};
use dirust_core::fsops::RealFs;
use dirust_core::journal::{Journal, OperationStatus};
use dirust_core::paths::{AppDirs, ProtectedPaths, home_dir};
use dirust_core::pins::Pins;
use dirust_core::plan::Plan;
use dirust_core::progress::{CancelToken, Event, ProgressSink};
use dirust_core::session::Session;
use serde_json::{Value, json};

use crate::cli::Command;
use crate::confirm::{Approval, ApprovalOpts, approve};
use crate::exit::ExitStatus;
use crate::output::{CliError, ErrorCode, Success, describe, print_stderr};

pub mod apply;
pub mod config;
pub mod history;
pub mod organize;
pub mod scan;
pub mod template;
pub mod undo;
pub mod usage;

/// Global options every command sees.
pub struct Ctx {
    pub json: bool,
    pub quiet: bool,
    pub no_input: bool,
}

/// Run one subcommand.
pub fn dispatch(ctx: &Ctx, command: &Command) -> Result<Success, CliError> {
    match command {
        Command::Scan {
            dir,
            recursive,
            exclude,
            no_examples,
        } => scan::run(dir, *recursive, exclude, *no_examples),
        Command::Usage { dir, depth, top } => usage::run(dir, *depth, *top),
        Command::Organize {
            dir,
            template,
            dest,
            set,
            recursive,
            exclude,
            folder_lang,
            dry_run,
            plan_out,
            detail,
            leftovers,
            assign,
            include_hand_placed,
            yes,
        } => organize::run(
            ctx,
            &organize::Args {
                dir,
                template: template.as_deref(),
                dest: dest.as_deref(),
                set,
                recursive: *recursive,
                exclude,
                folder_lang: folder_lang.as_deref(),
                dry_run: *dry_run,
                plan_out: plan_out.as_deref(),
                detail: *detail,
                leftovers: *leftovers,
                assign: assign.as_deref(),
                include_hand_placed: *include_hand_placed,
                yes: *yes,
            },
        ),
        Command::Apply { plan, yes } => apply::run(ctx, plan, *yes),
        Command::History { limit } => history::run(*limit),
        Command::Undo {
            id,
            dry_run,
            plan_out,
            yes,
        } => undo::run(ctx, *id, *dry_run, plan_out.as_deref(), *yes),
        Command::Template { action } => template::run(action),
        Command::Config { action } => config::run(ctx, action),
    }
}

/// Standard dirs, the protected set and the config for this user.
///
/// Commands that read or change folders (`scan`, `organize`, `apply`, `undo`)
/// build it: `history`, `config` and `template` never load the config, so a broken
/// config can still be inspected and repaired with dirust.
pub struct Engine {
    pub dirs: AppDirs,
    pub protected: ProtectedPaths,
    pub config: Config,
}

impl Engine {
    pub fn discover() -> Result<Engine, CliError> {
        let dirs = AppDirs::discover()?;
        let protected = ProtectedPaths::new(&home_dir()?, &dirs);
        let config = dirust_core::config::load(&dirust_core::config::config_path(&dirs))?;
        Ok(Engine {
            dirs,
            protected,
            config,
        })
    }

    /// Hand placements from earlier runs, read without a lock. No journal
    /// means none.
    pub fn pins(&self) -> Result<Pins, CliError> {
        Ok(Journal::open_read_only(&self.dirs.journal_path())?
            .map(|journal| journal.pins())
            .transpose()?
            .unwrap_or_default())
    }

    /// Approval options for this run.
    pub fn approval(&self, ctx: &Ctx, yes: bool) -> ApprovalOpts {
        ApprovalOpts {
            yes,
            no_input: ctx.no_input,
            json: ctx.json,
            auto_approve: self.config.auto_approve,
        }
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
    preview: &str,
    yes: bool,
) -> Result<Success, CliError> {
    validate(plan, &engine.protected, session.journal(), &RealFs)?;
    match approve(plan, preview, engine.approval(ctx, yes)) {
        Approval::Approved => {}
        Approval::NeedsConfirmation => {
            return Err(CliError::new(
                ErrorCode::ConfirmationRequired,
                "approval required; nothing was applied",
            )
            .with_details(json!({ "summary": plan.summary() })));
        }
        Approval::Declined => return Err(declined()),
    }
    prune_pins(session, plan);
    let report = apply_approved(ctx, engine, session, plan)?;
    Ok(render_report(plan, &report, session))
}

/// Forget hand placements under the plan's roots and destination whose
/// files changed. Housekeeping: a failure is ignored.
pub fn prune_pins(session: &mut Session, plan: &Plan) {
    let mut under = plan.roots.clone();
    under.extend(plan.dest.iter().cloned());
    let _ = session.journal_mut().prune_stale_pins(&RealFs, &under);
}

/// The error for a plan the user said no to.
pub fn declined() -> CliError {
    CliError::new(
        ErrorCode::ConfirmationRequired,
        "not approved; nothing was applied",
    )
}

/// Apply an approved plan with progress on stderr and Ctrl+C cancellation.
pub fn apply_approved(
    ctx: &Ctx,
    engine: &Engine,
    session: &mut Session,
    plan: &Plan,
) -> Result<ApplyReport, CliError> {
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
    Ok(apply(
        plan,
        ApplyContext {
            fs: &RealFs,
            session,
            protected: &engine.protected,
            progress,
            cancel: &cancel,
        },
    )?)
}

/// Exit status for a finished apply (M1 mapping).
pub fn report_exit(report: &ApplyReport) -> ExitStatus {
    match report.status {
        OperationStatus::Completed => ExitStatus::Success,
        OperationStatus::Partial | OperationStatus::Cancelled => ExitStatus::Partial,
        OperationStatus::Stopped | OperationStatus::Running => ExitStatus::Error,
    }
}

/// Counts of an apply report: (done, unchanged, skipped, failed) and a line
/// per problem.
pub fn outcome_counts(plan: &Plan, report: &ApplyReport) -> ([usize; 4], String) {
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
    if !report.attributes_lost.is_empty() {
        problems.push_str(&format!(
            "  note: {} file(s) lost their tags or other extended attributes; the destination's filesystem does not keep them\n",
            report.attributes_lost.len()
        ));
    }
    ([done, unchanged, skipped, failed], problems)
}

fn render_report(plan: &Plan, report: &ApplyReport, session: &Session) -> Success {
    let exit = report_exit(report);
    let mut data = serde_json::to_value(report).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut data {
        map.insert(
            "reconciled".to_owned(),
            serde_json::to_value(session.reconciled()).unwrap_or(Value::Null),
        );
    }

    let ([done, unchanged, skipped, failed], problems) = outcome_counts(plan, report);
    let human = format!(
        "operation #{}: {}\n  done {done} · unchanged {unchanged} · skipped {skipped} · failed {failed}\n{problems}",
        report.operation.0,
        report.status.as_str(),
    );
    Success { data, human, exit }
}
