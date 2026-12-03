//! Exact driver-specific version lines. Only the numeric part may leave a probe.
use crate::DriverDescriptor;
use agent_link::probe::{ProbeOperation, ProbeReport};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VersionLine {
    Number {
        prefix: &'static str,
        suffix: &'static str,
    },
    /// OpenCode 1.18.25 prints only the number. 2.4.2 prints `opencode v2.4.2`.
    OpenCode,
    CursorBuild,
}

impl VersionLine {
    fn number(self, line: &str) -> Option<&str> {
        let number = match self {
            Self::Number { prefix, suffix } => line.strip_prefix(prefix)?.strip_suffix(suffix)?,
            Self::OpenCode => line.strip_prefix("opencode v").unwrap_or(line),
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

    fn parse(self, text: &str) -> Option<&str> {
        let mut matches = text.lines().filter_map(|line| self.number(line));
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
        self.parse(report.version_output.as_deref()?)
    }
}

impl DriverDescriptor {
    /// Extract exactly one whole release line from a report produced by
    /// [`probe_profile_guarded`](agent_link::probe::probe_profile_guarded), which preserves
    /// surrounding whitespace and drops incomplete tails. Capped or lossy output is unreadable.
    /// Discard the original output after parsing.
    pub fn cli_version<'a>(&self, report: &'a ProbeReport) -> Option<&'a str> {
        self.version_line?.parse_report(report)
    }
}

#[cfg(test)]
#[test]
fn only_one_complete_driver_version_line_counts() {
    let drivers = crate::DriverRegistry::builtin();
    for (id, line, version) in [
        ("claude", "2.1.332 (Claude Code)", "2.1.332"),
        ("codex", "codex-cli 0.172.0", "0.172.0"),
        ("pi", "1.7.0", "1.7.0"),
        ("opencode", "opencode v2.4.2", "2.4.2"),
        ("opencode", "1.18.25", "1.18.25"),
        ("antigravity", "1.5.20", "1.5.20"),
        ("cursor", "2026.11.13-eacade1", "2026.11.13"),
    ] {
        let format = drivers.get(id).unwrap().version_line.unwrap();
        let startup = format!("other 5.6.7\r\n{line}\r\nlater 9.8.7");
        assert_eq!(format.parse(&startup), Some(version), "{id}");
        for invalid in [
            format!("{line}\n{line}"),
            format!(" {line}"),
            format!("{line} "),
            format!("other {line}"),
        ] {
            assert_eq!(format.parse(&invalid), None);
        }
        assert_eq!(format.parse("other 5.6.7"), None);
    }
    // Each OpenCode format names one release, so one line of each is two releases.
    let opencode = drivers.get("opencode").unwrap().version_line.unwrap();
    assert_eq!(opencode.parse("1.18.25\nopencode v2.4.2"), None);
    assert_eq!(opencode.parse("opencode 2.4.2"), None);
    assert_eq!(opencode.parse("v2.4.2"), None);
}
