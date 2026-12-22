//! `dirust usage <DIR>`: what takes space, read-only.
//!
//! Never loads the config: nothing in it changes what is counted, and a
//! broken one must not hide where the space went.

use std::path::Path;

use dirust_core::fsops::RealFs;
use dirust_core::usage::{UsageRequest, measure};

use crate::exit::ExitStatus;
use crate::output::{CliError, Success};
use crate::usage_view::{human_usage, usage_json};

pub fn run(dir: &Path, depth: usize, top: usize) -> Result<Success, CliError> {
    let request = UsageRequest {
        source: dir.to_path_buf(),
        top,
    };
    let usage = measure(&request, &RealFs)?;
    let tree = usage.tree(depth, top);
    Ok(Success {
        data: usage_json(&usage, &tree, depth, top),
        human: human_usage(&usage, &tree),
        exit: ExitStatus::Success,
    })
}
