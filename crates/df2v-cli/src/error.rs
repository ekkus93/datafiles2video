//! CLI errors and the mapping to exit codes (SPEC §13.3).

use std::process::ExitCode;

use df2v_core::Error as CoreError;

/// Bad option combination found after parsing (exit code 2).
#[derive(Debug)]
pub struct UsageError(pub String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

/// A feature that is planned but not built yet (exit code 1).
#[derive(Debug)]
pub struct NotImplemented(pub String);

impl std::fmt::Display for NotImplemented {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is not implemented yet (M8)", self.0)
    }
}

impl std::error::Error for NotImplemented {}

/// `simulate` ran, but the file didn't survive some profile (exit code 3).
#[derive(Debug)]
pub struct SimulationFailed(pub String);

impl std::fmt::Display for SimulationFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for SimulationFailed {}

pub const EXIT_GENERAL: u8 = 1;
pub const EXIT_USAGE: u8 = 2;
pub const EXIT_INCOMPLETE: u8 = 3;
pub const EXIT_INTEGRITY: u8 = 4;
pub const EXIT_CANCELLED: u8 = 130;

/// Exit code for `err`, found by looking through its context chain.
pub fn exit_code(err: &anyhow::Error) -> u8 {
    for cause in err.chain() {
        if cause.is::<UsageError>() {
            return EXIT_USAGE;
        }
        if cause.is::<SimulationFailed>() {
            return EXIT_INCOMPLETE;
        }
        if let Some(core) = cause.downcast_ref::<CoreError>() {
            return match core {
                CoreError::Incomplete(_) => EXIT_INCOMPLETE,
                CoreError::IntegrityMismatch { .. } => EXIT_INTEGRITY,
                CoreError::Cancelled => EXIT_CANCELLED,
                _ => EXIT_GENERAL,
            };
        }
    }
    EXIT_GENERAL
}

pub fn is_cancelled(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|c| matches!(c.downcast_ref::<CoreError>(), Some(CoreError::Cancelled)))
}

pub fn to_exit(code: u8) -> ExitCode {
    ExitCode::from(code)
}

/// Shorthand for a usage error.
pub fn usage(msg: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(UsageError(msg.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn codes() {
        let e = anyhow::Error::new(CoreError::Cancelled).context("while decoding");
        assert_eq!(exit_code(&e), 130);
        assert!(is_cancelled(&e));
        let e = anyhow::Error::new(CoreError::IntegrityMismatch {
            expected: "a".into(),
            actual: "b".into(),
        });
        assert_eq!(exit_code(&e), 4);
        let e = Err::<(), _>(CoreError::Incomplete(Box::default()))
            .context("x")
            .unwrap_err();
        assert_eq!(exit_code(&e), 3);
        assert_eq!(exit_code(&usage("bad")), 2);
        assert_eq!(exit_code(&anyhow::anyhow!("other")), 1);
        assert_eq!(
            exit_code(&anyhow::Error::new(NotImplemented("x".into()))),
            1
        );
        assert_eq!(
            exit_code(&anyhow::Error::new(CoreError::ManifestMissing)),
            1
        );
    }
}
