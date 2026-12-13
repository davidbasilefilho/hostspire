//! What every system-specific source of readings implements.

use crate::types::{Observation, Quantity, SourceStatus};

/// Gives the same label to a GPU across all sources, keyed by its PCI bus number.
#[derive(Debug, Default)]
pub(crate) struct GpuLabels {
    buses: Vec<u32>,
}

impl GpuLabels {
    /// The label of the GPU when the machine has exactly one, for sources that cannot tell GPUs
    /// apart. Only the Windows sources do that.
    #[cfg(any(windows, test))]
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

/// What the sources share, kept from one reading to the next.
#[derive(Default)]
pub(crate) struct Context {
    /// Size of the page file. The counter that Windows offers is a share of it.
    #[cfg(windows)]
    pub swap_total_bytes: u64,
    /// Labels shared by every GPU source.
    pub gpus: GpuLabels,
    /// Whether the slow interval has passed, so that a source that starts a program to read
    /// something that changes slowly (the charge of a battery) reads it now and not on every
    /// tick. A source that has not read yet reads whatever this says.
    pub slow_due: bool,
}

/// A source of readings that only one system has.
pub(crate) trait Source: Send {
    /// Reads current values and says whether the source works. A failing source adds nothing
    /// to `out` and explains itself in the returned status.
    fn read(&mut self, context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus;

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
    fn read(&mut self, _context: &mut Context, _out: &mut Vec<Observation>) -> SourceStatus {
        SourceStatus::unavailable(self.name, self.provides, self.reason)
    }
}

/// A foreground source for systems that do not expose the focused application.
#[cfg(any(target_os = "linux", test))]
pub(crate) struct NoForeground(pub &'static str);

#[cfg(any(target_os = "linux", test))]
impl ForegroundSource for NoForeground {
    fn pid(&mut self) -> Result<Option<u32>, String> {
        Err(self.0.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: two sources naming one GPU differently (their readings would be split in
    // two series), or a source that cannot tell GPUs apart labelling a reading on a machine that
    // has more than one.
    #[test]
    fn a_gpu_keeps_its_label_across_sources_and_unlabelled_sources_wait_for_one_gpu() {
        let mut labels = GpuLabels::default();
        assert_eq!(labels.only(), None, "no GPU has been seen yet");
        assert_eq!(labels.label(7), "gpu0");
        assert_eq!(labels.only().as_deref(), Some("gpu0"));
        assert_eq!(labels.label(7), "gpu0", "the same bus is the same GPU");
        assert_eq!(labels.label(9), "gpu1");
        assert_eq!(
            labels.only(),
            None,
            "two GPUs: a source that cannot tell them apart says nothing"
        );
    }
}
