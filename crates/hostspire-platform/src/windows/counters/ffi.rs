//! Windows performance counters (PDH): open a query, add counters by their English path,
//! collect, and copy the instance array of a counter into bytes that `super` parses.
#![allow(unsafe_code)]

use std::ffi::c_void;

use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
    PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetFormattedCounterArrayW, PdhGetFormattedCounterValue, PdhOpenQueryW,
};

/// A counter array as the system wrote it: items and the strings they point into.
pub(crate) struct RawArray {
    /// The whole buffer, in the byte order of this machine.
    pub bytes: Vec<u8>,
    /// Address the buffer had when the system wrote it: the pointers inside are relative to it.
    pub base: usize,
    /// Number of items the system reports.
    pub count: usize,
}

/// An open query with its counters, closed exactly once when dropped.
pub(crate) struct Query {
    /// The query handle as an address; zero is never stored.
    query: usize,
    counters: Vec<usize>,
}

impl Query {
    /// Opens a query holding one counter for each English path.
    pub(crate) fn open(paths: &[&str]) -> Result<Query, String> {
        let mut handle: *mut c_void = std::ptr::null_mut();
        // SAFETY: a null data source means the local machine and `handle` is a valid location.
        let status = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &raw mut handle) };
        if status != 0 || handle.is_null() {
            return Err(format!(
                "the performance counter query failed ({status:#x})"
            ));
        }
        // From here on dropping `query` closes the handle, including on an early return.
        let mut query = Query {
            query: handle as usize,
            counters: Vec::new(),
        };
        for path in paths {
            let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            let mut counter: *mut c_void = std::ptr::null_mut();
            // SAFETY: `wide` is NUL-terminated and outlives the call, the query is open and
            // `counter` is a valid location.
            let status = unsafe {
                PdhAddEnglishCounterW(
                    query.query as *mut c_void,
                    wide.as_ptr(),
                    0,
                    &raw mut counter,
                )
            };
            if status != 0 || counter.is_null() {
                return Err(format!(
                    "the performance counter {path} is not available ({status:#x})"
                ));
            }
            query.counters.push(counter as usize);
        }
        Ok(query)
    }

    /// Takes a sample of every counter. Rate counters need two samples before they have a value.
    pub(crate) fn collect(&self) -> Result<(), String> {
        // SAFETY: the query handle is open.
        let status = unsafe { PdhCollectQueryData(self.query as *mut c_void) };
        if status == 0 {
            Ok(())
        } else {
            Err(format!(
                "the performance counters could not be read ({status:#x})"
            ))
        }
    }

    /// The value of a counter whose path names one instance (or none, as `\Memory\...` does),
    /// formatted as a double the way its type demands: a rate is per second and a time is a share
    /// of the interval between the last two samples. Fails when the counter has not been sampled
    /// twice or holds no valid value.
    pub(crate) fn value(&self, counter: usize) -> Result<f64, String> {
        let handle = *self.counters.get(counter).ok_or("no such counter")? as *mut c_void;
        let mut kind = 0u32;
        let mut formatted = PDH_FMT_COUNTERVALUE::default();
        // SAFETY: `handle` is a counter of the open query, and `kind` and `formatted` are valid
        // locations that live through the call.
        let status = unsafe {
            PdhGetFormattedCounterValue(handle, PDH_FMT_DOUBLE, &raw mut kind, &raw mut formatted)
        };
        if status != 0 {
            return Err(format!("the counter could not be formatted ({status:#x})"));
        }
        // The system marks a value it could not work out; only 0 (valid) and 1 (new data) hold one.
        if formatted.CStatus > PDH_CSTATUS_NEW_DATA {
            return Err(format!(
                "the counter holds no valid value ({:#x})",
                formatted.CStatus
            ));
        }
        // SAFETY: the value was asked for as a double, so that member of the union was written.
        Ok(unsafe { formatted.Anonymous.doubleValue })
    }

    /// The instances of one counter, formatted as doubles.
    pub(crate) fn read(&self, counter: usize) -> Result<RawArray, String> {
        let handle = *self.counters.get(counter).ok_or("no such counter")? as *mut c_void;
        let mut size = 0u32;
        let mut count = 0u32;
        // SAFETY: a null buffer with a zero size asks only for the size that is needed.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                handle,
                PDH_FMT_DOUBLE,
                &raw mut size,
                &raw mut count,
                std::ptr::null_mut(),
            )
        };
        if status != PDH_MORE_DATA {
            return Err(format!("the counter has no instances ({status:#x})"));
        }
        // Eight-byte words keep the buffer aligned for the structures the system writes.
        let words = (size as usize).div_ceil(8).max(1);
        let mut buffer = vec![0u64; words];
        let capacity = u32::try_from(words * 8).map_err(|_| "the counter array is too large")?;
        let mut size = capacity;
        // SAFETY: `buffer` is initialised, aligned, writable and `size` is its length in bytes.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                handle,
                PDH_FMT_DOUBLE,
                &raw mut size,
                &raw mut count,
                buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
            )
        };
        if status != 0 {
            return Err(format!("the counter could not be formatted ({status:#x})"));
        }
        let base = buffer.as_ptr() as usize;
        let bytes = buffer.iter().flat_map(|word| word.to_ne_bytes()).collect();
        Ok(RawArray {
            bytes,
            base,
            count: count as usize,
        })
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        // SAFETY: the handle is open and closed only here; closing it releases its counters.
        let _status = unsafe { PdhCloseQuery(self.query as *mut c_void) };
    }
}
