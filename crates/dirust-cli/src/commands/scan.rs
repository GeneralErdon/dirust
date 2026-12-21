//! `dirust scan <DIR>`: a read-only folder profile.

use std::path::Path;
use std::time::Duration;

use dirust_core::fsops::RealFs;
use dirust_core::profile::{ProfileRequest, profile_folder};

use super::Engine;
use crate::exit::ExitStatus;
use crate::output::{CliError, Success};
use crate::profile_json::{human_profile, profile_json};

pub fn run(
    dir: &Path,
    recursive: bool,
    exclude: &[String],
    no_examples: bool,
) -> Result<Success, CliError> {
    let engine = Engine::discover()?;
    let pins = engine.pins()?;
    let mut globs = engine.config.exclude;
    globs.extend_from_slice(exclude);
    let request = ProfileRequest {
        source: dir.to_path_buf(),
        recursive,
        include_hidden: engine.config.include_hidden,
        exclude: globs,
        min_age: Duration::from_secs(engine.config.min_age_secs),
        protected: engine.protected,
        pins,
    };
    let profile = profile_folder(&request, &RealFs)?;
    Ok(Success {
        data: profile_json(&profile, no_examples),
        human: human_profile(&profile, no_examples),
        exit: ExitStatus::Success,
    })
}
