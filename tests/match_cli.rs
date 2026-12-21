use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("project");
        let home = base.join("home");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&home).unwrap();
        Self {
            _temp: temp,
            root,
            home,
        }
    }

    fn rule(&self, scope: &Path, name: &str, content: &str) -> PathBuf {
        let path = scope.join(".agents/rules").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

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

fn assert_matches(output: Output, mut expected: Vec<PathBuf>) {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The existing Clap dev dependency enables debug logging on stderr.
    // Stdout, not those diagnostics, is the machine-readable match result.
    expected.sort();
    let expected: String = expected
        .iter()
        .map(|path| format!("{}\n", path.display()))
        .collect();
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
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
    let global = f.rule(
        &f.home,
        "global.md",
        "---\ntrigger: auto\npaths: [\"src/**\"]\n---\n",
    );
    let root = f.rule(&f.root, "sub/root.md", "Always");
    let rust = f.rule(
        &f.root,
        "rust.md",
        "---\ntrigger: auto\npaths: [\"**/*.rs\"]\n---\n",
    );
    let nested = f.rule(
        &f.root.join("src"),
        "nested.md",
        "---\ntrigger: auto\npaths: [\"/main.rs\"]\n---\n",
    );
    let sibling = f.rule(&f.root.join("other"), "sibling.md", "Always");
    // All paths may be nonexistent; nested patterns are relative to their own scope.
    assert_matches(
        f.run(&["src/main.rs", "src/lib.rs", "src/main.rs"]),
        vec![global.clone(), root.clone(), rust.clone(), nested.clone()],
    );
    assert_matches(
        f.run(&["--no-global", "src/main.rs", "other/a.txt"]),
        vec![root.clone(), rust.clone(), nested.clone(), sibling],
    );
    assert_matches(
        f.run(&["--no-nested", "src/main.rs"]),
        vec![global, root.clone(), rust.clone()],
    );
    assert_matches(
        f.run(&["--no-global", "--no-nested", "src/main.rs"]),
        vec![root, rust],
    );
}

#[test]
fn directory_targets_are_not_recursive_project_scans() {
    let f = Fixture::new();
    let root = f.rule(&f.root, "always.md", "Always");
    let directory = f.rule(
        &f.root,
        "dir.md",
        "---\ntrigger: auto\npaths: [\"src/\"]\n---\n",
    );
    let local = f.rule(&f.root.join("src"), "local.md", "Always");
    f.rule(
        &f.root,
        "rust.md",
        "---\ntrigger: auto\npaths: [\"**/*.rs\"]\n---\n",
    );
    f.rule(
        &f.root.join("src/deep"),
        "invalid.md",
        "---\ntrigger: invalid\n---\n",
    );
    fs::write(f.root.join("src/main.rs"), "").unwrap();
    assert_matches(f.run(&["."]), vec![root.clone()]);
    assert_matches(
        f.run(&["src"]),
        vec![root.clone(), directory.clone(), local.clone()],
    );
    assert_matches(f.run(&["src/main.txt"]), vec![root, directory, local]);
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
    let basename = f.rule(
        &f.root,
        "basename.md",
        "---\ntrigger: auto\npaths: [\"*.rs\", \"!test.rs\"]\n---\n",
    );
    let anchored = f.rule(
        &f.root,
        "anchored.md",
        "---\ntrigger: auto\npaths: [\"/main.rs\"]\n---\n",
    );
    let directory = f.rule(
        &f.root,
        "dir.md",
        "---\ntrigger: auto\npaths: [\"generated/\", \"!generated/file.rs\"]\n---\n",
    );
    let nested = f.rule(
        &f.root,
        "nested.md",
        "---\ntrigger: auto\npaths: [\"src/**/file?.[rt]s\"]\n---\n",
    );
    assert_matches(f.run(&["main.rs"]), vec![basename.clone(), anchored]);
    assert_matches(f.run(&["src/main.rs"]), vec![basename.clone()]);
    assert_matches(f.run(&["src/test.rs"]), vec![]);
    assert_matches(
        f.run(&["generated/file.rs"]),
        vec![basename.clone(), directory],
    );
    assert_matches(f.run(&["src/deep/file1.rs"]), vec![basename, nested]);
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
fn malformed_rule_or_glob_is_atomic() {
    let f = Fixture::new();
    f.rule(&f.root, "a-good.md", "Always");
    let invalid = f.rule(&f.root, "z-bad.md", "---\ntrigger: unknown\n---\n");
    assert_failure(f.run(&["."]), "z-bad.md");
    let without_logging = f
        .command()
        .env("RUST_LOG", "off")
        .arg(".")
        .output()
        .unwrap();
    assert_failure(without_logging, "z-bad.md");
    fs::write(&invalid, "---\ntrigger: auto\npaths: ['broken[']\n---\n").unwrap();
    assert_failure(f.run(&["."]), "z-bad.md");
    fs::write(&invalid, "---\ntrigger: [\n---\n").unwrap();
    assert_failure(f.run(&["."]), "z-bad.md");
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
