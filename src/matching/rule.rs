//! Rule files and their `paths` patterns, reduced to what matching needs.

use super::{Target, describe};
use agent_rules_tool::parse::parse_rule;
use agent_rules_tool::{LintOptions, Severity, lint_string};
use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::fs;
use std::path::{Component, Path};

/// A file name no specific pattern should match. Matching a directory target
/// as if it held this file asks whether a pattern covers the whole directory
/// (`src/`, `src/**`, `**`), without reading its contents.
const DIRECTORY_PROBE: &str = "\u{FFFD}agent-rules-tool-directory-probe\u{FFFD}";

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
pub(super) struct Rule {
    activation: Option<Activation>,
    pub(super) priority: i64,
    /// Path patterns tied to the rule's scope rather than floating.
    pub(super) anchored: Vec<String>,
}

impl Rule {
    /// Read and lint one rule file. Any lint error, or an invalid glob even in
    /// an inactive rule, makes the rule unusable; the error is the warning to
    /// report for it.
    pub(super) fn load(path: &Path) -> Result<Self, String> {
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
    pub(super) fn literal_depth(&self, scope: &Path, targets: &[&Target]) -> Option<usize> {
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
