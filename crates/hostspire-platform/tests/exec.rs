//! A process that executes another program is that program from then on.
//!
//! Only Linux and macOS list processes through `sysinfo`; Windows reads the image path of each
//! process on every tick in its own code.

#![cfg(not(windows))]

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use hostspire_platform::{Sampler, SamplerConfig};

/// The name the sampler gives the process `pid`, or `None` when it is not listed.
fn name_of(sampler: &mut Sampler, pid: u32) -> Option<String> {
    sampler
        .tick()
        .processes
        .into_iter()
        .find(|process| process.pid == pid)
        .map(|process| process.name)
}

// Mistake caught: the executable of a process read once and kept, so that a process seen between
// `fork` and `exec` (launchd's `xpcproxy`, a shell that starts a program) keeps the program of its
// parent for as long as it lives.
#[test]
#[cfg_attr(miri, ignore)]
fn a_process_that_executes_another_program_is_that_program_from_then_on() {
    // The shell waits for a line and then replaces itself with `sleep`.
    let mut child = Command::new("/bin/sh")
        .args(["-c", "read line; exec sleep 60"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("a shell");
    let pid = child.id();
    let mut sampler = Sampler::new(SamplerConfig::default());
    let before = name_of(&mut sampler, pid).expect("the shell is listed");

    let mut input = child.stdin.take().expect("the input of the shell");
    input.write_all(b"go\n").expect("the line is written");
    drop(input);

    let started = Instant::now();
    let after = loop {
        std::thread::sleep(Duration::from_millis(200));
        let name = name_of(&mut sampler, pid);
        if name.as_ref().is_some_and(|name| *name != before)
            || started.elapsed() > Duration::from_secs(20)
        {
            break name;
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        after.as_ref().is_some_and(|after| *after != before),
        "the process is still {before} after it executed another program: {after:?}"
    );
}
