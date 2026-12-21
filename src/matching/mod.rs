//! Discover and match scoped rules for the CLI without traversing the project.
//!
//! Rule directories are found by walking up from each target, the way Claude
//! Code loads `.claude/rules/` and AGENTS.md picks the closest file: descendant
//! scopes below the discovery root, the root itself, and ancestors above it
//! (stopping before the filesystem root). `~/.agents/rules/` always holds
//! user-level rules and is never read as an ancestor, a descendant or the
//! root scope; only `Scopes::user` controls it. Every scope's patterns,
//! the user scope's included, are relative to the directory holding its
//! `.agents/`; floating user-level patterns also match the absolute paths of
//! targets outside the home directory.

mod rule;

use agent_rules_tool::Error;
use rule::Rule;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;

/// Which rule scopes take part in a match.
pub(super) struct Scopes<'a> {
    /// The user's home directory, whose `.agents/rules/` holds user-level rules.
    pub home: Option<&'a Path>,
    /// Read user-level rules from the home directory.
    pub user: bool,
    /// Read scopes below the discovery root, between it and each target.
    pub descendants: bool,
    /// Read scopes above the discovery root.
    pub ancestors: bool,
}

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

/// Conflict precedence from the agent-rules-spec RFC ("When rules conflict"):
/// higher `priority`, then the more specific path, then the rule closer to
/// the working directory. Fields are compared in declaration order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Precedence {
    priority: i64,
    specificity: usize,
    proximity: usize,
}

/// The outcome of a match.
pub(super) struct Matches {
    /// Applicable rules, ordered from lowest to highest precedence, so the
    /// rule that wins a conflict is read last.
    pub rules: Vec<PathBuf>,
    /// One message per rule file or rule directory that could not be used.
    /// A broken rule is skipped rather than failing the whole match, so one
    /// bad file (say, in an ancestor directory) cannot hide every other rule.
    pub warnings: Vec<String>,
}

/// Match rules for caller-provided absolute paths without consulting the
/// process environment or writing command output.
///
/// Errors are reserved for invalid input: a bad root or target.
pub(super) fn match_paths(
    root: &Path,
    scopes: &Scopes<'_>,
    paths: &[PathBuf],
) -> Result<Matches, Error> {
    let root = resolve_path(root)?;
    if !root.is_dir() {
        return Err(Error::InvalidInput(format!(
            "discovery root is not a directory: {}",
            root.display()
        )));
    }
    let root = dunce::canonicalize(&root).map_err(|err| path_error(&root, err))?;
    let targets = paths
        .iter()
        .map(|path| {
            // `newdir/` names a directory even before it exists.
            let names_dir = path
                .as_os_str()
                .to_string_lossy()
                .ends_with(std::path::is_separator);
            let path = resolve_path(path)?;
            if !path.starts_with(&root) {
                return Err(Error::InvalidInput(format!(
                    "target is outside discovery root: {} (pass --root)",
                    path.display()
                )));
            }
            Ok(Target {
                is_dir: names_dir || path.is_dir(),
                path,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let mut found = Found::default();
    let home = match scopes.home.map(resolve_path).transpose() {
        Ok(home) => home,
        Err(err) => {
            if scopes.user {
                found.skip(format!("user-level rules: {err}"));
            }
            None
        }
    };
    let root_depth = root.components().count() as isize;
    if let Some(home) = home.as_deref().filter(|_| scopes.user) {
        // User-level patterns are relative to the home directory, like any
        // scope's. Floating patterns (`*.rs`, `**/*.rs`) also match targets
        // outside it, against their absolute path. Always rules apply to
        // every target.
        let all_targets: Vec<_> = targets.iter().collect();
        let offset = home.components().count() as isize - root_depth;
        found.scan(&home.join(".agents/rules"), home, offset, 0, &all_targets);
    }

    // Each rule directory is read once, for every target it is an ancestor of.
    let mut project_scopes: BTreeMap<PathBuf, Vec<&Target>> = BTreeMap::new();
    for target in &targets {
        for scope in target.containing_dir().ancestors() {
            let include = if scope == root {
                true
            } else if scope.starts_with(&root) {
                scopes.descendants
            } else {
                // As Claude Code does for CLAUDE.md, skip the filesystem root.
                scopes.ancestors && scope.parent().is_some()
            };
            if include && Some(scope) != home.as_deref() {
                project_scopes
                    .entry(scope.to_path_buf())
                    .or_default()
                    .push(target);
            }
        }
    }
    for (scope, scoped_targets) in project_scopes {
        // Deeper scopes are closer to the working directory. User-level rules
        // (proximity 0) come before every project scope.
        let depth = scope.components().count();
        // Negative for ancestors, positive for descendants.
        let offset = depth as isize - root_depth;
        found.scan(
            &scope.join(".agents/rules"),
            &scope,
            offset,
            1 + depth,
            &scoped_targets,
        );
    }

    let mut ordered: Vec<_> = found.matched.into_values().collect();
    ordered.sort();
    Ok(Matches {
        rules: ordered.into_iter().map(|(_, path)| path).collect(),
        warnings: found.warnings,
    })
}

// Resolve relative paths and existing symlinks, retaining nonexistent suffixes.
// Canonicalizing existing components also prevents symlink escapes from root.
// `dunce` keeps Windows paths in their plain form rather than `\\?\C:\...`.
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
                match dunce::canonicalize(&resolved) {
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

fn describe(path: &Path, err: impl std::fmt::Display) -> String {
    format!("{}: {err}", path.display())
}

fn path_error(path: &Path, err: impl std::fmt::Display) -> Error {
    Error::InvalidInput(describe(path, err))
}

/// Matched rules and warnings, accumulated across scopes.
#[derive(Default)]
struct Found {
    /// Keyed by canonical path, so a rule reached through several symlinks is
    /// listed once, under the path with the highest precedence.
    matched: BTreeMap<PathBuf, (Precedence, PathBuf)>,
    warnings: Vec<String>,
}

impl Found {
    /// Warn about something that could not be used.
    fn skip(&mut self, warning: String) {
        self.warnings.push(format!("skipping {warning}"));
    }

    /// Match every rule in one rule directory against the targets in its scope.
    ///
    /// `offset` is the scope's depth relative to the discovery root, so that
    /// specificity is measured from the root whichever scope a rule is in.
    fn scan(
        &mut self,
        rules_dir: &Path,
        scope: &Path,
        offset: isize,
        proximity: usize,
        targets: &[&Target],
    ) {
        for path in self.collect_rule_files(rules_dir) {
            let rule = match Rule::load(&path) {
                Ok(rule) => rule,
                Err(warning) => {
                    self.skip(warning);
                    continue;
                }
            };
            // Proximity 0 is the user scope, where an anchored pattern only
            // selects files under the home directory.
            if proximity == 0 {
                for pattern in &rule.anchored {
                    self.warnings.push(describe(
                        &path,
                        format!(
                            "pattern `{pattern}` is anchored to the home directory; \
                             start it with `**/` to match anywhere"
                        ),
                    ));
                }
            }
            let Some(depth) = rule.literal_depth(scope, targets) else {
                continue;
            };
            // Clamp at zero: no rule is less specific than one covering the
            // whole project, so user-level rules still sort first.
            let specificity = (offset + depth as isize).max(0) as usize;
            let precedence = Precedence {
                priority: rule.priority,
                specificity,
                proximity,
            };
            let key = dunce::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let candidate = (precedence, path);
            let entry = self.matched.entry(key).or_insert_with(|| candidate.clone());
            // On a tie, the shortest path is the most direct one.
            let shorter = candidate.1.components().count() < entry.1.components().count();
            if candidate.0 > entry.0 || (candidate.0 == entry.0 && shorter) {
                *entry = candidate;
            }
        }
    }

    // Collect Markdown files recursively, following directory symlinks as
    // `lint` does (a shared rules folder is a common setup). A link back to
    // an enclosing directory is not followed again.
    fn collect_rule_files(&mut self, directory: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for entry in WalkDir::new(directory).follow_links(true) {
            match entry {
                Ok(entry) => {
                    let path = entry.path();
                    if entry.file_type().is_file() && path.extension().is_some_and(|e| e == "md") {
                        files.push(entry.into_path());
                    }
                }
                // The directory a link loops back to is already being walked.
                Err(err) if err.loop_ancestor().is_some() => {}
                // No rule directory means no rules, and a dangling link holds
                // none either.
                Err(err)
                    if err.io_error().map(io::Error::kind) == Some(io::ErrorKind::NotFound) => {}
                Err(err) => self.skip(err.to_string()),
            }
        }
        files.sort();
        files
    }
}
