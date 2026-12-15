//! `dirust apply <PLAN>`.

use std::io;
use std::path::Path;

use dirust_core::plan::Plan;

use super::{Ctx, Engine, approve_and_apply};
use crate::output::{CliError, ErrorCode, Success};

pub fn run(ctx: &Ctx, plan_path: &Path, yes: bool) -> Result<Success, CliError> {
    let text = std::fs::read_to_string(plan_path).map_err(|e| {
        if e.kind() == io::ErrorKind::InvalidData {
            CliError::new(
                ErrorCode::InvalidPlan,
                format!("plan {} is not valid UTF-8 text", plan_path.display()),
            )
        } else {
            CliError::io("cannot read plan", plan_path, &e)
        }
    })?;
    let plan = Plan::from_json(&text)?;
    let engine = Engine::discover()?;
    let mut session = engine.session(ctx)?;
    approve_and_apply(ctx, &engine, &mut session, &plan, yes)
        .map_err(|e| e.with_reconciled(session.reconciled()))
}
