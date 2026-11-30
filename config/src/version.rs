//! Exact driver-specific version lines. Only the numeric part may leave a probe.
use crate::DriverDescriptor;
use agent_link::probe::{ProbeOperation, ProbeReport};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VersionLine {
    Number {
        prefix: &'static str,
        suffix: &'static str,
    },
    CursorBuild,
}

impl VersionLine {
    fn number(self, line: &str) -> Option<&str> {
        let number = match self {
            Self::Number { prefix, suffix } => line.strip_prefix(prefix)?.strip_suffix(suffix)?,
            Self::CursorBuild => {
                let (date, hash) = line.split_once('-')?;
                if hash.len() != 7
                    || !hash.bytes().all(|b| b.is_ascii_hexdigit())
                    || !date.split('.').map(str::len).eq([4, 2, 2])
                {
                    return None;
                }
                date
            }
        };
        (number.split('.').count() == 3 && crate::accounts::is_version(number)).then_some(number)
    }

    fn parse(self, output: Option<&str>, incomplete: bool) -> Option<&str> {
        let text = output?;
        // A writer may have left its pipe open. A complete line before that point
        // is usable, but an unterminated tail can be just the start of a version.
        let complete = if incomplete {
            &text[..text.rfind('\n')? + 1]
        } else {
            text
        };
        let mut matches = complete.lines().filter_map(|line| self.number(line));
        let number = matches.next()?;
        matches.next().is_none().then_some(number)
    }

    pub(crate) fn parse_report(self, report: &ProbeReport) -> Option<&str> {
        let observation = report
            .observations
            .iter()
            .find(|o| o.operation == ProbeOperation::Version)?;
        if observation.output_lossy || observation.output_truncated {
            return None;
        }
        // The guarded probe has already discarded incomplete tails from *both* streams.
        self.parse(report.version_output.as_deref(), false)
    }
}

impl DriverDescriptor {
    /// Extract exactly one complete release line. Set `incomplete` when capture ended early to
    /// discard an unterminated tail. Pass `None` for capped or lossy captures. Never display or persist the original output.
    pub fn cli_version<'a>(&self, output: Option<&'a str>, incomplete: bool) -> Option<&'a str> {
        self.version_line?.parse(output, incomplete)
    }
}
