//! What every system-specific source of readings implements.

use crate::types::{Observation, Quantity, SourceStatus};

/// Gives the same label to a GPU across all sources, keyed by its PCI bus number.
#[derive(Debug, Default)]
pub(crate) struct GpuLabels {
    buses: Vec<u32>,
}

impl GpuLabels {
    /// The label of the GPU when the machine has exactly one.
    pub(crate) fn only(&self) -> Option<String> {
        (self.buses.len() == 1).then(|| "gpu0".to_owned())
    }

    /// `gpu0`, `gpu1` and so on, in order of first sight.
    pub(crate) fn label(&mut self, bus: u32) -> String {
        let position = match self.buses.iter().position(|known| *known == bus) {
            Some(position) => position,
            None => {
                self.buses.push(bus);
                self.buses.len() - 1
            }
        };
        format!("gpu{position}")
    }
}

/// What a source may need to read.
pub(crate) struct Context<'a> {
    /// Size of the swap or page file, for sources that report a share of it.
    pub swap_total_bytes: u64,
    /// Labels shared by every GPU source.
    pub gpus: &'a mut GpuLabels,
}

/// A source of readings that only one system has.
pub(crate) trait Source: Send {
    /// Reads current values and says whether the source works. A failing source adds nothing
    /// to `out` and explains itself in the returned status.
    fn read(&mut self, context: &mut Context<'_>, out: &mut Vec<Observation>) -> SourceStatus;

    /// Turns on or off a measurement that is costly while it runs. Sources without one ignore it.
    fn set_fps_tracking(&mut self, _on: bool) {}
}

/// The process that has the focus, where the system exposes it.
pub(crate) trait ForegroundSource: Send {
    /// `Ok(None)` when nothing has the focus; `Err` explains why the source does not work.
    fn pid(&mut self) -> Result<Option<u32>, String>;
}

/// A source that is known not to exist on this system, with the reason.
pub(crate) struct Missing {
    name: &'static str,
    provides: &'static [Quantity],
    reason: &'static str,
}

impl Missing {
    pub(crate) fn new(
        name: &'static str,
        provides: &'static [Quantity],
        reason: &'static str,
    ) -> Missing {
        Missing {
            name,
            provides,
            reason,
        }
    }
}

impl Source for Missing {
    fn read(&mut self, _context: &mut Context<'_>, _out: &mut Vec<Observation>) -> SourceStatus {
        SourceStatus::unavailable(self.name, self.provides, self.reason)
    }
}

#[cfg(any(not(windows), test))]
/// A foreground source for systems that do not expose the focused application.
pub(crate) struct NoForeground(pub &'static str);

#[cfg(any(not(windows), test))]
impl ForegroundSource for NoForeground {
    fn pid(&mut self) -> Result<Option<u32>, String> {
        Err(self.0.to_owned())
    }
}
