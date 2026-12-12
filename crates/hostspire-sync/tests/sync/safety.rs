//! What must never reach an error, a log, a file or the data repository.

use std::fs;
use std::path::Path;

use super::common::{Capture, Machine, NOW, TempDir, World, slash, walk};
use super::model::Uuid;
use super::sync::{Config, Selection, SyncError, Synchroniser};

#[test]
#[cfg_attr(miri, ignore)]
fn credentials_never_reach_errors_logs_or_stored_state() {
    // Catches a password typed in the address, or put there by an insteadOf rewrite, showing up in
    // an error, a log line or a file of the synchronisation folder.
    let secret = "s3cretToken";
    let world = World::new(
        "credentials",
        &format!(
            "[url \"https://alice:{secret}@example.org/\"]\n\tinsteadOf = https://example.org/\n"
        ),
    );
    let capture = Capture::default();
    let folder = TempDir::new("credentials");
    let mut errors = Vec::new();

    tracing::subscriber::with_default(capture.clone(), || {
        let typed = Config::new(
            folder.path().join("typed"),
            format!("https://alice:{secret}@example.org/data.git"),
        )
        .test_transport(world.env.clone());
        errors.push(Synchroniser::open(typed).unwrap_err());

        let rewritten = Config::new(
            folder.path().join("rewritten"),
            "https://example.org/data.git",
        )
        .test_transport(world.env.clone());
        let sync = Synchroniser::open(rewritten).unwrap();
        errors.push(sync.setup(NOW).unwrap_err());
    });

    assert_eq!(errors.len(), 2);
    for error in &errors {
        assert!(matches!(error, SyncError::InvalidRemote(_)), "{error:?}");
        let shown = format!("{error} {error:?} {:?}", error.detail());
        assert!(!shown.contains(secret), "{shown}");
    }
    assert!(!capture.text().contains(secret));
    for file in walk(folder.path()) {
        let bytes = fs::read(folder.path().join(&file)).unwrap();
        assert!(
            !String::from_utf8_lossy(&bytes).contains(secret),
            "found in {file}"
        );
    }
}

/// Hooks that leave a trace of their name and repository when git runs them, and the configuration
/// that makes git look for hooks there.
fn tracing_hooks(dir: &Path, trace: &Path) -> String {
    fs::create_dir_all(dir).unwrap();
    for name in [
        "pre-push",
        "reference-transaction",
        "post-update",
        "pre-receive",
    ] {
        let hook = dir.join(name);
        fs::write(
            &hook,
            format!(
                "#!/bin/sh\necho \"{name} in $GIT_DIR\" >> \"{}\"\n",
                slash(trace)
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    format!("[core]\n\thooksPath = {}\n", slash(dir))
}

#[test]
#[cfg_attr(miri, ignore)]
fn hooks_stay_off_the_commits_are_neutral_and_addresses_stay_out_of_logs() {
    // Catches a hook of the person running during synchronisation, a personal name or email in the
    // data repository, and the address of the repository written to a log.
    let scratch = TempDir::new("hooks");
    let trace = scratch.path().join("hook-ran");
    let world = World::new("hooks", "");
    let remote = world.bare_remote("data");
    let control = world.bare_remote("control");
    let url = world.url(&remote);

    // From here on the person's git configuration makes every git look for hooks. The remote stands
    // for a host, which does what it likes; only the calls of hostspire are on trial, so the remote
    // gets a folder without hooks of its own. A control shows that the hooks would run.
    world.append_config(&tracing_hooks(&scratch.path().join("hooks"), &trace));
    let no_hooks = scratch.path().join("no-hooks");
    fs::create_dir_all(&no_hooks).unwrap();
    world.git(
        &remote,
        &["config", "core.hooksPath", slash(&no_hooks).as_str()],
    );
    world.git(&control, &["hook", "run", "pre-push"]);
    assert!(
        trace.exists(),
        "the hooks of the fixture do not run, so the test would prove nothing"
    );
    fs::remove_file(&trace).unwrap();
    let capture = Capture::default();

    let mut machine = Machine::new(&world, &url, "hooks", &[(0, 0)]);
    let reader = Machine::reader(&world, &url, "hooks-reader", 1024 * 1024);
    tracing::subscriber::with_default(capture.clone(), || {
        machine.setup().unwrap();
        machine.publish().unwrap();
        reader.sync.machines().unwrap();
        reader
            .sync
            .pull(&Selection::AllBut(Uuid::new_v4()))
            .unwrap();
    });

    let ran = fs::read_to_string(&trace).unwrap_or_default();
    assert!(ran.is_empty(), "a hook of the person ran: {ran}");
    for revision in [
        "refs/heads/main".to_owned(),
        format!("refs/heads/{}", machine.branch()),
    ] {
        let authors = world.git(
            &remote,
            &["log", "--format=%an <%ae> %cn <%ce>", revision.as_str()],
        );
        assert!(!authors.is_empty());
        for line in authors.lines() {
            assert_eq!(
                line,
                "hostspire <hostspire@localhost> hostspire <hostspire@localhost>"
            );
        }
    }
    let logs = capture.text();
    assert!(
        !logs.contains(&slash(&remote)) && !logs.contains("file://"),
        "{logs}"
    );
}
