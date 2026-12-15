//! `dirust undo [ID]`.

use std::io::Write;
use std::path::Path;

use dirust_core::journal::OperationId;
use dirust_core::pathcodec::path_to_json;
use dirust_core::session::Session;
use dirust_core::undo::build_undo_plan;
use serde_json::json;

use super::{Ctx, Engine, approve_and_apply};
use crate::exit::ExitStatus;
use crate::output::{CliError, Success, human_plan};

pub fn run(
    ctx: &Ctx,
    id: Option<i64>,
    dry_run: bool,
    plan_out: Option<&Path>,
    yes: bool,
) -> Result<Success, CliError> {
    let engine = Engine::discover()?;
    // Even a dry run needs a reconciled journal, so it takes the session too.
    let mut session = engine.session(ctx)?;
    plan_and_apply(ctx, &engine, &mut session, id, dry_run, plan_out, yes)
        .map_err(|e| e.with_reconciled(session.reconciled()))
}

fn plan_and_apply(
    ctx: &Ctx,
    engine: &Engine,
    session: &mut Session,
    id: Option<i64>,
    dry_run: bool,
    plan_out: Option<&Path>,
    yes: bool,
) -> Result<Success, CliError> {
    let plan = build_undo_plan(session.journal(), id.map(OperationId))?;

    if let Some(out) = plan_out {
        let text = plan.to_json()?;
        // Never overwrite: an existing file at FILE is an error.
        let mut file = std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(out)
            .map_err(|e| CliError::io("cannot create plan file", out, &e))?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| CliError::io("cannot write plan file", out, &e))?;
        return Ok(Success {
            data: json!({
                "plan_out": path_to_json(out),
                "plan": plan,
                "reconciled": session.reconciled(),
            }),
            human: format!("undo plan written to {}\n", out.display()),
            exit: ExitStatus::Success,
        });
    }
    if dry_run {
        return Ok(Success {
            human: human_plan(&plan),
            data: json!({ "plan": plan, "reconciled": session.reconciled() }),
            exit: ExitStatus::Success,
        });
    }
    approve_and_apply(ctx, engine, session, &plan, yes)
}
