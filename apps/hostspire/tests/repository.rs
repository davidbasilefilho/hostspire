//! Repository checks: the rules that keep `main` releasable and that no compiler, linter or hook
//! already enforces. Each test names the mistake it exists to catch. They read files and run the
//! scripts under `.github/scripts`, so they need `bash` and `git`, and CI runs them on Linux alone
//! (`mise run test -- --skip repository::` elsewhere). Workflow syntax, permissions and action pins
//! belong to jactionlint, which runs in CI and in the git hooks.

#[cfg(test)]
mod repository {
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    // ----- helpers ---------------------------------------------------------------------------

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("apps/hostspire sits two levels below the repository root")
            .to_path_buf()
    }

    fn read(relative: &str) -> String {
        let path = root().join(relative);
        fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }

    /// Forward slashes work for bash and git on every system, and a native path may not.
    fn posix(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    /// Git's bash on Windows, never the WSL launcher in System32 that `bash` may resolve to.
    fn bash() -> PathBuf {
        if cfg!(windows) {
            for variable in [
                "ProgramFiles",
                "ProgramW6432",
                "ProgramFiles(x86)",
                "LocalAppData",
            ] {
                let Some(base) = std::env::var_os(variable) else {
                    continue;
                };
                for relative in ["Git/bin/bash.exe", "Programs/Git/bin/bash.exe"] {
                    let candidate = Path::new(&base).join(relative);
                    if candidate.is_file() {
                        return candidate;
                    }
                }
            }
        }
        PathBuf::from("bash")
    }

    struct Output {
        code: i32,
        out: String,
        err: String,
    }

    fn finish(mut command: Command, stdin: &str) -> Output {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("bash and git are installed");
        child
            .stdin
            .take()
            .expect("stdin is piped")
            .write_all(stdin.as_bytes())
            .expect("the script reads its input");
        let output = child.wait_with_output().expect("the script ends");
        Output {
            code: output.status.code().unwrap_or(-1),
            out: String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
            err: String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
        }
    }

    fn script_in(
        dir: &Path,
        name: &str,
        args: &[&str],
        stdin: &str,
        env: &[(&str, &str)],
    ) -> Output {
        let mut command = Command::new(bash());
        command
            .arg(posix(&root().join(".github/scripts").join(name)))
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for (key, value) in env {
            command.env(key, value);
        }
        finish(command, stdin)
    }

    fn script(name: &str, args: &[&str], stdin: &str) -> Output {
        script_in(&root(), name, args, stdin, &[])
    }

    /// A scratch directory that is removed when the test ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let path =
                std::env::temp_dir().join(format!("hostspire-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("the temporary directory is writable");
            Scratch(path)
        }

        fn write(&self, name: &str, content: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().expect("a file has a parent")).expect("writable");
            fs::write(&path, content).expect("writable");
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A directory that holds a fake `gh`, which answers `gh api` from files named after the
    /// endpoint and records `gh issue` calls. A missing answer is a failed call.
    fn fake_gh(scratch: &Scratch) -> PathBuf {
        let dir = scratch.0.join("fake-gh");
        fs::create_dir_all(dir.join("answers")).expect("writable");
        fs::write(
            dir.join("gh"),
            r#"#!/usr/bin/env bash
case $1 in
  api)
    key=$(printf '%s' "${2#repos/*/*/}" | tr '/?&=.' '_____')
    [ -f "$FAKE_GH/answers/$key" ] || exit 1
    cat "$FAKE_GH/answers/$key"
    ;;
  issue)
    [ "$2" = list ] || printf '%s\n' "$*" >>"$FAKE_GH/issues"
    ;;
esac
"#,
        )
        .expect("writable");
        // A command that PATH finds needs the executable bit; the real gh would answer instead.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(dir.join("gh"), fs::Permissions::from_mode(0o755))
                .expect("writable");
        }
        dir
    }

    fn answer(gh: &Path, endpoint: &str, content: &str) {
        let key: String = endpoint
            .strip_prefix("repos/o/r/")
            .expect("endpoints of the test repository")
            .chars()
            .map(|c| if "/?&=.".contains(c) { '_' } else { c })
            .collect();
        fs::write(gh.join("answers").join(key), content).expect("writable");
    }

    fn with_gh(gh: &Path) -> [(&'static str, String); 3] {
        let path = std::env::join_paths(std::iter::once(gh.to_path_buf()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .expect("a PATH that can be joined");
        [
            ("PATH", path.to_string_lossy().into_owned()),
            ("FAKE_GH", posix(gh)),
            ("GITHUB_REPOSITORY", "o/r".to_string()),
        ]
    }

    // ----- minimal TOML reading: the manifests of this repository are plain ----------------------

    /// Section name -> `key = value` lines, with comments removed.
    fn toml_sections(text: &str) -> BTreeMap<String, Vec<(String, String)>> {
        let mut sections: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        let mut current = String::new();
        for line in text.lines() {
            let line = line.split(" #").next().unwrap_or("").trim();
            if let Some(header) = line.strip_prefix('[') {
                current = header.trim_end_matches(']').trim_matches('[').to_string();
                sections.entry(current.clone()).or_default();
            } else if let Some((key, value)) = line.split_once('=') {
                sections
                    .entry(current.clone())
                    .or_default()
                    .push((key.trim().to_string(), value.trim().to_string()));
            }
        }
        sections
    }

    fn unquote(value: &str) -> &str {
        value.trim().trim_matches('"')
    }

    fn lookup<'a>(
        sections: &'a BTreeMap<String, Vec<(String, String)>>,
        section: &str,
        key: &str,
    ) -> Option<&'a str> {
        sections
            .get(section)?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// The string inside `key = "..."` of an inline table such as `{ version = "1", path = "x" }`.
    fn inline_value(table: &str, key: &str) -> Option<String> {
        let rest = table.split(&format!("{key} = \"")).nth(1)?;
        Some(rest.split('"').next()?.to_string())
    }

    struct Package {
        name: String,
        manifest: BTreeMap<String, Vec<(String, String)>>,
    }

    /// The workspace members: every directory of `apps/*` and `crates/*` that holds a manifest.
    fn packages() -> Vec<Package> {
        let mut found = Vec::new();
        for group in ["apps", "crates"] {
            let Ok(entries) = fs::read_dir(root().join(group)) else {
                continue;
            };
            for entry in entries.flatten() {
                let manifest = entry.path().join("Cargo.toml");
                let Ok(text) = fs::read_to_string(&manifest) else {
                    continue;
                };
                let manifest = toml_sections(&text);
                let name = unquote(lookup(&manifest, "package", "name").unwrap_or("")).to_string();
                found.push(Package { name, manifest });
            }
        }
        found.sort_by(|a, b| a.name.cmp(&b.name));
        found
    }

    /// Where a lint may be switched off: a predicate on the file.
    type Allowed<'a> = &'a dyn Fn(&Path) -> bool;

    // ----- the tests ---------------------------------------------------------------------------

    /// Catches: a release whose version does not rise (a tag that already exists on another
    /// commit, a development number compared as text so that dev.10 sorts below dev.9, a rerun that
    /// fails or tags twice, a pre-release below the release it leads up to, which cargo never
    /// selects), a plain version released as a pre-release or the reverse, and a manifest that
    /// holds a development number or a version that is not higher than main's.
    #[test]
    fn version_rules_decide_what_may_be_released() {
        let scratch = Scratch::new("versions");
        let manifest = |version: &str| {
            posix(&scratch.write(
                &format!("{}.toml", version.replace('.', "_")),
                &format!("[workspace.package]\nversion = \"{version}\"\n"),
            ))
        };
        let commit = format!("{:040x}", 1);
        let other = format!("{:040x}", 2);
        let plan = |channel: &str, version: &str, tags: &str| {
            let tag_file = posix(&scratch.write("tags", tags));
            script(
                "version.sh",
                &["release", channel, version, &tag_file, &commit],
                "",
            )
        };

        let numeric = plan(
            "dev",
            "0.2.0-dev.10",
            &format!("hostspire-0.2.0-dev.9 {other}\n"),
        );
        assert_eq!(numeric.code, 0, "{}", numeric.err);
        assert!(
            numeric.out.contains("tag=hostspire-0.2.0-dev.10")
                && numeric.out.contains("prerelease=true")
        );

        let lower = plan(
            "dev",
            "0.2.0-dev.9",
            &format!("hostspire-0.2.0-dev.10 {other}\n"),
        );
        assert_ne!(lower.code, 0, "a lower development number must fail");

        let clash = plan("stable", "0.2.0", &format!("hostspire-0.2.0 {other}\n"));
        assert_ne!(
            clash.code, 0,
            "a version that exists on another commit is never replaced"
        );

        let rerun = plan(
            "stable",
            "0.2.0",
            &format!("hostspire-0.2.0 {commit}\nhostspire-0.3.0 {other}\n"),
        );
        assert_eq!(rerun.code, 0, "{}", rerun.err);
        assert!(
            rerun.out.contains("tag_exists=true"),
            "a rerun reuses its tag"
        );

        let below_release = plan("dev", "0.2.0-dev.5", &format!("hostspire-0.2.0 {other}\n"));
        assert_ne!(
            below_release.code, 0,
            "dev must be above the latest release of main"
        );
        assert_ne!(
            plan("dev", "0.2.0", "").code,
            0,
            "a plain version is not a pre-release"
        );
        assert_ne!(
            plan("stable", "0.2.0-dev.1", "").code,
            0,
            "main releases no pre-release"
        );

        let newer = |head: &str, main: &str| {
            script(
                "version.sh",
                &["newer", &manifest(head), &manifest(main)],
                "",
            )
            .code
        };
        assert_eq!(newer("0.2.0", "0.1.9"), 0);
        assert_ne!(
            newer("0.1.9", "0.1.9"),
            0,
            "an unchanged version must reach neither dev nor main"
        );
        assert_ne!(
            newer("0.3.0-dev.1", "0.2.0"),
            0,
            "the manifest holds the next release, never a development number"
        );
        let first = script(
            "version.sh",
            &[
                "newer",
                &manifest("0.1.0"),
                &posix(&scratch.0.join("absent.toml")),
            ],
            "",
        );
        assert_eq!(first.code, 0, "{}", first.err);
    }

    /// Catches: a feature branch merged straight into main, a pull request into dev from main, and
    /// a title that is not a Conventional Commit, which becomes the squash commit and the release
    /// notes.
    #[test]
    fn pull_requests_follow_the_branch_model_and_title_convention() {
        let model = |base: &str, head: &str| script("branch-model.sh", &[base, head], "").code;
        assert_eq!(model("main", "dev"), 0);
        assert_eq!(model("dev", "release/0.1.0/feat/telemetry"), 0);
        assert_ne!(model("main", "release/0.1.0/feat/telemetry"), 0);
        assert_ne!(model("dev", "main"), 0);

        let title = |text: &str| script("conventional.sh", &[], &format!("{text}\n")).code;
        assert_eq!(title("feat(sync): merge histories without conflicts"), 0);
        assert_eq!(title("fix!: drop the old format"), 0);
        assert_ne!(title("Update the readme"), 0);
        assert_ne!(title("feat: "), 0);
    }

    /// Catches: a code change that is classified as documentation and so skips the builds, the
    /// tests and the version rule, a change to the platform package that skips Miri and
    /// AddressSanitizer, a change of the dependencies that leaves the build cache of dev stale, and
    /// a list of files that cannot be read being taken for documentation.
    #[test]
    fn changes_are_classified_for_validation() {
        let classify = |paths: &str| script("changes.sh", &[], paths).out;
        assert_eq!(
            classify("docs/usage.md\nAGENTS.md\n"),
            "code=false\nplatform=false\ndependencies=false\n"
        );
        assert_eq!(
            classify("docs/usage.md\nREADME.md\n"),
            "code=true\nplatform=true\ndependencies=false\n"
        );
        assert_eq!(
            classify("apps/hostspire/src/lib.rs\n"),
            "code=true\nplatform=false\ndependencies=false\n"
        );
        assert_eq!(
            classify("crates/hostspire-platform/src/lib.rs\n"),
            "code=true\nplatform=true\ndependencies=false\n"
        );
        assert_eq!(
            classify("apps/hostspire/Cargo.toml\n"),
            "code=true\nplatform=false\ndependencies=true\n"
        );
        assert_eq!(
            classify("docs/usage.md\nmise.lock\n"),
            "code=true\nplatform=true\ndependencies=true\n"
        );
        assert_eq!(
            classify(""),
            "code=true\nplatform=true\ndependencies=true\n",
            "unknown paths validate everything"
        );

        let scratch = Scratch::new("changes");
        let gh = fake_gh(&scratch);
        let env = with_gh(&gh);
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let pull_request =
            || script_in(&root(), "changes.sh", &["pull-request", "7"], "", &env).out;
        assert_eq!(
            pull_request(),
            "code=true\nplatform=true\ndependencies=true\n",
            "files that cannot be read validate everything"
        );
        answer(&gh, "repos/o/r/pulls/7/files", "docs/usage.md\n");
        assert_eq!(
            pull_request(),
            "code=false\nplatform=false\ndependencies=false\n"
        );
    }

    /// Catches: skipping validation on a push without proof, which would release a tree that never
    /// passed: proof from another repository or workflow, proof for a different tree, and a GitHub
    /// that cannot be read must all mean validating, and a merge of main back into dev, or a push
    /// of documentation only, must mean nothing to do. The build cache of dev must be refreshed
    /// when the dependencies changed, and only then (or when the files cannot be read).
    #[test]
    fn a_push_is_validated_unless_the_tree_has_proof() {
        let scratch = Scratch::new("validated");
        let gh = fake_gh(&scratch);
        let env = with_gh(&gh);
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let sha = |n: u32| format!("{n:040x}");
        let (pushed, parent, head, before) = (sha(1), sha(2), sha(3), sha(9));

        let lookup = |before: &str| {
            let mut args = vec![pushed.as_str()];
            if !before.is_empty() {
                args.push(before);
            }
            script_in(&root(), "validated.sh", &args, "", &env)
        };
        let describe = |commit: &str, tree: &str, parents: &str| {
            answer(
                &gh,
                &format!("repos/o/r/commits/{commit}"),
                &format!("{tree} {parents}\n"),
            );
        };
        let prove = |owner: &str, path: &str, step: &str| {
            answer(
                &gh,
                &format!("repos/o/r/commits/{pushed}/pulls?per_page=100"),
                &format!("{head} o/r\n"),
            );
            describe(&head, "tree-a", &parent);
            answer(
                &gh,
                &format!("repos/o/r/actions/runs?head_sha={head}&per_page=100"),
                &format!("7\t{path}\t{owner}\n"),
            );
            answer(&gh, "repos/o/r/actions/runs/7/jobs?per_page=100", step);
        };
        describe(&pushed, "tree-a", &parent);
        describe(&parent, "tree-b", &sha(4));

        assert!(
            lookup("").out.contains("validated=false"),
            "no proof anywhere"
        );
        prove(
            "o/r",
            ".github/workflows/validation.yml",
            "Whole tree validated\n",
        );
        assert!(
            lookup("").out.contains("validated=true"),
            "the merged pull request head passed"
        );
        prove(
            "someone/fork",
            ".github/workflows/validation.yml",
            "Whole tree validated\n",
        );
        assert!(
            lookup("").out.contains("validated=false"),
            "proof from another repository"
        );
        prove(
            "o/r",
            ".github/workflows/other.yml",
            "Whole tree validated\n",
        );
        assert!(
            lookup("").out.contains("validated=false"),
            "proof from another workflow"
        );
        prove("o/r", ".github/workflows/validation.yml", "");
        assert!(
            lookup("").out.contains("validated=false"),
            "a run whose builds were skipped"
        );
        prove(
            "o/r",
            ".github/workflows/validation.yml",
            "Whole tree validated\n",
        );
        describe(&head, "tree-c", &parent);
        assert!(
            lookup("").out.contains("validated=false"),
            "proof for a different tree"
        );

        let nothing = Scratch::new("validated-empty");
        let empty = with_gh(&fake_gh(&nothing));
        let empty: Vec<(&str, &str)> = empty.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let unreadable = script_in(&root(), "validated.sh", &[pushed.as_str()], "", &empty);
        assert_eq!(
            (unreadable.code, unreadable.out.as_str()),
            (0, "validated=false\n")
        );

        // A merge whose tree is its first parent's tree carries no new content.
        describe(&pushed, "tree-a", &format!("{parent} {}", sha(5)));
        describe(&parent, "tree-a", &sha(4));
        let merged_back = lookup(&before).out;
        assert!(
            merged_back.contains("skip=true") && merged_back.contains("dependencies=false"),
            "main merged back into dev: nothing to validate, release or cache"
        );
        // Documentation only, and then code, and then code with the lockfile.
        describe(&pushed, "tree-a", &parent);
        describe(&parent, "tree-b", &sha(4));
        answer(
            &gh,
            &format!("repos/o/r/compare/{before}...{pushed}"),
            "docs/usage.md\n",
        );
        assert!(
            lookup(&before).out.contains("skip=true"),
            "documentation only"
        );
        answer(
            &gh,
            &format!("repos/o/r/compare/{before}...{pushed}"),
            "docs/usage.md\nsrc/main.rs\n",
        );
        let code = lookup(&before).out;
        assert!(
            code.contains("skip=false") && code.contains("dependencies=false"),
            "code changed, the dependencies did not"
        );
        answer(
            &gh,
            &format!("repos/o/r/compare/{before}...{pushed}"),
            "src/main.rs\nCargo.lock\n",
        );
        assert!(
            lookup(&before).out.contains("dependencies=true"),
            "the lockfile changed, so the cache of dev is out of date"
        );
        assert!(
            lookup(&sha(8)).out.contains("dependencies=true"),
            "a list of files that cannot be read refreshes the cache"
        );
    }

    /// Runs git in a directory and returns its output; the repository's own history is never read.
    // Mistake caught: a check that runs beside the others failing without failing its job, because its
    // exit code or what it printed is lost on the way.
    #[test]
    fn a_command_that_runs_aside_keeps_its_output_and_its_exit_code() {
        let scratch = Scratch::new("aside");
        for (code, words) in [(0, "it passed"), (3, "it failed")] {
            let folder = posix(&scratch.0.join(code.to_string()));
            let command = format!("echo {words}; exit {code}");
            let started = script("aside.sh", &["start", &folder, "bash", "-c", &command], "");
            assert_eq!(started.code, 0, "{}", started.err);
            let finished = script("aside.sh", &["finish", &folder], "");
            assert_eq!(finished.code, code, "{}", finished.err);
            assert!(finished.out.contains(words), "{}", finished.out);
        }
        let absent = posix(&scratch.0.join("absent"));
        assert_ne!(script("aside.sh", &["finish", &absent], "").code, 0);
    }

    fn git(dir: &Path, args: &[&str], config: &Path) -> String {
        let mut command = Command::new("git");
        command
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid");
        let output = command.output().expect("git is installed");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    // Mistake caught: a job of a release that GitHub skips on its own, because `validation` was skipped
    // on purpose before it: the release then finds no archives, or the crates are never published.
    #[test]
    fn no_job_of_a_release_is_skipped_because_the_validation_was() {
        for workflow in ["dev.yml", "stable.yml"] {
            let text = read(&format!(".github/workflows/{workflow}"));
            let (_, jobs) = text.split_once("\njobs:\n").expect("the jobs");
            let keys = |job: &str, key: &str| {
                let start = format!("    {key}: ");
                job.lines()
                    .find_map(|line| line.strip_prefix(&start).map(str::to_owned))
            };
            let mut dependent = 0;
            // A blank line separates the jobs, and the keys of a job stand before its first step.
            for job in jobs.split("\n\n") {
                if keys(job, "needs").is_none() {
                    continue;
                }
                dependent += 1;
                let condition = keys(job, "if").unwrap_or_default();
                assert!(
                    condition.contains("!cancelled() && needs.") && condition.contains(".result "),
                    "{workflow}: a job with `needs` has the condition \"{condition}\""
                );
            }
            assert!(dependent >= 6, "{workflow}: {dependent} jobs were found");
        }
    }

    /// Catches: a reconcile that force-pushes dev or rewrites its history, a merge that loses a
    /// commit of dev, and a conflict that is swallowed: it must leave dev as it was, open an issue
    /// and fail.
    #[test]
    fn reconcile_merges_main_into_dev_and_reports_a_conflict() {
        let scratch = Scratch::new("reconcile");
        let config = scratch.write(
            "gitconfig",
            "[init]\n\tdefaultBranch = main\n[commit]\n\tgpgsign = false\n",
        );
        let gh = fake_gh(&scratch);
        let origin = scratch.0.join("origin.git");
        let work = scratch.0.join("work");
        fs::create_dir_all(&origin).expect("writable");
        git(&origin, &["init", "--bare", "--quiet"], &config);
        git(
            &scratch.0,
            &["clone", "--quiet", &posix(&origin), &posix(&work)],
            &config,
        );
        let commit = |dir: &Path, file: &str, content: &str| {
            fs::write(dir.join(file), content).expect("writable");
            git(dir, &["add", file], &config);
            git(dir, &["commit", "--quiet", "-m", "change"], &config);
            git(dir, &["rev-parse", "HEAD"], &config)
        };
        commit(&work, "shared.txt", "base\n");
        git(&work, &["push", "--quiet", "origin", "main"], &config);
        git(&work, &["checkout", "--quiet", "-b", "dev"], &config);
        git(&work, &["push", "--quiet", "origin", "dev"], &config);
        let dev_tip = |dir: &Path| git(dir, &["rev-parse", "refs/heads/dev"], &config);

        let reconcile = |main_commit: &str| {
            let ci = scratch.0.join("ci");
            let _ = fs::remove_dir_all(&ci);
            git(
                &scratch.0,
                &["clone", "--quiet", &posix(&origin), &posix(&ci)],
                &config,
            );
            let mut env = with_gh(&gh).to_vec();
            env.push(("GIT_CONFIG_GLOBAL", posix(&config)));
            let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            script_in(&ci, "reconcile.sh", &[main_commit], "", &env)
        };

        // main gets a release commit, and dev has moved on since.
        git(&work, &["checkout", "--quiet", "main"], &config);
        let release = commit(&work, "released.txt", "release\n");
        git(&work, &["push", "--quiet", "origin", "main"], &config);
        git(&work, &["checkout", "--quiet", "dev"], &config);
        let before = commit(&work, "next.txt", "next\n");
        git(&work, &["push", "--quiet", "origin", "dev"], &config);

        let merged = reconcile(&release);
        assert_eq!(merged.code, 0, "{}{}", merged.out, merged.err);
        let after = dev_tip(&origin);
        assert_ne!(after, before, "dev received the merge");
        git(
            &origin,
            &["merge-base", "--is-ancestor", &before, &after],
            &config,
        );
        git(
            &origin,
            &["merge-base", "--is-ancestor", &release, &after],
            &config,
        );
        assert_eq!(reconcile(&release).code, 0, "a rerun finds nothing to do");
        assert_eq!(dev_tip(&origin), after);

        // Now both sides change the same line.
        git(&work, &["pull", "--quiet", "origin", "dev"], &config);
        git(&work, &["checkout", "--quiet", "main"], &config);
        git(&work, &["pull", "--quiet", "origin", "main"], &config);
        let conflicting = commit(&work, "shared.txt", "from main\n");
        git(&work, &["push", "--quiet", "origin", "main"], &config);
        git(&work, &["checkout", "--quiet", "dev"], &config);
        commit(&work, "shared.txt", "from dev\n");
        git(&work, &["push", "--quiet", "origin", "dev"], &config);
        let diverged = dev_tip(&origin);

        let failed = reconcile(&conflicting);
        assert_ne!(failed.code, 0, "a real conflict fails the job");
        assert_eq!(dev_tip(&origin), diverged, "and leaves dev as it was");
        let issues = fs::read_to_string(gh.join("issues")).expect("an issue was opened");
        assert!(
            issues.contains("issue create") && issues.contains("conflict at"),
            "{issues}"
        );
    }

    /// Runs cargo in a directory. The workspace of the test below has no dependencies, so it needs
    /// no network.
    fn cargo(dir: &Path, args: &[&str]) {
        let program = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let output = Command::new(program)
            .args(args)
            .current_dir(dir)
            .output()
            .expect("cargo is installed");
        assert!(
            output.status.success(),
            "cargo {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Catches: a development number that is counted wrongly (every commit of every branch, or the
    /// few commits of a shallow clone, which can fall below the number of an earlier release), and
    /// a version that is written into the manifest but not into the internal dependency
    /// requirements or the lockfile, which breaks the locked build and the publication of a
    /// development release.
    #[test]
    fn development_versions_follow_the_first_parent_history_and_reach_every_manifest() {
        let scratch = Scratch::new("derive");
        let config = scratch.write(
            "gitconfig",
            "[init]\n\tdefaultBranch = main\n[commit]\n\tgpgsign = false\n",
        );
        let repo = scratch.0.join("repo");
        scratch.write(
            "repo/Cargo.toml",
            "[workspace]\nresolver = \"3\"\nmembers = [\"alpha\", \"beta\"]\n\n[workspace.package]\nversion = \"0.3.0\"\nedition = \"2024\"\n\n[workspace.dependencies]\nbeta = { version = \"0.3.0\", path = \"beta\" }\n",
        );
        scratch.write(
            "repo/alpha/Cargo.toml",
            "[package]\nname = \"alpha\"\nversion.workspace = true\nedition.workspace = true\n\n[dependencies]\nbeta.workspace = true\n",
        );
        scratch.write("repo/alpha/src/lib.rs", "");
        scratch.write(
            "repo/beta/Cargo.toml",
            "[package]\nname = \"beta\"\nversion.workspace = true\nedition.workspace = true\n",
        );
        scratch.write("repo/beta/src/lib.rs", "");
        git(&repo, &["init", "--quiet"], &config);
        cargo(&repo, &["generate-lockfile"]);
        git(&repo, &["add", "."], &config);
        git(&repo, &["commit", "--quiet", "-m", "one"], &config);
        git(
            &repo,
            &["commit", "--quiet", "--allow-empty", "-m", "two"],
            &config,
        );
        git(&repo, &["checkout", "--quiet", "-b", "side"], &config);
        git(
            &repo,
            &["commit", "--quiet", "--allow-empty", "-m", "side"],
            &config,
        );
        git(&repo, &["checkout", "--quiet", "main"], &config);
        git(
            &repo,
            &["merge", "--quiet", "--no-ff", "-m", "merge", "side"],
            &config,
        );
        let head = git(&repo, &["rev-parse", "HEAD"], &config);

        // The merge, "two" and "one" are the first-parent line; the commit of the side branch is not.
        let derive =
            |dir: &Path| script_in(dir, "version.sh", &["derive", "Cargo.toml", &head], "", &[]);
        let derived = derive(&repo);
        assert_eq!(derived.out.trim(), "0.3.0-dev.3", "{}", derived.err);

        let shallow = scratch.0.join("shallow");
        let root_slash = if cfg!(windows) { "/" } else { "" };
        git(
            &scratch.0,
            &[
                "clone",
                "--quiet",
                "--depth",
                "1",
                &format!("file://{root_slash}{}", posix(&repo)),
                &posix(&shallow),
            ],
            &config,
        );
        assert_ne!(derive(&shallow).code, 0, "a shallow clone counts too few");

        let applied = script_in(&repo, "version.sh", &["apply", "0.3.0-dev.3"], "", &[]);
        assert_eq!(applied.code, 0, "{}", applied.err);
        let manifest = fs::read_to_string(repo.join("Cargo.toml")).expect("readable");
        assert!(
            manifest.contains("[workspace.package]\nversion = \"0.3.0-dev.3\"\n"),
            "{manifest}"
        );
        assert!(
            manifest.contains("beta = { version = \"0.3.0-dev.3\", path = \"beta\" }"),
            "{manifest}"
        );
        let lock = fs::read_to_string(repo.join("Cargo.lock")).expect("readable");
        for package in ["alpha", "beta"] {
            assert!(
                lock.contains(&format!(
                    "name = \"{package}\"\nversion = \"0.3.0-dev.3\"\n"
                )),
                "{lock}"
            );
        }
    }

    /// Catches: a package that neither inherits nor restates the workspace lints, which would drop
    /// the bans on unsafe code, undocumented items and panics for that package, and hostspire
    /// ceasing to forbid unsafe code. hostspire-platform alone may restate unsafe_code as deny,
    /// because its files named ffi.rs opt in.
    #[test]
    fn every_package_applies_the_workspace_lints() {
        let levels = ["allow", "warn", "deny", "forbid"];
        let level = |value: &str| {
            let name = inline_value(value, "level").unwrap_or_else(|| unquote(value).to_string());
            levels
                .iter()
                .position(|known| *known == name)
                .unwrap_or_else(|| panic!("unknown lint level {value}"))
        };
        let workspace = toml_sections(&read("Cargo.toml"));
        let mut required: BTreeMap<String, usize> = BTreeMap::new();
        for tool in ["rust", "rustdoc", "clippy"] {
            for (lint, value) in workspace
                .get(&format!("workspace.lints.{tool}"))
                .into_iter()
                .flatten()
            {
                required.insert(format!("{tool}.{lint}"), level(value));
            }
        }
        assert!(
            required.contains_key("rust.unsafe_code"),
            "the workspace must set unsafe_code"
        );

        let members = packages();
        assert!(
            members.iter().any(|package| package.name == "hostspire"),
            "the hostspire package exists"
        );
        for package in members {
            let inherits = lookup(&package.manifest, "lints", "workspace") == Some("true");
            for (lint, workspace_level) in &required {
                let effective = if inherits {
                    *workspace_level
                } else {
                    let (tool, name) = lint.split_once('.').expect("tool.lint");
                    let restated = lookup(&package.manifest, &format!("lints.{tool}"), name);
                    restated.map_or(0, level)
                };
                let needed = if package.name == "hostspire-platform" && lint == "rust.unsafe_code" {
                    level("\"deny\"")
                } else {
                    *workspace_level
                };
                assert!(
                    effective >= needed,
                    "{} must set {lint} to at least {}; inherit with [lints] workspace = true or restate it",
                    package.name,
                    levels[needed]
                );
                if package.name == "hostspire" && lint == "rust.unsafe_code" {
                    assert_eq!(levels[effective], "forbid", "hostspire forbids unsafe code");
                }
            }
        }
    }

    /// Lints that a source file must not switch off, with where each may be allowed.
    /// Catches: unsafe code outside ffi.rs of hostspire-platform, panics and unwraps allowed in
    /// production code, printing outside the CLI's output module, and silenced documentation lints.
    #[test]
    fn protected_lints_are_allowed_only_where_the_design_says() {
        let anywhere_never = |_: &Path| false;
        let ffi = |path: &Path| {
            path.file_name().is_some_and(|name| name == "ffi.rs")
                && posix(path).contains("/crates/hostspire-platform/")
        };
        let output = |path: &Path| {
            path.file_name().is_some_and(|name| name == "output.rs")
                || path.components().any(|part| part.as_os_str() == "output")
        };
        let protected: [(&str, Allowed); 12] = [
            ("unsafe_code", &ffi),
            ("clippy::print_stdout", &output),
            ("clippy::print_stderr", &output),
            ("clippy::unwrap_used", &anywhere_never),
            ("clippy::expect_used", &anywhere_never),
            ("clippy::panic", &anywhere_never),
            ("clippy::todo", &anywhere_never),
            ("clippy::dbg_macro", &anywhere_never),
            ("missing_docs", &anywhere_never),
            ("clippy::missing_errors_doc", &anywhere_never),
            ("clippy::missing_panics_doc", &anywhere_never),
            ("rustdoc::broken_intra_doc_links", &anywhere_never),
        ];

        let mut files = Vec::new();
        let mut pending = vec![root()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                let name = entry.file_name();
                if path.is_dir() {
                    if name != "target" && name != ".git" && name != ".holyagent" {
                        pending.push(path);
                    }
                } else if path.extension().is_some_and(|extension| extension == "rs")
                    && !path.ends_with("tests/repository.rs")
                {
                    // This file names every protected lint in its own strings.
                    files.push(path);
                }
            }
        }
        assert!(!files.is_empty(), "the source files are found");

        let word = |text: &str, name: &str| {
            text.match_indices(name).any(|(at, _)| {
                let before = text[..at].chars().next_back();
                let after = text[at + name.len()..].chars().next();
                let part = |c: Option<char>| {
                    c.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ':')
                };
                !part(before) && !part(after)
            })
        };
        let mut violations = Vec::new();
        for path in files {
            let source = fs::read_to_string(&path).unwrap_or_default();
            // Comments hold examples and explanations, never attributes.
            let code: String = source
                .lines()
                .map(|line| line.split("//").next().unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\n");
            let mut rest = code.as_str();
            while let Some(start) = [rest.find("#["), rest.find("#![")]
                .into_iter()
                .flatten()
                .min()
            {
                let from = &rest[start..];
                let bracket = from.find('[').expect("an attribute opens a bracket");
                let mut depth = 0;
                let mut end = from.len();
                for (at, c) in from.char_indices().skip(bracket) {
                    match c {
                        '[' => depth += 1,
                        ']' => {
                            depth -= 1;
                            if depth == 0 {
                                end = at + 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let attribute = &from[..end];
                let switches_off = ["allow", "expect", "warn"]
                    .iter()
                    .any(|kind| word(attribute, kind));
                if switches_off {
                    for (lint, allowed_here) in &protected {
                        if word(attribute, lint) && !allowed_here(&path) {
                            violations.push(format!("{}: {lint}", posix(&path)));
                        }
                    }
                }
                rest = &from[end.max(2)..];
            }
        }
        assert!(
            violations.is_empty(),
            "lints switched off where they must not be:\n{}",
            violations.join("\n")
        );
    }

    /// Catches: a README that drifts from the template of the project, which keeps these sections
    /// and sends detail to docs/.
    #[test]
    fn readme_keeps_the_template_sections() {
        let mut headings = Vec::new();
        let mut fenced = false;
        for line in read("README.md").lines() {
            if line.starts_with("```") {
                fenced = !fenced;
            } else if !fenced && (line.starts_with("# ") || line.starts_with("## ")) {
                headings.push(line.trim().to_string());
            }
        }
        assert_eq!(
            headings,
            [
                "# hostspire",
                "## How do I install it?",
                "## Why hostspire?",
                "## Development",
                "## Special thanks",
                "## License"
            ]
        );
    }

    /// Catches: a toolchain series bumped in one place only, so that developers, CI and the
    /// manifest disagree about what builds the project.
    #[test]
    fn one_toolchain_series_is_named_everywhere() {
        let rust_toolchain = toml_sections(&read("rust-toolchain.toml"));
        let channel = unquote(lookup(&rust_toolchain, "toolchain", "channel").expect("a channel"));
        let mise = toml_sections(&read("mise.toml"));
        let tool = lookup(&mise, "tools", "rust").expect("mise pins rust");
        let pinned = inline_value(tool, "version").unwrap_or_else(|| unquote(tool).to_string());
        let workspace = toml_sections(&read("Cargo.toml"));
        let minimum = unquote(
            lookup(&workspace, "workspace.package", "rust-version").expect("a rust-version"),
        );
        assert_eq!((channel, pinned.as_str()), (minimum, minimum));
    }

    /// Catches: a package that never reaches crates.io, a publishing order that fails halfway
    /// through a release (a crate published before the one it depends on), an internal dependency
    /// that still asks for the previous version after a bump, which would publish a crate that
    /// cannot be installed, and a package with a version of its own, which the development
    /// version that the release writes into the workspace would never reach.
    #[test]
    fn crates_are_published_in_dependency_order_and_agree_on_the_version() {
        let list = read(".github/scripts/crates.sh");
        let order: Vec<String> = list
            .lines()
            .find_map(|line| line.trim().strip_prefix("readonly CRATES=("))
            .expect("crates.sh lists readonly CRATES=(...)")
            .trim_end_matches(')')
            .split_whitespace()
            .map(str::to_string)
            .collect();

        let members = packages();
        let names: Vec<&str> = members
            .iter()
            .map(|package| package.name.as_str())
            .collect();
        for package in &members {
            assert_eq!(
                lookup(&package.manifest, "package", "version.workspace"),
                Some("true"),
                "{} must take the workspace version",
                package.name
            );
            let publishable = lookup(&package.manifest, "package", "publish") != Some("false");
            assert_eq!(
                order.contains(&package.name),
                publishable,
                "{} and the publishing list disagree",
                package.name
            );
            let position = order.iter().position(|name| *name == package.name);
            for (section, entries) in &package.manifest {
                if !section.ends_with("dependencies") {
                    continue;
                }
                for (key, _) in entries {
                    let dependency = key.split('.').next().unwrap_or("");
                    if !names.contains(&dependency) || section.ends_with("dev-dependencies") {
                        continue;
                    }
                    let before = order.iter().position(|name| name == dependency);
                    assert!(
                        position.is_none() || before < position,
                        "{} depends on {dependency}, which must be published first",
                        package.name
                    );
                    assert!(
                        position.is_none() || before.is_some(),
                        "{dependency} is a dependency of {} and must be published",
                        package.name
                    );
                }
            }
        }
        for name in &order {
            assert!(
                names.contains(&name.as_str()),
                "{name} is published but is not a package"
            );
        }

        let workspace = toml_sections(&read("Cargo.toml"));
        let version =
            unquote(lookup(&workspace, "workspace.package", "version").expect("a version"));
        for (key, value) in workspace
            .get("workspace.dependencies")
            .into_iter()
            .flatten()
        {
            if value.contains("path =") {
                assert_eq!(
                    inline_value(value, "version").as_deref(),
                    Some(version),
                    "{key} must require exactly the workspace version {version}"
                );
            }
        }
    }
}
