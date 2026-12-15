//! `dirust apply <PLAN>`.

use std::io::Read;
use std::path::Path;

use dirust_core::plan::Plan;

use super::{Ctx, Engine, approve_and_apply};
use crate::output::{CliError, ErrorCode, Success};

/// Plans larger than this are refused instead of read into memory.
const MAX_PLAN_BYTES: u64 = 256 * 1024 * 1024;

pub fn run(ctx: &Ctx, plan_path: &Path, yes: bool) -> Result<Success, CliError> {
    let text = read_plan(plan_path)?;
    let plan = Plan::from_json(&text)?;
    let engine = Engine::discover()?;
    let mut session = engine.session(ctx)?;
    approve_and_apply(ctx, &engine, &mut session, &plan, yes)
        .map_err(|e| e.with_reconciled(session.reconciled()))
}

/// Read at most `MAX_PLAN_BYTES` (works for pipes and process substitution too).
fn read_plan(plan_path: &Path) -> Result<String, CliError> {
    let file = std::fs::File::open(plan_path)
        .map_err(|e| CliError::io("cannot read plan", plan_path, &e))?;
    let mut bytes = Vec::new();
    file.take(MAX_PLAN_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| CliError::io("cannot read plan", plan_path, &e))?;
    if bytes.len() as u64 > MAX_PLAN_BYTES {
        return Err(CliError::new(
            ErrorCode::InvalidPlan,
            format!(
                "plan {} is larger than {} MiB",
                plan_path.display(),
                MAX_PLAN_BYTES / (1024 * 1024)
            ),
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        CliError::new(
            ErrorCode::InvalidPlan,
            format!("plan {} is not valid UTF-8 text", plan_path.display()),
        )
    })
}
