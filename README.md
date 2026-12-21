# agent-rules-tool

> [!IMPORTANT]
> Initial tool scaffolding.

> [!WARNING]
> Clanker generated code.

Lint and migrate AI agent rule files using the
[agent-rules-spec](https://github.com/rameshsunkara/agent-rules-spec)
structured rules format.

* **RFC:** [RFC.md](https://github.com/rameshsunkara/agent-rules-spec/blob/main/RFC.md)
* **Schema:** [agent-rule.schema.json](https://github.com/rameshsunkara/agent-rules-spec/blob/main/schema/agent-rule.schema.json)
* **Mappings:** [compatibility/mapping.md](https://github.com/rameshsunkara/agent-rules-spec/blob/main/compatibility/mapping.md)

## Install

From [crates.io](https://crates.io/crates/agent-rules-tool):

```bash
cargo install agent-rules-tool --version '^0.1.0-rc'
```

That tracks the latest `0.1` pre-release during the RC cycle and will resolve
to `0.1.0` once it is published. After stable `0.1.0`, plain
`cargo install agent-rules-tool` also works.

From this repository:

```bash
cargo install --path .
```

Or build locally:

```bash
cargo build --release
```

Pre-built binaries for tagged releases are on
[GitHub Releases](https://github.com/canardleteer/agent-rules-tool/releases).

## CLI

### Lint

By default, lints all `*.md` files under `.agents/rules/`:

```bash
agent-rules-tool lint
agent-rules-tool lint -d path/to/rules
agent-rules-tool lint -i path/to/rule.md
agent-rules-tool lint --severity warn --report report.yaml
```

* `--severity error` (default): exit `1` if any error-level violation is found
* `--severity warn`: exit `1` on warnings or errors
* `--report`: write a YAML report (aggregate for directory mode,
  single-file for `-i`)
* `discovery: true` is valid schema; lint emits a warning (draft seeking
  agentic guidance). Missing `paths`/`keywords` on `trigger: auto` is a
  warning in discovery mode and an error once the rule is finalized.

### Match

List the absolute paths of rules applicable to one or more files or directories:

```bash
agent-rules-tool match .
agent-rules-tool match src/main.rs src/lib.rs
agent-rules-tool match --no-user src/main.rs
agent-rules-tool match --root /path/to/project /path/to/project
```

* `--root`: discovery root (defaults to the current working directory).
  Relative targets are still resolved from the current working directory.
* `--no-user`: skip user-level rules in `~/.agents/rules/`.
* `--no-descendants` (alias `--no-nested`): skip rule directories below the
  root; root rules still apply.
* `--no-ancestors`: skip rule directories above the root.

`~/.agents/rules/` always holds user-level rules, and only `--no-user`
controls it. So with a project under `~`, `--no-ancestors`
still applies your user-level rules; and when the root is your home
directory itself, `--no-user` skips its rules even though it is the root.

For each target, the command walks up from the target's directory and
reads `.agents/rules/` in every directory on the way, the way Claude Code
loads `.claude/rules/`: descendant directories below the root, the root itself,
and ancestors above it, stopping before the filesystem root. Your home
directory is never read as an ancestor, a descendant or the root (see
`--no-user`).
Markdown files are read recursively inside each rule directory, following
symlinked folders. Nothing else in the project is traversed. New paths are
supported; end a new directory with `/` (`newdir/`). Targets must be within
the discovery root.

Rules with `trigger: always` (including missing triggers) apply within
their scope. Rules with `trigger: auto` apply on Gitignore-style path
matches relative to the directory that holds their `.agents/`. For
user-level rules that is your home directory, and floating patterns
(no slash except a trailing one, or a leading `**/`: `*.rs`, `**/*.rs`,
`target/`) also match the absolute path of files outside `~`, so they work
in any workspace. Anchored user-level patterns such as `src/**` or
`!src/gen/**` only select files under `~`, so each one gets a
`warning:` line; start it with `**/` to match anywhere. The closest decision
wins: `!src/gen/**` excludes files that `src/**` includes. A directory target
matches the patterns that match any file directly inside it (`src/`,
`src/**`, `src/*`); its contents are never read, so negations below it, such
as `!src/gen/**`, are not taken into account.
Manual rules and discovery drafts are excluded; keywords are not evaluated.

Results are deduplicated (a rule reached through several symlinks is listed
once), one absolute rule path per line on stdout, ordered from lowest to
highest precedence per the spec's conflict rules: `priority`, then the more
specific path, then closeness to the target, with user-level rules first;
remaining ties are ordered by path.
Specificity counts the literal leading path segments of the most specific
matching pattern, measured from the root wherever the rule lives: `src/**`
at the root and `**` in `src/.agents/rules/` are equally specific. When
rules conflict, the last one wins. No matches is successful with empty
stdout. A rule that cannot be read, fails linting or
has an invalid pattern is skipped with a `warning:` line on stderr, so one
broken file (for example in an ancestor directory) does not hide every other
rule. An invalid root or target fails the command with no output.

#### Agent integration

Add this instruction to your `AGENTS.md`:

```markdown
Before working with any file, run
`agent-rules-tool match --root <your workspace root>`
with the relevant file paths. Read and apply the returned
rule files whose contents are not already in your context.
If it prints warnings, pass them on to the user.
```

Passing `--root` makes the result independent of where the agent's shell
happens to be: rule directories below the workspace root are found, and
targets anywhere in the workspace are accepted.

### Migrate

By default, scans known tool-native rule directories and writes canonical
rules to `.agents/rules/`:

```bash
agent-rules-tool migrate auto
agent-rules-tool migrate cursor -d .cursor/rules
agent-rules-tool migrate auto -i .cursor/rules/api.mdc -o .agents/rules/api.md
agent-rules-tool migrate agents --to cursor -d .agents/rules
agent-rules-tool migrate auto --force
```

Unknown frontmatter keys error with a link to file an issue on
[agent-rules-spec](https://github.com/rameshsunkara/agent-rules-spec/issues).
Lossy or ambiguous field mappings emit warnings. Native model-judgment
modes (Cursor Apply Intelligently, Windsurf `model_decision`, Copilot
on-demand, JetBrains By model decision) import as `trigger: auto` with
`discovery: true`, and export back to that native shape.

* `<type>`: source format (`agents`, `cursor`, `windsurf`, `copilot`,
  `cline`, `claude`, `jetbrains`, `amazonq`, or `auto`)
* `--to`: target format (default: `agents`)
* `-o`: output directory (dir mode) or file (`-i` mode)
* `--force`: overwrite existing output files

Output directories are created automatically. Existing files are not
overwritten unless `--force` is set.

## Third-party specifications

Native rule formats and documentation links for each supported agent. See
[docs/third-party-specs.md](docs/third-party-specs.md).

## Releases

Published to [crates.io/crates/agent-rules-tool](https://crates.io/crates/agent-rules-tool)
via [release-plz](https://release-plz.dev/) on merge to `main`. See
[docs/releases.md](docs/releases.md) for the release workflow.

## Maintaining vendored spec

See [docs/maintenance.md](docs/maintenance.md).

## Library

```rust
use agent_rules_tool::{lint_string, migrate_string, LintOptions, MigrateOptions};
use agent_rules_tool::format::RuleFormat;

let content = std::fs::read_to_string("rule.md")?;
let report = lint_string(&content, &LintOptions::default())?;

let migrated = migrate_string(
    &content,
    &MigrateOptions {
        from: RuleFormat::Cursor,
        to: RuleFormat::Agents,
        ..Default::default()
    },
)?;
for warning in &migrated.warnings {
    eprintln!("{}: {}", warning.field.as_deref().unwrap_or("-"), warning.message);
}
```

## Credits

This tool implements the [agent-rules-spec](https://github.com/rameshsunkara/agent-rules-spec)
structured rules format. The specification was authored by
[Ram](https://github.com/rameshsunkara).
