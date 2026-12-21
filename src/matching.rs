//! Discover and match scoped rules for the CLI without traversing the project.

use agent_rules_tool::parse::parse_rule;
use agent_rules_tool::{Error, LintOptions, Severity, lint_string};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

struct Target {
    path: PathBuf,
    is_dir: bool,
}

impl Target {
    fn containing_dir(&self) -> &Path {
        if self.is_dir {
            &self.path
        } else {
            self.path.parent().expect("target file has a parent")
        }
    }
}

pub(super) fn run(
    root: Option<&Path>,
    no_global: bool,
    no_nested: bool,
    paths: &[PathBuf],
) -> Result<u8, Error> {
    let cwd = env::current_dir()?;
    let root = resolve_path(&cwd.join(root.unwrap_or(&cwd)))?;
    if !root.is_dir() {
        return Err(Error::InvalidInput(format!(
            "discovery root is not a directory: {}",
            root.display()
        )));
    }
    let root = root.canonicalize().map_err(|err| path_error(&root, err))?;
    let targets = paths
        .iter()
        .map(|path| {
            let path = resolve_path(&cwd.join(path))?;
            if !path.starts_with(&root) {
                return Err(Error::InvalidInput(format!(
                    "target is outside discovery root: {}",
                    path.display()
                )));
            }
            Ok(Target {
                is_dir: path.is_dir(),
                path,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;

    let mut matched = BTreeSet::new();
    if !no_global && let Some(home) = env::home_dir() {
        let home = resolve_path(&cwd.join(home))?;
        let global_targets: Vec<_> = targets.iter().collect();
        match_scope(
            &home.join(".agents/rules"),
            &root,
            &global_targets,
            &mut matched,
        )?;
    }

    // Collect only ancestor directories. A nested scope may belong to more
    // than one target, but each rule directory is read once.
    let mut scopes: BTreeMap<PathBuf, Vec<&Target>> = BTreeMap::new();
    for target in &targets {
        scopes.entry(root.clone()).or_default().push(target);
        if !no_nested {
            for scope in target.containing_dir().ancestors() {
                if scope == root {
                    break;
                }
                scopes.entry(scope.to_path_buf()).or_default().push(target);
            }
        }
    }
    for (scope, scoped_targets) in scopes {
        match_scope(
            &scope.join(".agents/rules"),
            &scope,
            &scoped_targets,
            &mut matched,
        )?;
    }

    // Validate every discovered rule before writing any stdout. Emit paths
    // only, in deterministic order, rather than a partial match on failure.
    let mut stdout = io::stdout().lock();
    for path in matched {
        writeln!(stdout, "{}", path.display())?;
    }
    Ok(0)
}

// Resolve relative paths and existing symlinks, retaining nonexistent suffixes.
// Canonicalizing existing components also prevents symlink escapes from root.
fn resolve_path(path: &Path) -> Result<PathBuf, Error> {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                resolved.push(name);
                match fs::canonicalize(&resolved) {
                    Ok(canonical) => resolved = canonical,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        // A broken symlink is not a nonexistent file target:
                        // its eventual destination might be outside the root.
                        if fs::symlink_metadata(&resolved)
                            .is_ok_and(|metadata| metadata.file_type().is_symlink())
                        {
                            return Err(path_error(&resolved, err));
                        }
                    }
                    Err(err) => return Err(path_error(&resolved, err)),
                }
            }
            Component::Prefix(_) | Component::RootDir => resolved.push(component.as_os_str()),
        }
    }
    Ok(resolved)
}

fn path_error(path: &Path, err: impl std::fmt::Display) -> Error {
    Error::InvalidInput(format!("{}: {err}", path.display()))
}

// The scope itself may be a symlink (e.g. a shared dotfiles directory). Do not
// follow directory links inside it: those could leave the rule directory or
// form cycles. Only Markdown files are candidates.
fn rule_files(directory: &Path) -> Result<Vec<PathBuf>, Error> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(path_error(directory, err)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| path_error(directory, err))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|err| path_error(&path, err))?;
        if kind.is_dir() {
            files.extend(rule_files(&path)?);
        } else if path.extension().is_some_and(|ext| ext == "md")
            && (kind.is_file() || kind.is_symlink() && path.is_file())
        {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

fn match_scope(
    rules_dir: &Path,
    scope: &Path,
    targets: &[&Target],
    matched: &mut BTreeSet<PathBuf>,
) -> Result<(), Error> {
    for rule in rule_files(rules_dir)? {
        let content = fs::read_to_string(&rule).map_err(|err| path_error(&rule, err))?;
        let options = LintOptions {
            filename_hint: rule
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string),
            ..Default::default()
        };
        let report = lint_string(&content, &options).map_err(|err| path_error(&rule, err))?;
        let errors = report
            .violations
            .iter()
            .filter(|v| v.severity == Severity::Error)
            .map(|v| format!("{}: {} ({})", v.field, v.message, v.spec_ref))
            .collect::<Vec<_>>();
        if !errors.is_empty() {
            return Err(path_error(&rule, errors.join("; ")));
        }
        let parsed = parse_rule(&content).map_err(|err| path_error(&rule, err))?;
        let frontmatter = &parsed.frontmatter;
        // Compile even patterns in inactive rules: invalid globs are errors,
        // never silently dropped or masked by a trigger.
        let mut builder = GitignoreBuilder::new(".");
        builder.allow_unclosed_class(false);
        if let Some(paths) = frontmatter.get("paths").and_then(|v| v.as_array()) {
            for pattern in paths {
                let pattern = pattern.as_str().expect("validated by embedded schema");
                builder
                    .add_line(Some(rule.clone()), pattern)
                    .map_err(|err| path_error(&rule, err))?;
            }
        }
        let globs = builder.build().map_err(|err| path_error(&rule, err))?;

        let discovery = frontmatter
            .get("discovery")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let trigger = frontmatter
            .get("trigger")
            .and_then(|v| v.as_str())
            .unwrap_or("always");
        if !discovery
            && match trigger {
                "always" => true,
                "auto" => targets.iter().any(|target| {
                    let relative = target
                        .path
                        .strip_prefix(scope)
                        .expect("target is within scope");
                    path_matches(&globs, relative, target.is_dir)
                }),
                _ => false,
            }
        {
            matched.insert(rule);
        }
    }
    Ok(())
}

// Gitignore-style directory patterns also cover files in those directories.
// Check only the target's ancestors, never the contents of a directory target.
// As in Git, an excluded ancestor cannot be undone by a later child negation.
fn path_matches(globs: &Gitignore, relative: &Path, is_dir: bool) -> bool {
    if relative.as_os_str().is_empty() {
        return globs.matched(Path::new("."), is_dir).is_ignore();
    }
    relative.ancestors().any(|path| {
        !path.as_os_str().is_empty() && globs.matched(path, path != relative || is_dir).is_ignore()
    })
}
