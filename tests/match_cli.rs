use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    base: PathBuf,
    root: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        // Plain paths, as users write them; not Windows `\\?\` paths.
        let base = dunce::canonicalize(temp.path()).unwrap();
        let root = base.join("project");
        let home = base.join("home");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&home).unwrap();
        Self {
            _temp: temp,
            base,
            root,
            home,
        }
    }

    /// Write an auto rule with the given `paths` patterns.
    fn auto(&self, scope: &Path, name: &str, patterns: &[&str]) -> PathBuf {
        let paths = patterns
            .iter()
            .map(|pattern| format!("{pattern:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        self.rule(
            scope,
            name,
            &format!("---\ntrigger: auto\npaths: [{paths}]\n---\n"),
        )
    }

    fn rule(&self, scope: &Path, name: &str, content: &str) -> PathBuf {
        let path = scope.join(".agents/rules").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    /// A `match` command run from the project root, with `home` as the home
    /// directory.
    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-rules-tool"));
        cmd.current_dir(&self.root)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .arg("match");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }
}

fn stdout_paths(output: Output) -> Vec<PathBuf> {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The existing Clap dev dependency enables debug logging on stderr.
    // Stdout, not those diagnostics, is the machine-readable match result.
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(PathBuf::from)
        .collect()
}

/// Asserts the set of matched rules, ignoring order.
fn assert_matches(output: Output, mut expected: Vec<PathBuf>) {
    let mut actual = stdout_paths(output);
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
}

/// Asserts the exact output order (lowest precedence first).
fn assert_ordered(output: Output, expected: &[PathBuf]) {
    assert_eq!(stdout_paths(output), expected);
}

/// Asserts that stderr warns about a skipped rule.
fn assert_warning(output: &Output, diagnostic: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr
            .lines()
            .any(|line| line.starts_with("warning:") && line.contains(diagnostic)),
        "stderr: {stderr}"
    );
}

fn assert_failure(output: Output, diagnostic: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty(), "unexpected partial stdout");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(diagnostic),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn discovery_scope_flags_and_target_union() {
    let f = Fixture::new();
    let user = f.rule(&f.home, "user.md", "Always");
    let root = f.rule(&f.root, "sub/root.md", "Always");
    let rust = f.auto(&f.root, "rust.md", &["**/*.rs"]);
    let nested = f.auto(&f.root.join("src"), "nested.md", &["/main.rs"]);
    let sibling = f.rule(&f.root.join("other"), "sibling.md", "Always");
    // All paths may be nonexistent; nested patterns are relative to their own scope.
    assert_matches(
        f.run(&["src/main.rs", "src/lib.rs", "src/main.rs"]),
        vec![user.clone(), root.clone(), rust.clone(), nested.clone()],
    );
    assert_matches(
        f.run(&["--no-user", "src/main.rs", "other/a.txt"]),
        vec![root.clone(), rust.clone(), nested.clone(), sibling],
    );
    assert_matches(
        f.run(&["--no-descendants", "src/main.rs"]),
        vec![user, root.clone(), rust.clone()],
    );
    // `--no-nested` is kept as an alias of `--no-descendants`.
    assert_matches(
        f.run(&["--no-user", "--no-nested", "src/main.rs"]),
        vec![root, rust],
    );
}

#[test]
fn directory_targets_are_not_recursive_project_scans() {
    let f = Fixture::new();
    let root = f.rule(&f.root, "always.md", "Always");
    let directory = f.auto(&f.root, "dir.md", &["src/"]);
    let local = f.rule(&f.root.join("src"), "local.md", "Always");
    // Would match if a directory target's contents were read.
    f.auto(&f.root, "rust.md", &["**/*.rs"]);
    // Would apply if rule directories below a directory target were read.
    f.rule(&f.root.join("src/deep"), "deep.md", "Always");
    fs::write(f.root.join("src/main.rs"), "").unwrap();
    assert_matches(f.run(&["."]), vec![root.clone()]);
    assert_matches(
        f.run(&["src"]),
        vec![root.clone(), directory.clone(), local.clone()],
    );
    assert_matches(f.run(&["src/main.txt"]), vec![root, directory, local]);
}

#[test]
fn directory_target_matches_patterns_covering_the_whole_directory() {
    let f = Fixture::new();
    fs::create_dir_all(f.root.join("src")).unwrap();
    let contents = f.auto(&f.root, "contents.md", &["src/**"]);
    let children = f.auto(&f.root, "children.md", &["src/*"]);
    // Only some files in src are Rust: the rule does not cover the directory.
    f.auto(&f.root, "rust.md", &["src/**/*.rs"]);
    assert_matches(f.run(&["src"]), vec![contents, children]);
}

#[test]
fn ignores_manual_discovery_and_keyword_only_rules() {
    let f = Fixture::new();
    let implicit = f.rule(&f.root, "implicit.md", "---\ndescription: implicit\n---\n");
    f.rule(
        &f.root,
        "manual.md",
        "---\ntrigger: manual\npaths: [\"**\"]\n---\n",
    );
    f.rule(
        &f.root,
        "draft.md",
        "---\ntrigger: always\ndiscovery: true\n---\n",
    );
    f.rule(
        &f.root,
        "keyword.md",
        "---\ntrigger: auto\nkeywords: [rust]\n---\n",
    );
    f.rule(
        &f.root,
        "draft-auto.md",
        "---\ntrigger: auto\ndiscovery: true\n---\n",
    );
    assert_matches(f.run(&["main.rs"]), vec![implicit]);
}

#[test]
fn gitignore_style_patterns() {
    let f = Fixture::new();
    let basename = f.auto(&f.root, "basename.md", &["*.rs", "!test.rs"]);
    let anchored = f.auto(&f.root, "anchored.md", &["/main.rs"]);
    let directory = f.auto(&f.root, "dir.md", &["generated/", "!generated/file.rs"]);
    let nested = f.auto(&f.root, "nested.md", &["src/**/file?.[rt]s"]);
    assert_matches(f.run(&["main.rs"]), vec![basename.clone(), anchored]);
    assert_matches(f.run(&["src/main.rs"]), vec![basename.clone()]);
    assert_matches(f.run(&["src/test.rs"]), vec![]);
    // A directory pattern covers files inside it...
    assert_matches(
        f.run(&["generated/other.rs"]),
        vec![basename.clone(), directory],
    );
    // ...but a negation of a file inside it still excludes that file.
    assert_matches(f.run(&["generated/file.rs"]), vec![basename.clone()]);
    assert_matches(f.run(&["src/deep/file1.rs"]), vec![basename, nested]);
}

#[test]
fn negation_excludes_files_under_an_included_directory() {
    let f = Fixture::new();
    let sources = f.auto(&f.root, "sources.md", &["src/**", "!src/gen/**"]);
    assert_matches(f.run(&["src/lib.rs"]), vec![sources]);
    assert_matches(f.run(&["src/gen/out.rs"]), vec![]);
}

#[test]
fn explicit_root_uses_current_directory_for_relative_inputs() {
    let f = Fixture::new();
    let rule = f.rule(&f.root, "root.md", "Always");
    let cwd = f.root.join("src");
    fs::create_dir_all(&cwd).unwrap();
    let output = f
        .command()
        .current_dir(&cwd)
        .args(["--root", "..", "new.rs"])
        .output()
        .unwrap();
    assert_matches(output, vec![rule.clone()]);
    let output = f
        .command()
        .arg("--root")
        .arg(&f.root)
        .arg(f.root.join("src/new.rs"))
        .output()
        .unwrap();
    assert_matches(output, vec![rule]);
    assert_failure(f.run(&["../outside.rs"]), "outside discovery root");
    assert_failure(f.run(&["--root", "absent", "."]), "not a directory");
}

#[test]
fn running_from_a_subdirectory_still_finds_project_rules() {
    let f = Fixture::new();
    let always = f.rule(&f.root, "always.md", "Always");
    let rust = f.auto(&f.root, "rust.md", &["**/*.rs"]);
    // Anchored patterns stay relative to the rule's own directory.
    f.auto(&f.root, "anchored.md", &["/lib.rs"]);
    let crate_dir = f.root.join("crates/calc");
    let local = f.rule(&crate_dir, "local.md", "Always");
    let output = f
        .command()
        .current_dir(&crate_dir)
        .arg("lib.rs")
        .output()
        .unwrap();
    assert_matches(output, vec![always, rust, local]);
}

#[test]
fn ancestor_rules_apply_unless_disabled() {
    let f = Fixture::new();
    let ancestor = f.auto(&f.base, "ancestor.md", &["project/src/**"]);
    f.auto(&f.base, "elsewhere.md", &["other/**"]);
    assert_matches(f.run(&["src/main.rs"]), vec![ancestor]);
    assert_matches(f.run(&["--no-ancestors", "src/main.rs"]), vec![]);
}

#[test]
fn home_above_root_is_only_controlled_by_no_user() {
    let mut f = Fixture::new();
    // Make the user's home an ancestor of the project.
    f.home = f.base.clone();
    let user = f.auto(&f.home, "user.md", &["/project/lib.rs"]);
    assert_matches(f.run(&["lib.rs"]), vec![user.clone()]);
    // Only --no-user controls the home directory, even above the root.
    assert_matches(f.run(&["--no-ancestors", "lib.rs"]), vec![user]);
    assert_matches(f.run(&["--no-user", "lib.rs"]), vec![]);
}

#[test]
fn home_as_root_is_still_user_scope() {
    let mut f = Fixture::new();
    f.home = f.root.clone();
    let user = f.rule(&f.root, "user.md", "Always");
    assert_matches(f.run(&["lib.rs"]), vec![user]);
    // Started in the home directory itself, --no-user drops its rules too.
    assert_matches(f.run(&["--no-user", "lib.rs"]), vec![]);
}

#[test]
fn output_is_ordered_by_precedence() {
    let f = Fixture::new();
    let user = f.rule(&f.home, "user.md", "Always");
    let ancestor = f.rule(&f.base, "ancestor.md", "Always");
    let root_a = f.rule(&f.root, "a-always.md", "Always");
    let root_b = f.auto(&f.root, "b-rust.md", &["**/*.rs"]);
    let nested = f.rule(&f.root.join("src"), "nested.md", "Always");
    let specific = f.auto(&f.root, "api.md", &["src/api/**"]);
    let important = f.rule(
        &f.root,
        "important.md",
        "---\ntrigger: always\npriority: 5\n---\n",
    );
    // RFC conflict order: priority, then path specificity, then proximity to
    // the working directory. The winning rule is printed last.
    assert_ordered(
        f.run(&["src/api/handler.rs"]),
        &[user, ancestor, root_a, root_b, nested, specific, important],
    );
}

#[cfg(unix)]
#[test]
fn symlinked_rule_directories_are_followed_once() {
    let f = Fixture::new();
    let shared = f.base.join("shared-rules");
    fs::create_dir_all(&shared).unwrap();
    fs::write(shared.join("shared.md"), "Always").unwrap();
    // A link back to itself must not loop forever.
    std::os::unix::fs::symlink(&shared, shared.join("loop")).unwrap();
    let rules = f.root.join(".agents/rules");
    fs::create_dir_all(&rules).unwrap();
    std::os::unix::fs::symlink(&shared, rules.join("shared")).unwrap();
    assert_matches(f.run(&["main.rs"]), vec![rules.join("shared/shared.md")]);
}

#[test]
fn broken_rules_are_skipped_with_a_warning() {
    let f = Fixture::new();
    let good = f.rule(&f.root, "a-good.md", "Always");
    let broken = f.rule(&f.root, "z-bad.md", "---\ntrigger: unknown\n---\n");
    let cases: [&[u8]; 4] = [
        b"---\ntrigger: unknown\n---\n",
        b"---\ntrigger: auto\npaths: ['broken[']\n---\n",
        b"---\ntrigger: [\n---\n",
        b"\xff\xfe not UTF-8",
    ];
    for content in cases {
        fs::write(&broken, content).unwrap();
        let output = f.run(&["."]);
        assert_warning(&output, "z-bad.md");
        assert_matches(output, vec![good.clone()]);
    }
    // A broken rule in an ancestor directory is skipped the same way, so it
    // cannot hide the rules of every project below it.
    let ancestor = f.rule(&f.base, "broken.md", "---\ntrigger: unknown\n---\n");
    let output = f.run(&["."]);
    assert_warning(&output, &ancestor.display().to_string());
    // Warnings stay visible when tracing is turned off.
    let without_logging = f
        .command()
        .env("RUST_LOG", "off")
        .arg(".")
        .output()
        .unwrap();
    assert_warning(&without_logging, "z-bad.md");
}

#[test]
fn no_matches_is_success_and_paths_required() {
    let f = Fixture::new();
    assert_matches(f.run(&["."]), vec![]);
    assert_failure(f.run(&[]), "required");
}

#[cfg(unix)]
#[test]
fn symlink_outside_root_is_rejected() {
    let f = Fixture::new();
    std::os::unix::fs::symlink(&f.home, f.root.join("escape")).unwrap();
    assert_failure(f.run(&["escape/new.rs"]), "outside discovery root");
}

#[cfg(unix)]
#[test]
fn closed_stdout_is_not_a_failure() {
    use std::process::Stdio;

    let f = Fixture::new();
    for i in 0..200 {
        f.rule(&f.root, &format!("rule-{i:03}.md"), "Always");
    }
    // Close the read end before the command writes, as `| head -0` does.
    let mut child = f
        .command()
        .arg("main.rs")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn specificity_is_measured_from_the_root() {
    let f = Fixture::new();
    // Written relative to the ancestor, but it covers the whole project.
    let ancestor = f.auto(&f.base, "ancestor.md", &["project/**"]);
    let rust = f.auto(&f.root, "rust.md", &["**/*.rs"]);
    let style = f.rule(&f.root, "style.md", "Always");
    let broad = f.auto(&f.root, "broad.md", &["src/**"]);
    // Covers only src/api, so it is more specific than `src/**` at the root.
    let narrow = f.auto(&f.root.join("src/api"), "narrow.md", &["**"]);
    assert_ordered(
        f.run(&["src/api/x.rs"]),
        &[ancestor, rust, style, broad, narrow],
    );
}

#[test]
fn specificity_does_not_depend_on_pattern_order() {
    let f = Fixture::new();
    let broad = f.auto(&f.root, "a-broad.md", &["src/**"]);
    // The most specific matching pattern counts, wherever it is listed.
    let api = f.auto(&f.root, "b-api.md", &["src/api/**", "**/*.rs"]);
    assert_ordered(f.run(&["src/api/x.rs"]), &[broad, api]);
}

#[test]
fn whole_number_float_priority_counts() {
    let f = Fixture::new();
    let high = f.rule(&f.root, "a-high.md", "---\npriority: 5.0\n---\n");
    let low = f.rule(&f.root, "b-low.md", "---\npriority: 1\n---\n");
    assert_ordered(f.run(&["x.rs"]), &[low, high]);
}

#[test]
fn trailing_separator_marks_a_new_directory() {
    let f = Fixture::new();
    let directory = f.auto(&f.root, "dir.md", &["newdir/"]);
    assert_matches(f.run(&["newdir/"]), vec![directory]);
    assert_matches(f.run(&["newdir"]), vec![]);
}

#[cfg(unix)]
#[test]
fn rules_reached_through_several_links_are_listed_once() {
    let f = Fixture::new();
    let shared = f.base.join("shared-rules");
    fs::create_dir_all(&shared).unwrap();
    fs::write(shared.join("shared.md"), "Always").unwrap();
    for scope in [f.root.clone(), f.root.join("src")] {
        let rules = scope.join(".agents/rules");
        fs::create_dir_all(&rules).unwrap();
        std::os::unix::fs::symlink(&shared, rules.join("shared")).unwrap();
    }
    // Listed once, through the closer scope, which has the higher precedence.
    assert_ordered(
        f.run(&["src/x.rs"]),
        &[f.root.join("src/.agents/rules/shared/shared.md")],
    );
}

#[cfg(unix)]
#[test]
fn a_rule_found_twice_in_one_scope_is_listed_by_its_shortest_path() {
    let f = Fixture::new();
    let rule = f.rule(&f.root, "rule.md", "Always");
    let rules = f.root.join(".agents/rules");
    // Each link reaches the rule again, as `<link>/rules/rule.md`; `a/` is
    // found before `rule.md` and `z/` after it.
    std::os::unix::fs::symlink("..", rules.join("a")).unwrap();
    std::os::unix::fs::symlink("..", rules.join("z")).unwrap();
    let output = f.run(&["x.rs"]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !stderr.lines().any(|line| line.starts_with("warning:")),
        "stderr: {stderr}"
    );
    assert_ordered(output, &[rule]);
}

#[cfg(unix)]
#[test]
fn unusable_home_is_a_warning_not_a_failure() {
    let mut f = Fixture::new();
    let rule = f.rule(&f.root, "rule.md", "Always");
    f.home = f.base.join("dangling-home");
    std::os::unix::fs::symlink(f.base.join("missing"), &f.home).unwrap();
    let output = f.run(&["x.rs"]);
    assert_warning(&output, "dangling-home");
    assert_matches(output, vec![rule.clone()]);
    assert_matches(f.run(&["--no-user", "x.rs"]), vec![rule]);
}

#[test]
fn user_path_rules_are_relative_to_home() {
    let mut f = Fixture::new();
    // Make the user's home an ancestor of the project.
    f.home = f.base.clone();
    let any_rust = f.auto(&f.home, "any-rust.md", &["**/*.rs"]);
    let project_src = f.auto(&f.home, "project-src.md", &["project/src/**"]);
    // Relative to the home directory, not to the discovery root.
    f.auto(&f.home, "src.md", &["src/**"]);
    let expected = vec![any_rust.clone(), project_src];
    assert_matches(f.run(&["src/main.rs"]), expected.clone());
    // The discovery root does not move them.
    fs::create_dir_all(f.root.join("src")).unwrap();
    assert_matches(f.run(&["--root", "src", "src/main.rs"]), expected);
    assert_matches(f.run(&["lib.rs"]), vec![any_rust]);
}

#[test]
fn floating_user_patterns_match_outside_home() {
    let f = Fixture::new();
    // The fixture's home is a sibling of the project.
    let always = f.rule(&f.home, "always.md", "Always");
    let any_rust = f.auto(&f.home, "any-rust.md", &["**/*.rs"]);
    let bare = f.auto(&f.home, "bare.md", &["*.rs"]);
    // Matched against the absolute path, not the path below the root.
    let absolute = f.auto(&f.home, "absolute.md", &["**/project/src/**"]);
    let negated = f.auto(&f.home, "negated.md", &["**/*.rs", "!**/gen/**"]);
    // Anchored to the home directory, so it cannot match outside it.
    f.auto(&f.home, "anchored.md", &["src/**"]);
    let main = vec![
        always.clone(),
        any_rust.clone(),
        bare.clone(),
        absolute.clone(),
        negated,
    ];
    assert_matches(f.run(&["src/main.rs"]), main.clone());
    fs::create_dir_all(f.root.join("src")).unwrap();
    assert_matches(f.run(&["--root", "src", "src/main.rs"]), main);
    assert_matches(
        f.run(&["src/gen/a.rs"]),
        vec![always, any_rust, bare, absolute],
    );
}

#[test]
fn anchored_user_patterns_warn() {
    let f = Fixture::new();
    let patterns = &["**/*.rs", "!src/gen/**"];
    f.auto(&f.root, "project.md", patterns);
    let output = f.run(&["src/gen/a.rs"]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !stderr.lines().any(|line| line.starts_with("warning:")),
        "stderr: {stderr}"
    );
    assert_matches(output, vec![]);

    let user = f.auto(&f.home, "user.md", patterns);
    let output = f.run(&["src/main.rs"]);
    assert_warning(&output, "!src/gen/**");
    // The negation is about ~/src/gen, so the project's generated code matches.
    let output = f.run(&["src/gen/a.rs"]);
    assert_warning(&output, "anchored");
    assert_matches(output, vec![user]);
}

#[test]
fn user_specificity_is_measured_from_the_root() {
    let mut f = Fixture::new();
    f.home = f.base.clone();
    let user = f.auto(&f.home, "user.md", &["project/src/**"]);
    let rust = f.auto(&f.root, "rust.md", &["**/*.rs"]);
    let api = f.auto(&f.root, "api.md", &["src/api/**"]);
    // `project/src/**` in ~ covers what `src/**` would cover at the root.
    assert_ordered(f.run(&["src/api/a.rs"]), &[rust, user, api]);
}

#[cfg(windows)]
#[test]
fn output_paths_are_not_extended_length_paths() {
    let f = Fixture::new();
    f.rule(&f.root, "rule.md", "Always");
    let paths = stdout_paths(f.run(&["x.rs"]));
    assert!(!paths.is_empty());
    for path in paths {
        assert!(!path.to_string_lossy().starts_with(r"\\?\"), "{path:?}");
    }
}

#[test]
fn only_markdown_files_are_rules() {
    let f = Fixture::new();
    let rule = f.rule(&f.root, "rule.md", "Always");
    f.rule(&f.root, "notes.txt", "Always");
    assert_ordered(f.run(&["x.rs"]), &[rule]);
}

#[test]
fn specificity_ignores_patterns_that_do_not_match() {
    let f = Fixture::new();
    // `src/api/**` does not match `lib/x.rs`, so this rule is only as
    // specific as `**/*.rs`.
    let mixed = f.auto(&f.root, "a-mixed.md", &["**/*.rs", "src/api/**"]);
    let lib = f.auto(&f.root, "b-lib.md", &["lib/**"]);
    assert_ordered(f.run(&["lib/x.rs"]), &[mixed, lib]);
}

#[cfg(unix)]
#[test]
fn target_below_a_file_is_rejected() {
    let f = Fixture::new();
    fs::write(f.root.join("main.rs"), "").unwrap();
    assert_failure(f.run(&["main.rs/x.rs"]), "main.rs/x.rs");
}

#[cfg(target_os = "linux")]
#[test]
fn write_errors_other_than_a_closed_pipe_fail() {
    let f = Fixture::new();
    f.rule(&f.root, "rule.md", "Always");
    let full = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let output = f.command().arg("x.rs").stdout(full).output().unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("command failed"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
