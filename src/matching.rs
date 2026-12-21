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

use agent_rules_tool::parse::parse_rule;
use agent_rules_tool::{Error, LintOptions, Severity, lint_string};
use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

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

/// A file name no specific pattern should match. Matching a directory target
/// as if it held this file asks whether a pattern covers the whole directory
/// (`src/`, `src/**`, `**`), without reading its contents.
const DIRECTORY_PROBE: &str = "\u{FFFD}agent-rules-tool-directory-probe\u{FFFD}";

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
    let root = root.canonicalize().map_err(|err| path_error(&root, err))?;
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
        let mut files = Vec::new();
        self.collect_rule_files(rules_dir, &mut HashSet::new(), &mut files);
        files.sort();
        for path in files {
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
            let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let candidate = (precedence, path);
            let entry = self.matched.entry(key).or_insert_with(|| candidate.clone());
            if candidate > *entry {
                *entry = candidate;
            }
        }
    }

    // Collect Markdown files recursively, following directory symlinks as
    // `lint` does (a shared rules folder is a common setup). Each real
    // directory is read once, so link cycles terminate.
    fn collect_rule_files(
        &mut self,
        directory: &Path,
        visited: &mut HashSet<PathBuf>,
        files: &mut Vec<PathBuf>,
    ) {
        let canonical = match fs::canonicalize(directory) {
            Ok(canonical) => canonical,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return,
            Err(err) => {
                self.skip(describe(directory, err));
                return;
            }
        };
        if !canonical.is_dir() || !visited.insert(canonical) {
            return;
        }
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(err) => {
                self.skip(describe(directory, err));
                return;
            }
        };
        for entry in entries {
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(err) => {
                    self.skip(describe(directory, err));
                    continue;
                }
            };
            if path.is_dir() {
                self.collect_rule_files(&path, visited, files);
            } else if path.extension().is_some_and(|ext| ext == "md") && path.is_file() {
                files.push(path);
            }
        }
    }
}

/// How a rule is activated by file access. Manual rules and discovery drafts
/// have no activation.
enum Activation {
    Always,
    Auto(Box<Patterns>),
}

/// The compiled `paths` of an auto rule.
struct Patterns {
    /// All patterns, which decide whether the rule applies.
    globs: Gitignore,
    /// Only the floating patterns, for targets outside the scope.
    floating: Gitignore,
    /// Each positive pattern on its own, to find the most specific pattern
    /// that matches.
    positives: Vec<Positive>,
}

/// One positive pattern of a rule.
struct Positive {
    glob: Gitignore,
    /// Literal depth, see [`literal_depth`].
    depth: usize,
    /// See [`is_floating`].
    floating: bool,
}

/// A validated rule file, reduced to what matching needs.
struct Rule {
    activation: Option<Activation>,
    priority: i64,
    /// Path patterns tied to the rule's scope rather than floating.
    anchored: Vec<String>,
}

impl Rule {
    /// Read and lint one rule file. Any lint error, or an invalid glob even in
    /// an inactive rule, makes the rule unusable; the error is the warning to
    /// report for it.
    fn load(path: &Path) -> Result<Self, String> {
        let content = fs::read_to_string(path).map_err(|err| describe(path, err))?;
        let options = LintOptions {
            filename_hint: path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string),
            ..Default::default()
        };
        let report = lint_string(&content, &options).map_err(|err| describe(path, err))?;
        let errors = report
            .violations
            .iter()
            .filter(|v| v.severity == Severity::Error)
            .map(|v| format!("{}: {} ({})", v.field, v.message, v.spec_ref))
            .collect::<Vec<_>>();
        if !errors.is_empty() {
            return Err(describe(path, errors.join("; ")));
        }

        let frontmatter = parse_rule(&content)
            .map_err(|err| describe(path, err))?
            .frontmatter;
        let patterns: Vec<&str> = frontmatter
            .get("paths")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .map(|pattern| pattern.as_str().expect("validated by embedded schema"))
            .collect();
        let compile = |patterns: &[&str]| {
            let mut builder = GitignoreBuilder::new(".");
            builder.allow_unclosed_class(false);
            for pattern in patterns {
                builder
                    .add_line(Some(path.to_path_buf()), pattern)
                    .map_err(|err| describe(path, err))?;
            }
            builder.build().map_err(|err| describe(path, err))
        };
        let globs = compile(&patterns)?;
        let (floating, anchored): (Vec<&str>, Vec<&str>) =
            patterns.iter().partition(|pattern| is_floating(pattern));
        let floating = compile(&floating)?;
        let positives = patterns
            .iter()
            .filter(|pattern| !pattern.starts_with('!'))
            .map(|pattern| {
                Ok(Positive {
                    glob: compile(&[pattern])?,
                    depth: literal_depth(pattern),
                    floating: is_floating(pattern),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;

        let discovery = frontmatter
            .get("discovery")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let trigger = frontmatter
            .get("trigger")
            .and_then(|v| v.as_str())
            .unwrap_or("always");
        let activation = match trigger {
            _ if discovery => None,
            "always" => Some(Activation::Always),
            "auto" => Some(Activation::Auto(Box::new(Patterns {
                globs,
                floating,
                positives,
            }))),
            _ => None,
        };
        // The schema's "integer" also admits whole floats such as `5.0`.
        let priority = frontmatter
            .get("priority")
            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
            .unwrap_or(0);
        let anchored = match activation {
            Some(Activation::Auto(_)) => anchored.into_iter().map(str::to_string).collect(),
            _ => Vec::new(),
        };
        Ok(Self {
            activation,
            priority,
            anchored,
        })
    }

    /// The literal depth, relative to the rule's scope, of the most specific
    /// pattern selecting any of the targets, or `None` when the rule applies
    /// to none of them. Always rules cover the whole scope: depth 0.
    fn literal_depth(&self, scope: &Path, targets: &[&Target]) -> Option<usize> {
        match self.activation.as_ref()? {
            Activation::Always => Some(0),
            Activation::Auto(patterns) => targets
                .iter()
                .filter_map(|target| {
                    // Only the user scope has targets outside it. There,
                    // floating patterns match the absolute path and anchored
                    // ones cannot match.
                    let (relative, globs, inside) = match target.path.strip_prefix(scope) {
                        Ok(relative) => (relative.to_path_buf(), &patterns.globs, true),
                        Err(_) => (
                            target
                                .path
                                .components()
                                .filter(|c| matches!(c, Component::Normal(_)))
                                .collect(),
                            &patterns.floating,
                            false,
                        ),
                    };
                    // A directory target is matched as a file inside it, so
                    // only patterns covering the directory apply; its
                    // contents are never read.
                    let file = if target.is_dir {
                        relative.join(DIRECTORY_PROBE)
                    } else {
                        relative
                    };
                    applies(globs, &file).then(|| {
                        patterns
                            .positives
                            .iter()
                            .filter(|p| (inside || p.floating) && applies(&p.glob, &file))
                            .map(|p| p.depth)
                            .max()
                            .unwrap_or(0)
                    })
                })
                .max(),
        }
    }
}

// The nearest decision wins: the path itself first, then its parent
// directories, so `generated/` covers `generated/a.rs` while a later
// `!generated/keep.rs` or `!src/gen/**` still excludes those files. This
// differs from Git, where an excluded directory cannot be re-included, but
// matches the spec's intent that rules apply to the files their patterns
// select.
fn applies(globs: &Gitignore, file: &Path) -> bool {
    for candidate in file.ancestors() {
        if candidate.as_os_str().is_empty() {
            break;
        }
        // Everything above the file itself is a directory.
        match globs.matched(candidate, candidate != file) {
            Match::Ignore(_) => return true,
            Match::Whitelist(_) => return false,
            Match::None => {}
        }
    }
    false
}

// Gitignore: a pattern without a slash (a trailing one aside), or one
// starting with `**/`, matches in any directory; any other slash anchors it
// to the directory holding the rules.
fn is_floating(pattern: &str) -> bool {
    let pattern = pattern.strip_prefix('!').unwrap_or(pattern);
    let pattern = pattern.strip_suffix('/').unwrap_or(pattern);
    pattern.starts_with("**/") || !pattern.contains('/')
}

// RFC: "more specific path wins (`src/api/auth/**` beats `src/**`)". Measure
// it as the number of leading path segments without glob syntax.
fn literal_depth(pattern: &str) -> usize {
    pattern
        .trim_start_matches('/')
        .trim_end_matches('/')
        .split('/')
        .take_while(|segment| !segment.is_empty() && !segment.contains(['*', '?', '[', '{', '\\']))
        .count()
}
