//! Process exit codes (stable contract, see the README).

use std::process::ExitCode;

/// Exit status of a `dirust` invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    /// Everything succeeded.
    Success = 0,
    /// An error, or the plan stopped.
    Error = 1,
    /// Bad command line.
    Usage = 2,
    /// Approval needed and no way to ask; nothing applied.
    ConfirmationRequired = 3,
    /// Partial success: something was skipped, failed or cancelled.
    Partial = 4,
}

impl From<ExitStatus> for ExitCode {
    fn from(status: ExitStatus) -> ExitCode {
        ExitCode::from(status as u8)
    }
}
