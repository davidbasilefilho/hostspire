//! Which sources work and why the others do not.

use crate::model::Metric;
use hostspire_platform::{Diagnostic, SourceState, SourceStatus};

use crate::collect::metrics::metric_of;
use crate::collect::privacy::Redactor;

/// Whether a source delivers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// It delivers what it provides.
    Working,
    /// It does not; what it provides is absent, and this says why.
    Unavailable {
        /// The reason, without paths, names or addresses of the person or the machine.
        reason: String,
    },
}

/// One source and what it provides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceLine {
    /// The name of the source, such as `gpu.nvidia` or `inventory.smbios`.
    pub name: String,
    /// The metrics it provides, which are absent while it does not work. Empty for a source of
    /// something other than readings (inventory, events, games).
    pub provides: Vec<Metric>,
    /// Whether it works.
    pub availability: Availability,
}

/// Which sources work and why the others do not. A source that fails never stops the others:
/// its readings are absent and its line says why.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceReport {
    lines: Vec<SourceLine>,
}

impl SourceReport {
    /// The report of the sources of one tick.
    #[must_use]
    pub fn from_statuses(statuses: &[SourceStatus], redactor: &Redactor) -> SourceReport {
        let mut report = SourceReport::default();
        for status in statuses {
            let provides = status.provides.iter().map(|q| metric_of(*q)).collect();
            match &status.state {
                SourceState::Working => report.set(SourceLine {
                    name: status.name.to_owned(),
                    provides,
                    availability: Availability::Working,
                }),
                SourceState::Unavailable { reason } => report.set(SourceLine {
                    name: status.name.to_owned(),
                    provides,
                    availability: Availability::Unavailable {
                        reason: redactor.text(reason),
                    },
                }),
            }
        }
        report
    }

    /// Adds the parts of something that could not be read, each as an unavailable source named
    /// `<group>.<source>`.
    pub fn note_diagnostics(
        &mut self,
        group: &str,
        diagnostics: &[Diagnostic],
        redactor: &Redactor,
    ) {
        for diagnostic in diagnostics {
            self.set(SourceLine {
                name: format!("{group}.{}", diagnostic.source),
                provides: Vec::new(),
                availability: Availability::Unavailable {
                    reason: redactor.text(&diagnostic.reason),
                },
            });
        }
    }

    /// Adds a source that does not provide readings and works.
    pub fn note_working(&mut self, name: &str) {
        self.set(SourceLine {
            name: name.to_owned(),
            provides: Vec::new(),
            availability: Availability::Working,
        });
    }

    /// Adds a source that does not provide readings and does not work.
    pub fn note_unavailable(&mut self, name: &str, reason: &str, redactor: &Redactor) {
        self.set(SourceLine {
            name: name.to_owned(),
            provides: Vec::new(),
            availability: Availability::Unavailable {
                reason: redactor.text(reason),
            },
        });
    }

    /// Takes over the lines of `other`; a line replaces the line of the same source.
    pub fn merge(&mut self, other: SourceReport) {
        for line in other.lines {
            self.set(line);
        }
    }

    fn set(&mut self, line: SourceLine) {
        match self.lines.iter_mut().find(|known| known.name == line.name) {
            Some(known) => *known = line,
            None => self.lines.push(line),
        }
    }

    /// Every source, in the order it was first reported.
    #[must_use]
    pub fn lines(&self) -> &[SourceLine] {
        &self.lines
    }

    /// The line of the source called `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SourceLine> {
        self.lines.iter().find(|line| line.name == name)
    }

    /// The sources that do not work, with the reason.
    pub fn problems(&self) -> impl Iterator<Item = (&str, &str)> {
        self.lines
            .iter()
            .filter_map(|line| match &line.availability {
                Availability::Working => None,
                Availability::Unavailable { reason } => Some((line.name.as_str(), reason.as_str())),
            })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use hostspire_platform::Quantity;

    use super::*;

    // Mistake caught: a failing source hidden or replacing a working one, a reason that carries
    // the person's folders, or the metrics a source provides not being listed so that the
    // person cannot tell which readings are missing because of it.
    #[test]
    fn the_report_says_which_sources_fail_and_why_without_naming_the_person() {
        let redactor = Redactor::new(&hostspire_platform::Identity {
            user_names: vec!["alice".to_owned()],
            home_dirs: vec![PathBuf::from("/home/alice")],
            host_names: Vec::new(),
        });
        let statuses = [
            SourceStatus {
                name: "cpu",
                provides: vec![Quantity::CpuUtil],
                state: SourceState::Working,
            },
            SourceStatus {
                name: "gpu.vendor",
                provides: vec![Quantity::GpuTemp, Quantity::GpuPower],
                state: SourceState::Unavailable {
                    reason: "cannot open /home/alice/.cache/driver.so".to_owned(),
                },
            },
        ];
        let mut report = SourceReport::from_statuses(&statuses, &redactor);
        report.note_diagnostics(
            "inventory",
            &[Diagnostic {
                source: "smbios",
                reason: "alice may not read the table".to_owned(),
            }],
            &redactor,
        );
        report.note_working("events.system");

        assert_eq!(report.lines().len(), 4);
        assert_eq!(
            report.get("cpu").map(|line| line.availability.clone()),
            Some(Availability::Working)
        );
        assert_eq!(
            report.get("gpu.vendor").map(|line| line.provides.clone()),
            Some(vec![Metric::GpuTemp, Metric::GpuPower])
        );
        let problems: Vec<(&str, &str)> = report.problems().collect();
        assert_eq!(problems.len(), 2);
        for (_, reason) in problems {
            assert!(!reason.contains("alice"), "{reason}");
        }

        // A later report of the same source replaces the earlier line.
        let mut later = SourceReport::default();
        later.note_working("gpu.vendor");
        report.merge(later);
        assert_eq!(report.lines().len(), 4);
        assert_eq!(report.problems().count(), 1);
    }
}
