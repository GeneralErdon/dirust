//! `dirust organize <DIR>`.

use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;
use std::time::{Duration, SystemTime};

use dirust_core::config::templates_dir;
use dirust_core::execute::ApplyReport;
use dirust_core::execute::validate::validate;
use dirust_core::fsops::RealFs;
use dirust_core::journal::Journal;
use dirust_core::names::FolderLanguage;
use dirust_core::organize::assign::{AssignIssue, Assignments, MAX_ASSIGN_BYTES};
use dirust_core::organize::report::PlanReport;
use dirust_core::organize::{OrganizeError, OrganizeRequest, organize_plan};
use dirust_core::plan::Plan;
use dirust_core::plan_store::{plans_dir, prune_plans, save_plan};
use dirust_core::session::Session;
use dirust_core::template::resolve_vars;
use dirust_core::template::store::TemplateStore;
use serde_json::{Value, json};

use super::{Ctx, Engine, apply_approved, declined, outcome_counts, prune_pins, report_exit};
use crate::confirm::{Approval, approve};
use crate::exit::ExitStatus;
use crate::output::{CliError, ErrorCode, Success};
use crate::summary::{SummaryOpts, human_preview, summary_json};

/// Saved plans older than this are deleted at the start of `organize`.
const SAVED_PLAN_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// Command-line arguments of `organize`.
pub struct Args<'a> {
    pub dir: &'a Path,
    pub template: Option<&'a str>,
    pub dest: Option<&'a Path>,
    pub set: &'a [String],
    pub recursive: bool,
    pub exclude: &'a [String],
    pub folder_lang: Option<&'a str>,
    pub dry_run: bool,
    pub plan_out: Option<&'a Path>,
    pub detail: bool,
    pub leftovers: bool,
    pub assign: Option<&'a Path>,
    pub include_hand_placed: bool,
    pub yes: bool,
}

pub fn run(ctx: &Ctx, args: &Args<'_>) -> Result<Success, CliError> {
    let engine = Engine::discover()?;
    let plans = plans_dir(&engine.dirs);
    // Housekeeping only: a failure to prune must not stop organizing.
    let _ = prune_plans(&plans, SystemTime::now(), SAVED_PLAN_MAX_AGE);

    let mut request = build_request(&engine, args)?;
    let (mut plan, mut report) = organize_plan(&request, &RealFs)?;
    let mut session = None;
    if !args.dry_run && args.plan_out.is_none() && !plan.actions.is_empty() {
        let opened = engine.session(ctx)?;
        // Opening the session may have recovered a hand placement after a
        // crash, and another dirust may have finished meanwhile: plan again.
        let replan = opened
            .journal()
            .pins()
            .map_err(CliError::from)
            .and_then(|pins| {
                if pins == request.pins {
                    return Ok(None);
                }
                request.pins = pins;
                Ok(Some(organize_plan(&request, &RealFs)?))
            });
        if let Some(fresh) = replan.map_err(|e| e.with_reconciled(opened.reconciled()))? {
            (plan, report) = fresh;
        }
        session = Some(opened);
    }
    let summary = |plan_file: Option<&Path>, dry_run: bool| {
        let opts = SummaryOpts {
            dry_run,
            plan_file,
            detail: args.detail,
            leftovers: args.leftovers,
        };
        summary_json(&report, &plan, &opts)
    };
    let preview = human_preview(&report, &plan, engine.config.list_threshold, args.leftovers);

    if args.dry_run || args.plan_out.is_some() {
        // A preview must never show a plan that applying would reject.
        let journal = Journal::open_in_memory()?;
        validate(&plan, &engine.protected, &journal, &RealFs)?;
        if let Some(out) = args.plan_out {
            write_plan_out(&plan, out)?;
            return Ok(Success {
                data: summary(Some(out), true),
                human: format!("{preview}plan written to {}\n", out.display()),
                exit: ExitStatus::Success,
            });
        }
        return Ok(Success {
            data: summary(None, true),
            human: preview,
            exit: ExitStatus::Success,
        });
    }
    let Some(mut session) = session.take_if(|_| !plan.actions.is_empty()) else {
        let mut data = summary(None, false);
        // Set when recovering from a crash left nothing else to do.
        if let Some(opened) = session.filter(|s| !s.reconciled().is_empty()) {
            data["reconciled"] = json!(opened.reconciled());
        }
        return Ok(Success {
            data,
            human: format!("{preview}nothing to do\n"),
            exit: ExitStatus::Success,
        });
    };

    approve_and_run(
        ctx,
        &engine,
        &mut session,
        &plan,
        &report,
        args,
        &preview,
        &plans,
    )
    .map_err(|e| e.with_reconciled(session.reconciled()))
}

fn build_request(engine: &Engine, args: &Args<'_>) -> Result<OrganizeRequest, CliError> {
    let config = &engine.config;
    let store = TemplateStore::new(templates_dir(&engine.dirs));
    let label = args.template.unwrap_or(&config.default_template);
    let template = store.load(label)?;

    let mut set = BTreeMap::new();
    for item in args.set {
        let Some((key, value)) = item.split_once('=') else {
            return Err(CliError::new(
                ErrorCode::UsageError,
                format!("--set expects KEY=VALUE, got `{item}`"),
            ));
        };
        set.insert(key.trim().to_owned(), value.to_owned());
    }
    let vars = resolve_vars(&template, &set)?;

    let lang = match args.folder_lang {
        Some(code) => FolderLanguage::parse(code).ok_or_else(|| {
            CliError::new(
                ErrorCode::UsageError,
                format!("unknown folder language `{code}`"),
            )
        })?,
        None => config.folder_language,
    };
    let dest = args
        .dest
        .map(Path::to_path_buf)
        .or_else(|| config.default_dest.clone())
        .unwrap_or_else(|| args.dir.to_path_buf());
    let mut exclude = config.exclude.clone();
    exclude.extend(args.exclude.iter().cloned());

    let (assignments, assignment_issues) = match args.assign {
        Some(path) => {
            let bytes = read_assignments(path)?;
            let (assignments, issues) = Assignments::parse(&bytes)
                .map_err(|issues| CliError::from(OrganizeError::InvalidAssignments(issues)))?;
            (Some(assignments), issues)
        }
        None => (None, Vec::new()),
    };
    let pins = engine.pins()?;

    Ok(OrganizeRequest {
        source: args.dir.to_path_buf(),
        dest,
        template,
        template_label: label.to_owned(),
        vars,
        recursive: args.recursive,
        include_hidden: config.include_hidden,
        exclude,
        min_age: Duration::from_secs(config.min_age_secs),
        lang,
        protected: engine.protected.clone(),
        assignments,
        assignment_issues,
        pins,
        include_hand_placed: args.include_hand_placed,
    })
}

/// One `syntax` issue as an `invalid_assignments` error.
fn assign_syntax(message: String) -> CliError {
    CliError::from(OrganizeError::InvalidAssignments(vec![AssignIssue::new(
        "syntax", None, message,
    )]))
}

/// Read an assignment file (`-`: stdin), at most `MAX_ASSIGN_BYTES`.
/// Missing → `io_error`; unreadable, not a regular file or too large →
/// `invalid_assignments` with a `syntax` issue.
fn read_assignments(path: &Path) -> Result<Vec<u8>, CliError> {
    let cap = MAX_ASSIGN_BYTES as u64 + 1;
    let mut bytes = Vec::new();
    let read = if path.as_os_str() == "-" {
        let stdin = io::stdin();
        if stdin.is_terminal() {
            return Err(CliError::new(
                ErrorCode::UsageError,
                "--assign - reads the assignments from stdin; pipe a file into it",
            ));
        }
        stdin.lock().take(cap).read_to_end(&mut bytes)
    } else {
        let file = dirust_core::fsops::open_regular(path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                CliError::io("cannot read assignments", path, &e)
            } else {
                assign_syntax(format!(
                    "cannot read {} as an assignment file: {e}",
                    path.display()
                ))
            }
        })?;
        file.take(cap).read_to_end(&mut bytes)
    };
    read.map_err(|e| assign_syntax(format!("cannot read {}: {e}", path.display())))?;
    if bytes.len() > MAX_ASSIGN_BYTES {
        return Err(assign_syntax(format!(
            "{} is larger than {} KiB",
            path.display(),
            MAX_ASSIGN_BYTES / 1024
        )));
    }
    Ok(bytes)
}

fn write_plan_out(plan: &Plan, out: &Path) -> Result<(), CliError> {
    let text = plan.to_json()?;
    let mut file = match std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(out)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(CliError::new(
                ErrorCode::PlanOutExists,
                format!("{} already exists; nothing was written", out.display()),
            )
            .with_details(json!({ "path": dirust_core::pathcodec::path_to_json(out) })));
        }
        Err(e) => return Err(CliError::io("cannot create plan file", out, &e)),
    };
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| CliError::io("cannot write plan file", out, &e))
}

#[allow(clippy::too_many_arguments)]
fn approve_and_run(
    ctx: &Ctx,
    engine: &Engine,
    session: &mut Session,
    plan: &Plan,
    report: &PlanReport,
    args: &Args<'_>,
    preview: &str,
    plans: &Path,
) -> Result<Success, CliError> {
    validate(plan, &engine.protected, session.journal(), &RealFs)?;
    match approve(plan, preview, engine.approval(ctx, args.yes)) {
        Approval::Approved => {}
        Approval::Declined => return Err(declined()),
        Approval::NeedsConfirmation => {
            let saved = save_plan(plans, plan, SystemTime::now())
                .map_err(|e| CliError::io("cannot save plan in", plans, &e))?;
            return Err(CliError::new(
                ErrorCode::ConfirmationRequired,
                format!(
                    "approval required; nothing was applied (plan saved to {})",
                    saved.display()
                ),
            )
            .with_details(summary_json(
                report,
                plan,
                &SummaryOpts {
                    dry_run: false,
                    plan_file: Some(&saved),
                    detail: args.detail,
                    leftovers: args.leftovers,
                },
            )));
        }
    }
    prune_pins(session, plan);
    let applied = apply_approved(ctx, engine, session, plan)?;
    let mut data = summary_json(
        report,
        plan,
        &SummaryOpts {
            dry_run: false,
            plan_file: None,
            detail: args.detail,
            leftovers: args.leftovers,
        },
    );
    if let Value::Object(map) = &mut data {
        map.insert("result".to_owned(), result_json(plan, &applied, session));
    }
    let ([done, unchanged, skipped, failed], problems) = outcome_counts(plan, &applied);
    Ok(Success {
        data,
        human: format!(
            "operation #{}: {}\n  done {done} · unchanged {unchanged} · skipped {skipped} · failed {failed}\n{problems}",
            applied.operation.0,
            applied.status.as_str(),
        ),
        exit: report_exit(&applied),
    })
}

fn result_json(plan: &Plan, applied: &ApplyReport, session: &Session) -> Value {
    let ([done, unchanged, skipped, failed], _) = outcome_counts(plan, applied);
    json!({
        "status": applied.status.as_str(),
        "done": done,
        "unchanged": unchanged,
        "failed": failed,
        "skipped": skipped,
        "attributes_lost": applied.attributes_lost.len(),
        "operation_id": applied.operation.0,
        "reconciled": session.reconciled(),
    })
}
