//! The frame rate helper: a copy of the service program that reads the frame rate for it.
//!
//! The vendor library that gives the frame rate leaks handles while it samples, so the service
//! never loads it. While a game is in the foreground the sampler starts this program with
//! [`FRAME_RATE_ARGUMENT`] (see [`hostspire_platform::FpsHelper`]), which reads the frame rate,
//! says it on its standard output and ends when its standard input closes, and the sampler
//! replaces it every ten minutes. The helper takes no lock, opens no database and reads no
//! configuration, so it runs beside the service and never outlives it.

use hostspire_platform::{FpsHelper, run_fps_helper};

use crate::exit::Exit;

/// The only argument that makes the program a frame rate helper. It is internal: nobody types it.
pub const FRAME_RATE_ARGUMENT: &str = "--frame-rate-helper";

/// The helper for a collector of this process: the service program that is installed beside it, or
/// this program when it is the service, with [`FRAME_RATE_ARGUMENT`]. `None` where the frame rate is not
/// read (only Windows has a source for it) or when there is no such program.
#[must_use]
pub fn frame_rate_helper() -> Option<FpsHelper> {
    if !cfg!(windows) {
        return None;
    }
    let program = std::env::current_exe()
        .ok()?
        .with_file_name(format!("hostspired{}", std::env::consts::EXE_SUFFIX));
    program.is_file().then(|| FpsHelper {
        program,
        argument: FRAME_RATE_ARGUMENT.to_owned(),
    })
}

/// Reads the frame rate in this process until its standard input closes, which is what the
/// service does to end it. The helper has no log and no screen to say why it ended, so the reason
/// is only the exit code: the service, which watches the helper, reports its end.
#[must_use]
pub fn run_frame_rate_helper() -> Exit {
    match run_fps_helper() {
        Ok(()) => Exit::Success,
        Err(_) => Exit::Failure,
    }
}
