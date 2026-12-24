//! AMD GPU temperature, hot spot, power, voltage, clocks, memory use and fan through the AMD
//! display library.
//!
//! Everything the library returns is untrusted: this module checks the table it gets, ignores
//! sensors the driver marks unsupported and rejects values outside what hardware can report.

mod ffi;

use ffi::Adl;

use crate::source::{Context, Source};
use crate::types::{Observation, Quantity, SourceStatus};

/// Size in bytes of one `AdapterInfo` entry of the Windows library, which holds fixed-size
/// strings; the table is `ADAPTER_INFO_SIZE` times the number of adapters.
pub(crate) const ADAPTER_INFO_SIZE: usize = 1572;
/// Number of sensor slots in a power-management log answer.
pub(crate) const MAX_SENSORS: usize = 256;

/// The vendor id of AMD as the library reports it: 1002 in decimal, not the PCI value 0x1002.
const AMD_VENDOR_ID: i32 = 1002;
const NAME: &str = "amd.adl";
const PROVIDES: &[Quantity] = &[
    Quantity::GpuTemp,
    Quantity::GpuHotspotTemp,
    Quantity::GpuMemTemp,
    Quantity::GpuPower,
    Quantity::GpuVoltage,
    Quantity::GpuClock,
    Quantity::GpuMemClock,
    Quantity::GpuMemUtil,
    Quantity::GpuFan,
];

// Sensor numbers of `ADL_PMLOG_SENSORS` in the vendor's `adl_defines.h`.
const SENSOR_CLK_GFXCLK: usize = 1;
const SENSOR_CLK_MEMCLK: usize = 2;
const SENSOR_TEMPERATURE_EDGE: usize = 8;
const SENSOR_TEMPERATURE_MEM: usize = 9;
const SENSOR_FAN_RPM: usize = 14;
const SENSOR_ACTIVITY_MEM: usize = 20;
const SENSOR_GFX_VOLTAGE: usize = 21;
const SENSOR_ASIC_POWER: usize = 23;
const SENSOR_TEMPERATURE_HOTSPOT: usize = 27;
const SENSOR_BOARD_POWER: usize = 73;

/// One physical AMD GPU found in the adapter table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Adapter {
    /// Index to pass to the library.
    pub index: i32,
    /// PCI bus of the GPU, which ties it to the other sources.
    pub bus: u32,
}

/// What the driver reports for one GPU; each field is absent when it is unsupported.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct PmReadings {
    /// Edge temperature in degrees Celsius.
    pub temperature: Option<f64>,
    /// Hot spot temperature in degrees Celsius.
    pub hotspot: Option<f64>,
    /// Memory temperature in degrees Celsius.
    pub memory_temperature: Option<f64>,
    /// Power in watts.
    pub power: Option<f64>,
    /// Voltage of the graphics core in volts.
    pub voltage: Option<f64>,
    /// Use of the memory controller in percent.
    pub memory_use: Option<f64>,
    /// Graphics clock in megahertz.
    pub clock: Option<f64>,
    /// Memory clock in megahertz.
    pub memory_clock: Option<f64>,
    /// Fan speed in revolutions per minute.
    pub fan: Option<f64>,
}

fn read_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    let field = bytes.get(offset..offset.checked_add(4)?)?;
    Some(i32::from_le_bytes(field.try_into().ok()?))
}

/// Picks the AMD GPUs out of the adapter table. One GPU appears once per output it drives, so
/// entries are merged by PCI bus. A short or damaged table yields fewer adapters, never a panic.
pub(crate) fn parse_adapters(table: &[u8]) -> Vec<Adapter> {
    let mut found: Vec<Adapter> = Vec::new();
    for entry in table.as_chunks::<ADAPTER_INFO_SIZE>().0 {
        let (Some(index), Some(bus), Some(vendor), Some(present)) = (
            read_i32(entry, 4),
            read_i32(entry, 264),
            read_i32(entry, 276),
            read_i32(entry, 792),
        ) else {
            continue;
        };
        let (Ok(bus), true, true, true) = (
            u32::try_from(bus),
            index >= 0,
            vendor == AMD_VENDOR_ID || vendor == 0x1002,
            present != 0,
        ) else {
            continue;
        };
        if found.iter().all(|adapter| adapter.bus != bus) {
            found.push(Adapter { index, bus });
        }
    }
    found
}

/// The value of a sensor the driver marks as supported.
fn supported(sensors: &[[i32; 2]], id: usize) -> Option<i32> {
    let [flag, value] = *sensors.get(id)?;
    (flag != 0).then_some(value)
}

fn within(value: Option<i32>, min: i32, max: i32) -> Option<f64> {
    value
        .filter(|value| (min..=max).contains(value))
        .map(f64::from)
}

/// Turns the raw sensor table into readings. Values outside what hardware can report are
/// dropped rather than clamped, so a garbled answer produces no reading.
pub(crate) fn interpret(sensors: &[[i32; 2]]) -> PmReadings {
    let power =
        supported(sensors, SENSOR_ASIC_POWER).or_else(|| supported(sensors, SENSOR_BOARD_POWER));
    PmReadings {
        temperature: within(supported(sensors, SENSOR_TEMPERATURE_EDGE), 0, 150),
        hotspot: within(supported(sensors, SENSOR_TEMPERATURE_HOTSPOT), 0, 150),
        memory_temperature: within(supported(sensors, SENSOR_TEMPERATURE_MEM), 0, 150),
        power: within(power, 0, 2_000),
        // The library gives millivolts. A core that is switched off is at zero.
        voltage: within(supported(sensors, SENSOR_GFX_VOLTAGE), 0, 3_000).map(|mv| mv / 1000.0),
        memory_use: within(supported(sensors, SENSOR_ACTIVITY_MEM), 0, 100),
        clock: within(supported(sensors, SENSOR_CLK_GFXCLK), 0, 10_000),
        memory_clock: within(supported(sensors, SENSOR_CLK_MEMCLK), 0, 20_000),
        fan: within(supported(sensors, SENSOR_FAN_RPM), 0, 30_000),
    }
}

/// The AMD driver library as a source of readings.
pub(crate) struct AmdSource {
    state: Result<(Adl, Vec<Adapter>), String>,
}

impl AmdSource {
    /// Opens the library; a machine without it gets a source that says why.
    pub(crate) fn new() -> AmdSource {
        let state = Adl::open().and_then(|adl| {
            let adapters = parse_adapters(&adl.adapters()?);
            if adapters.is_empty() {
                Err("the AMD driver library lists no AMD GPU".to_owned())
            } else {
                Ok((adl, adapters))
            }
        });
        AmdSource { state }
    }
}

impl Source for AmdSource {
    fn read(&mut self, context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let (adl, adapters) = match &self.state {
            Ok(open) => open,
            Err(reason) => return SourceStatus::unavailable(NAME, PROVIDES, reason.clone()),
        };
        let mut failure = None;
        for adapter in adapters {
            let label = Some(context.gpus.label(adapter.bus));
            match adl.sensors(adapter.index) {
                Ok(sensors) => {
                    let readings = interpret(&sensors);
                    for (quantity, value) in [
                        (Quantity::GpuTemp, readings.temperature),
                        (Quantity::GpuHotspotTemp, readings.hotspot),
                        (Quantity::GpuMemTemp, readings.memory_temperature),
                        (Quantity::GpuPower, readings.power),
                        (Quantity::GpuVoltage, readings.voltage),
                        (Quantity::GpuMemUtil, readings.memory_use),
                        (Quantity::GpuClock, readings.clock),
                        (Quantity::GpuMemClock, readings.memory_clock),
                        (Quantity::GpuFan, readings.fan),
                    ] {
                        out.extend(
                            value
                                .and_then(|value| Observation::new(quantity, label.clone(), value)),
                        );
                    }
                }
                Err(reason) => failure = Some(reason),
            }
        }
        match failure {
            Some(reason) => SourceStatus::unavailable(NAME, PROVIDES, reason),
            None => SourceStatus::working(NAME, PROVIDES),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn entry(index: i32, bus: i32, vendor: i32, present: i32) -> Vec<u8> {
        let mut bytes = vec![0u8; ADAPTER_INFO_SIZE];
        for (offset, value) in [(4, index), (264, bus), (276, vendor), (792, present)] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn one_gpu_listed_once_per_output_is_one_adapter_and_other_vendors_are_ignored() {
        let mut table = entry(0, 10, 1002, 1);
        table.extend(entry(1, 10, 1002, 1)); // second output of the same GPU
        table.extend(entry(2, 3, 4318, 1)); // NVIDIA
        table.extend(entry(3, 7, 1002, 0)); // AMD but not present
        table.extend(entry(-1, 9, 1002, 1)); // invalid index
        assert_eq!(parse_adapters(&table), vec![Adapter { index: 0, bus: 10 }]);
    }

    #[test]
    fn readings_come_from_supported_sensors_in_range_with_board_power_as_fallback() {
        let mut sensors = vec![[0, 0]; MAX_SENSORS];
        sensors[SENSOR_TEMPERATURE_EDGE] = [1, 39];
        sensors[SENSOR_TEMPERATURE_HOTSPOT] = [1, 9000]; // garbled
        sensors[SENSOR_TEMPERATURE_MEM] = [0, 41]; // marked unsupported
        sensors[SENSOR_BOARD_POWER] = [1, 25];
        sensors[SENSOR_CLK_GFXCLK] = [1, 178];
        sensors[SENSOR_GFX_VOLTAGE] = [1, 1100];
        let readings = interpret(&sensors);
        assert_eq!(readings.temperature, Some(39.0));
        assert_eq!(readings.hotspot, None);
        assert_eq!(readings.memory_temperature, None);
        assert_eq!(readings.power, Some(25.0));
        assert_eq!(readings.clock, Some(178.0));
        assert_eq!(readings.voltage, Some(1.1), "in volts, not millivolts");
        assert_eq!(readings.fan, None);
    }

    proptest! {
        #[test]
        #[cfg_attr(miri, ignore)]
        fn a_damaged_table_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..6000)) {
            let adapters = parse_adapters(&bytes);
            prop_assert!(adapters.len() <= bytes.len() / ADAPTER_INFO_SIZE);
        }

        #[test]
        #[cfg_attr(miri, ignore)]
        fn garbled_sensors_never_yield_an_impossible_reading(raw in proptest::collection::vec(any::<[i32; 2]>(), 0..300)) {
            let r = interpret(&raw);
            for (value, max) in [(r.temperature, 150.0), (r.hotspot, 150.0), (r.memory_temperature, 150.0), (r.power, 2000.0), (r.voltage, 3.0), (r.memory_use, 100.0), (r.clock, 10_000.0), (r.memory_clock, 20_000.0), (r.fan, 30_000.0)] {
                if let Some(value) = value {
                    prop_assert!((0.0..=max).contains(&value));
                }
            }
        }
    }
}
