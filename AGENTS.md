# AGENTS.md

This repository implements **agent-rules-tool**, a CLI and library for
linting and migrating AI agent rule files per
[agent-rules-spec](https://github.com/rameshsunkara/agent-rules-spec).

## Vendored spec

Vendored [agent-rules-spec](https://github.com/rameshsunkara/agent-rules-spec) artifacts
live under `spec/`. Provenance is recorded in [`spec/index.yaml`](spec/index.yaml)
— use its `commit` and `files` fields as the source of truth for the pinned
upstream revision and vendored file manifest.

## Module map

| Module | Purpose |
|--------|---------|
| `spec.rs` | Spec URLs, embedded schema, constants |
| `parse.rs` | Markdown + YAML frontmatter parsing |
| `schema.rs` | JSON Schema validation via `jsonschema` |
| `lint.rs` | Lint orchestration and RFC semantic checks |
| `report.rs` | YAML report serialization (`serde-saphyr`) |
| `format.rs` | `RuleFormat` enum and auto-detection |
| `migrate.rs` | Per-tool field mapping and migration validation |
| `discover.rs` | Known tool directory table |
| `matching/` | CLI-only scoped rule discovery (`mod.rs`) and rule pattern matching (`rule.rs`) |
| `walk.rs` | Recursive rule file discovery |
| `io.rs` | Safe atomic file writes |
| `cli.rs` | `clap` CLI definitions |
| `main.rs` | Async entrypoint (`tokio`) with `tracing` |

## Conventions

* Every lint violation carries a `spec_ref` citing the RFC or schema.
* Use `tracing` (`error!`, `warn!`, `info!`) for diagnostics in the CLI.
  Tracing writes to stderr, keeping stdout for command output. Exception:
  `main.rs` prints command failures and `match` warnings with `eprintln!`,
  so they stay visible when tracing is filtered out (`RUST_LOG=off`).
* Library APIs accept strings; file I/O is CLI-only.
* Default lint target: `.agents/rules/`. Default migrate output: `.agents/rules/`.
* Do not overwrite output files without `--force`.
* Refresh vendored spec: see [docs/maintenance.md](docs/maintenance.md).

## Git workflow

Keep feature branches a **linear extension** of `main`. Divergence is usually
parallel commits with the same content, not different file edits.

### Starting work

```bash
git fetch origin
git switch -c <branch> origin/main
```

Always branch from `origin/main`, not a stale local `main`.

**Syncing with `main`**

* Prefer **`git rebase origin/main`** (or reset to `origin/main` and
  cherry-pick feature commits).
* Do **not** `git merge origin/main` on a feature branch unless the user
  explicitly asks for a merge commit.

### Before push

```bash
git fetch origin
git rebase origin/main
```

### Diagnose graph vs content drift

```bash
git log --oneline origin/main..HEAD   # commits only on your branch
git diff origin/main...HEAD           # actual file changes
```

Many commits with a small diff means the branch forked or re-did work already
on `main` — rebase or cherry-pick instead of merging.

## Documentation (`docs/`)

Long-form guides live under [`docs/`](docs/). This list will grow — after any
change, **check whether an existing doc covers the topic** and update it when
behavior, commands, or maintainer workflow changed.

| Doc | Topics covered — review when you change… |
|-----|------------------------------------------|
| [`maintenance.md`](docs/maintenance.md) | Vendored `spec/`, `cargo xtask spec-update`, `check-spec` workflow |
| [`releases.md`](docs/releases.md) | release-plz, crates.io publishing, release workflow on `main` |
| [`third-party-specs.md`](docs/third-party-specs.md) | External agent rule formats, migration sources, doc links |

When adding a new concern that maintainers or contributors need to read later,
prefer a new `docs/<topic>.md` (and link it here) over duplicating detail in
`AGENTS.md` or the README.

**TODO (remove at `0.1.0`):** [`README.md`](README.md) Install uses
`cargo install agent-rules-tool --version '^0.1.0-rc'` while only pre-releases
are on crates.io. Once **`0.1.0`** is published, simplify to plain
`cargo install agent-rules-tool` and delete this note.

## Agent rules

Structured rules for this repo live in [`.agents/rules/`](.agents/rules/).
Agents **must follow these rules** when making changes, **even if the tool
does not natively load [agent-rules-spec](https://github.com/rameshsunkara/agent-rules-spec)**
(Cursor rules, plain AGENTS.md-only agents, etc.).

| Rule | Applies when | Action |
|------|--------------|--------|
| `rust-quality` | `**/*.rs` changes | fmt → clippy → lint rules → test → rustdoc |
| `markdown-quality` | `**/*.md` changes | `rumdl check .` |
| `agent-rules-lint` | `.agents/rules/**` changes | rumdl → `cargo run … lint` (see rule for fallback) |
| `workflow-sync` | CI/config paths (see rule) | keep `.github/workflows/` aligned with quality rules and `.rumdl.toml` |

## CI

Pull-request gates live in [`.github/workflows/ci.yml`](.github/workflows/ci.yml):
path-aware jobs (via `dorny/paths-filter`) share one workflow so skipped jobs
still satisfy required checks. Required status check names on `main`:

* `CI (ubuntu-latest)` — Rust fmt, clippy, rule lint, tests, rustdoc, publish
  dry-run, audit
* `CI (macos-latest)` — same Rust pipeline on macOS
* `CI (windows-latest)` — same Rust pipeline on Windows (required; we ship
  Windows release binaries)
* `Markdown Hygiene` — rumdl when `**/*.md` or `.rumdl.toml` changes
* `Check Spec` — `cargo xtask spec-update check` when vendored spec paths change

Post-merge / maintainer workflows (not MR gates): [`check-spec.yml`](.github/workflows/check-spec.yml)
(weekly drift), [`release-plz.yml`](.github/workflows/release-plz.yml) (releases).
See [`.agents/rules/workflow-sync.md`](.agents/rules/workflow-sync.md) when editing CI.

### New workflows and third-party actions

This repository uses **Allow select actions** (not all of GitHub Marketplace).
Do **not** add a workflow file, job, or new `uses:` action without following
this process:

1. **Confirm with the user** before you add or change anything under
   `.github/workflows/`, or before you pin a third-party action not already
   listed in [`.agents/rules/workflow-sync.md`](.agents/rules/workflow-sync.md).

2. The **user must confirm with the project maintainer** before the change
   lands. If the user is the maintainer, skip this step — but still follow
   steps 3–4 and 5.

3. **Verify the latest version**: check the upstream repo releases/tags (or
   action major) and pick a current pin. Prefer Node 24–compatible actions
   when GitHub warns about Node 20 deprecation.

4. **Confirm it is safe to include**: pin a tag or full commit SHA (not
   `@main`), use a trustworthy publisher, grant minimal job permissions, and
   note any supply-chain or runtime concerns for the user.

5. **Allowed actions list**: updating the repo allowlist (Settings → Actions →
   **Allow select actions**, or `gh api …/selected-actions`) and the pattern
   list in `workflow-sync.md` requires **explicit user approval even when the
   user is the maintainer**. Agents must not change allowlist settings on their
   own.

   **Not implicit approval:** a user report that CI or release workflows are
   failing, asking you to debug, or saying "fix it" does **not** authorize
   allowlist or workflow changes. Stop after diagnosis, propose the exact pins
   or workflow edits, and wait for an explicit yes before applying them.

Current allowed patterns live in [`workflow-sync.md`](.agents/rules/workflow-sync.md).

For rule linting: if `cargo run` fails, alert the user that the dev path is
broken; if the installed binary is also unavailable, alert the user that
neither path works.
