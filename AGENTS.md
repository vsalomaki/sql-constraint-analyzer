# sql-constraint-analyzer

A Rust CLI (`sqlca`) that checks Oracle SQL exports for rows violating declared constraints and writes fixed copies,
plus a test-data generator (`sqlca-gen`). One crate: library `sqlca` (`src/lib.rs`), binaries `src/main.rs` and
`src/bin/sqlca-gen.rs`.

Open work is tracked in GitHub issues; the roadmap issue lists the larger features after v1.

## Setup

Once per clone, `make install-hooks` turns on `.githooks/pre-push`, which scans the commits being pushed for secrets
with [gitleaks](https://github.com/gitleaks/gitleaks#installation) (needs it in `PATH`). Skip with
`git push --no-verify`, discouraged. A false positive gets the narrowest allowlist entry in `.gitleaks.toml`.

## Commands

| Command | Does |
|---|---|
| `make install-hooks` | `git config core.hooksPath .githooks` |
| `make lint` | `cargo fmt --check`, `cargo deny check`, `cargo vet --locked`, clippy on all targets and features with `-D warnings` |
| `make test` | `cargo nextest run --all-features` |
| `make fmt` | `cargo fmt` |
| `bacon` | clippy on save; `t` for tests |
| `cargo run -- <args>` | Runs `sqlca` |
| `cargo run -F gen --bin sqlca-gen -- <args>` | Runs the generator; it builds only with the `gen` feature |
| `make fixtures` | Regenerates `tests/fixtures/gen/<dialect>/` from the generator; a test fails until fixtures match the generator, so review the diff and commit it with the generator change |
| `make oracle-check` | Starts Oracle Free in Docker (kept between runs) and checks that Oracle rejects exactly what the manifests expect (the generator's and the planted samples'), and only what `sqlca fix` leaves in its output; see "Ground truth" below |
| `make oracle-stop` | Removes that container |
| `make sqlcl-fixtures` | Rewrites `tests/fixtures/sqlcl/` with Oracle Free and SQLcl in Docker |
| `make sample-fixtures` | Rewrites `tests/fixtures/samples/oracle/` from Oracle's sample schemas at a pinned commit |
| `make sample-sqlcl-fixtures` | Rewrites `tests/fixtures/samples/oracle/sqlcl/`: those schemas loaded into Oracle Free and exported again with SQLcl, in Docker |
| `make perf` | Generates a ~1 GB and a ~2.4 GB export into `gen-out/`, and a smaller one with cascade rows (each reused while its options match), times `sqlca check` (release) on each in both modes and `sqlca fix --out` on each (into a temporary folder in `gen-out/`), and fails unless the findings equal the manifest and fix removes exactly the rows the manifest lists, keeping every other row byte for byte and every other finding; prints wall time, MB/s, peak RSS (Linux only) and fix's time against the check's |

Run `make lint` and `make test` before calling a change done.

## Dialects

Oracle is the only dialect, but nothing outside `src/dialect/` may depend on one. Neutral code (input handling,
catalog, checks, reporting, fixing, the generator's model, rows and plants) never names a dialect.

- `src/dialect/mod.rs` holds `DialectId` and `Rules`: identifier folding and quoting, whether `''` is NULL, `CHAR`
  padding, how partially NULL unique keys compare, deferrable foreign keys. Semantics differ through `Rules`, never
  through `if oracle` in neutral code. Neutral code reaches a dialect only through `DialectId`'s methods
  (`pieces`, `parse`, `evaluate`, `script_includes`, `rules`), each a `match` on the dialect.
- `src/dialect/<name>/` holds the syntax. For Oracle: `split.rs` (script into pieces, on bytes, by SQL\*Plus or
  SQLcl rules: `Runner`, default SQL\*Plus), `lex.rs` (one statement into tokens), and `synth.rs` (the
  generator's DDL, literals, `INSERT` shapes, SQL\*Plus headers, the `COMMIT` after each table's rows, `load.sql`,
  and how many statements each wrote) behind the `synth::Render` trait. `parse.rs` sends each piece to `insert.rs` (`INSERT` rows) or `ddl.rs`
  (`CREATE TABLE`, `ALTER TABLE`, `CREATE INDEX`), both over the token cursor in `cursor.rs`, names it a commit
  (`COMMIT`, and DDL, which Oracle commits around), or names it as skipped; `eval.rs` says what a value expression means. `src/source.rs` holds the neutral `Piece` and `Span` the
  splitter produces, `src/statement.rs` the statements, and `src/value.rs` canonical values.
- `src/catalog.rs` (neutral) builds tables, ordered columns and resolved constraints from the DDL statements. It
  applies every `CREATE TABLE` before the rest, since a version-sorted glob reads `ref_constraints/` before
  `tables/`.
- A planted violation that exists only under some rules (`''` in a NOT NULL column, a partially NULL unique
  duplicate, a deferred FK) is planted only when the dialect's `Rules` make it one.
- Adding a dialect means a new folder, a `DialectId` value, its `Rules` and `Render`, and its fixtures under
  `tests/fixtures/gen/<dialect>/`. Its ground-truth check goes in `scripts/<dialect>/` and
  `src/dialect/<dialect>/check.rs`.

## Conventions

- **Lint exceptions** are `#[expect(lint, reason = "…")]` on the narrowest item. `#[allow]` and reasonless
  exceptions fail the build.
- **Nothing panics or swallows a result unexplained.** Clippy fails on `unwrap`, `expect`, `panic!`,
  `unreachable!`, `todo!`, indexing and slicing, byte-slicing a `str`, `process::exit`, `let _ =` on a `#[must_use]`
  value and a discarded `.ok()`. Prefer the form that can't fail (`get`, `split_once`, iterators, `?`). `#[test]`
  functions may unwrap, expect, panic and index (`clippy.toml`); test helpers need an `#[expect]` with a reason.
- **Output:** findings and listings go to stdout, everything about the run (header, progress, warnings, errors) to
  stderr, both through `Write` handles: `print!`/`eprint!` fail the lint. `main` returns `ExitCode`.
- **Exit codes:** `0` clean, `1` violations found, `2` usage, I/O or fatal errors. clap's usage errors are already 2.
- **Byte offsets are `u64`.** Inputs run to several GB; a single file can pass 4 GiB.
- **Memory grows with key count, not input size.** Stream statements; never read a whole data file into memory.
- **Oracle semantics** (case folding, `''` is NULL, NULL-satisfied FKs, constraint states, a transaction ending at
  `COMMIT` or DDL but not at `ALTER SESSION`; `fix` adding no `COMMIT` where a constraint is deferred) are decided
  rules with tests. `DROP` and `TRUNCATE` stay statements the check doesn't follow and end no transaction for it;
  `ROLLBACK`, `EXIT` and `QUIT` are others it doesn't follow. A change to one changes test expectations on purpose,
  never as a side effect.
- **Unqualified table names** (neutral) mean the default schema when one is given. Else the file's folder's schema
  first (`FolderSchema`: the file's own folder, or the first below the folder all inputs share; named through
  `Rules::folder_schema`), then the only table of that name in any schema. A file in the shared folder has no folder
  schema. A table created twice is a fatal error, never a choice between two definitions.
- **Run order** (neutral): a `--script` include runs its file where the command is. `input::RunPlan` reads a script in
  segments with each included file in between, and every "earlier" or "later" (what a constraint judges, a key's
  first or last row, load order) compares `RunAt` (segment, offset), never file positions. A transaction runs through
  a file read on its own and all it includes, so `fix` adds a missing COMMIT at the end of that file. A file included
  again, or also given as an input, is read once, where it comes first.
- **Dependencies:** add with `cargo add`; pin features (`default-features = false` when the defaults pull in more
  than needed). A dependency that brings a new licence adds it to `deny.toml`'s allowlist, permissive licences only.
  The generator's dependencies are `optional = true` and enabled by the `gen` feature.
- **Supply chain:** `cargo vet` (`supply-chain/`) requires every crate, at its exact version, to be covered by an
  imported audit (Mozilla, Google, Bytecode Alliance, ISRG, Zcash, Embark), a trusted publisher, an audit of ours or
  an exemption. A shipped dependency needs `safe-to-deploy`, a dev or generator one `safe-to-run`.
  - When a new crate or version fails it, run `cargo vet` (it refreshes the imports, which may cover it already).
    Otherwise review it with `cargo vet inspect` or `cargo vet diff` and record it with `cargo vet certify`. An
    exemption is a last resort and says why.
  - Trust a new publisher only if Mozilla, ISRG or the Bytecode Alliance trust them. Trust entries expire after a
    year; renew them with `cargo vet trust`.
  - Issue #35 lists the exemptions still to vet; a PR that vets one removes its exemption.

## Fixing

`fix` acts only on end-state violations, as decided rules with tests:

- **Acted on:** a missing parent (`--on-fk`), a duplicate key (`--on-duplicate`) and NULL in a NOT NULL column
  (`--on-not-null`). `--on-fk null` drops the row when one of the key's columns can't be NULL.
- **Duplicates are decided among the rows that stay:** keep-first keeps the first row of a key that the other
  fixes leave, keep-last the last. A duplicate waits for a later round while a row going this round could still take
  that row, itself or its parent. `fix` follows these rules; it doesn't search for the output that keeps the most rows.
  When a key's first (or last) row goes for another reason, the summary counts the key, and the reports name the row
  kept instead, or that none stays.
- **Rows a key never checked:** a unique key enabled without validation holds the rows before it unchecked. The key's
  first duplicate it judges of a value names them (up to 64 a value and a million in all; past that it says there
  are more). Keep-last removes them a round at a time, as each comes first, and a key whose last row is one of them
  waits for it; a key with more than the check kept is left for review.
- **Never acted on:**
  - structure errors, unverifiable keys and disabled constraints. The database rejects a statement whole for a
    structure error against a table the inputs define, so no row of it holds a key: in an `INSERT ALL`, a later row
    with another clause's key is no duplicate. A table no input defines, or one in several schemas, is no such
    error: the database may hold it. A value other than `DEFAULT` for a virtual column, or for an identity column
    while it is `GENERATED ALWAYS`, is one;
  - load-order findings, since the row is valid in the end state; `fix` never reorders statements;
  - a key resting on an assumed value, and a row on a line holding several rows, both left for review;
  - a duplicate in a table that may hold a row the database rejects for a foreign key the check couldn't decide (a
    parent key it can't know, an unknown value, an empty parent table or one no input defines), for a key or NOT
    NULL over a virtual column, whose value the check doesn't compute, or for a key over text that isn't valid in the
    given encoding, which may be another row's value in the file's own; in any table below such a table, or in one
    sharing an `INSERT ALL` with one: left for review, since the row holding the key may not exist. Only duplicates
    wait; a missing parent the check is sure of is still acted on;
  - any finding in an altered table, in any table below one or sharing an `INSERT ALL` with one: left for review,
    since the catalog may judge a row there by a table other than the one the row met. A table is altered by an
    `ALTER TABLE` the catalog doesn't follow, with or without rows (`RENAME COLUMN`, `DROP COLUMN`, a `DEFAULT`,
    `CASCADE`, `KEEP INDEX` or `DROP INDEX`, since it doesn't track which unique index backs a key, …; an unfollowed
    drop leaves the key in place), or by a row before one whose change the end state applies to earlier rows too (an
    added column; a constraint dropped, disabled or made nullable). A structure error there rejects no statement.
    `DROP CONSTRAINT`, `DROP PRIMARY KEY`, `DROP UNIQUE (…)`, `MODIFY (c NULL)` and `ENABLE` / `DISABLE` of a key by
    its kind are followed; the rows after them stay fixable.
- **Refused:** an input with an insert the checker couldn't parse. The runner runs it, so which rows exist is unknown,
  and a fix could remove a row the database keeps: a child of an unread row, the duplicate of a row the database
  rejects, a row in the same `INSERT ALL` as one. The check still runs, and a child whose parent table has such rows
  can't be checked (any table when the insert's table names can't be read). A statement the runner never runs, such
  as one cut off at the end of a file, holds no key and is not refused.
- **Output is the input's bytes** with only the affected statements cut or their values replaced. An `INSERT ALL`
  loses only the bad `INTO` clause, and goes whole when no row is left. Unchanged files are hard-linked or copied.
- **Rounds:** a removed row's key never enters the parent map, so its children fail in the same round. Rounds
  repeat until one removes nothing, or until `--max-rounds` (default 30) rounds have removed rows; what a further
  round would act on is then left for review. A parent table whose rows the fix removed is not "empty": its children are
  missing parents, not one summary finding.
- **Verify:** after writing, `fix` checks its own output with the same inputs and options. That check gives the
  run's findings and exit code, and a fixed kind left in the output, other than what the fix left for review, is a
  bug.
- **Nothing is lost:** each removed or changed statement goes to `rejects.sql` in its original form. In-place
  writes go through a temporary file and a rename, and a run that fails before writing writes nothing.
  `--in-place --no-backup --no-report` is refused.

## Engineering principles

1. **Prefer removing over guarding.** When a fix seems to need another guard, look first for something to delete.
   - A guard is code, and code fails. Guards added to satisfy a review finding are a common source of the next one.
   - Ask what would make the failure impossible. Making a component's identity explicit replaces the stale state it
     would otherwise defend against, and deletes the defending code with it.
   - A reviewer asking for more logic is the moment to step back. Propose the removal instead, and say why it closes
     the case by construction.
   - Example: a row `fix` removes never puts its key into the parent map, so its children fail in the same pass;
     there is no separate sweep for orphans to keep in sync.

2. **Avoid locks for concurrency.** Mutexes, shared caches and claim tokens usually create more issues than they
   resolve.
   - Each needs its own answers: a holder that panics, a claim that outlives its work, a release by the wrong owner.
     Every answer is more code, and more places for the next review to find a hole.
   - A race usually means two paths do the same job. Let only one of them do it, and the race is gone by
     construction.
   - Example: parallel parsing, when it comes, gives each file its own key maps and merges them after; there is no
     shared map behind a lock.

3. **Avoid cumbersome safety checks.** A pile of checks around one operation usually means the approach is wrong.
   - First ask whether the problem is approached correctly.
   - Don't verify that a platform primitive did what it returned: a write, a delete, a file move.
   - Check the failure a dependency is known to swallow, not what a future version might do.
   - Undo only what you changed. Leftovers nothing references are not worth cleanup code.
   - When successive review rounds each add a check to the same function, stop answering findings and reconsider
     the design.
   - Example: an in-place fix writes a temporary file beside the original and renames it over; nothing re-reads the
     file to confirm the rename.

4. **Cover the failure modes that can really happen.** Handle the inputs and failures the code will actually meet:
   malformed SQL, a statement cut off at end of file, an unknown table, a file that can't be read. For the very
   unlikely ones, apply 1–3.

5. **Engineered enough.** Match the complexity to the problem: fragile hacks and premature abstraction both cost.

6. **Explicit over clever.** Prefer readable, obvious code to compact code.

7. **Weigh review findings against the complexity they add.** Reviewers, human or model, optimise for correctness
   and will always find something to add. Treat a finding as a claim and verify it against the code. When a fix is
   right, prove it: revert it and confirm a test fails.

## Tests

- Unit tests sit next to the code. Integration tests are modules of one binary, `tests/it/main.rs`: a new area adds
  a module there, not a file in `tests/`.
- Fixtures under `tests/fixtures/` are byte-exact exports (CRLF, trailing spaces, other encodings);
  `.gitattributes` and `.editorconfig` leave their bytes alone.
- **Only synthetic data is committed:** `sqlca-gen` output, Oracle exports of synthetic data, or third-party sample
  data that is fictional and permissively licensed, committed with its licence. A real export is run locally and
  never committed; what it teaches becomes a generator option and a synthetic fixture.
- Large generated exports (GB scale) go to `gen-out/`, which is git-ignored.
- `tests/fixtures/sqlcl/` (`make sqlcl-fixtures`, needs Docker) is a generated export loaded into Oracle Free and
  exported again by SQLcl through `DBMS_METADATA`, in SQL Developer's separate-files layout with `order.txt` and
  `counts.csv`. It has no violations, but SQLcl writes no `COMMIT` into its data files, so each has the finding
  for rows with none after them. Its `DBMS_METADATA` DDL ends each table with an `INSERT … SELECT … FROM …@ KU$`
  statement, as this Oracle version writes it; the analyzer skips it as an `INSERT … SELECT`. Rows that got
  `SYSTIMESTAMP` change on every regeneration, so review the diff.
- `tests/fixtures/samples/oracle/` (`make sample-fixtures`, needs network) holds Oracle's HR and CO sample schemas
  (oracle-samples/db-sample-schemas, MIT, `LICENSE.txt` beside them) at a pinned commit: DDL and INSERT shapes we
  didn't write. Oracle wraps each table's INSERTs in a PL/SQL block, which the analyzer doesn't follow, so the script
  strips the wrapper and changes nothing else but product 4's JSON, which it shortens to what plain SQL accepts
  (`README.md` there says how). Oracle Free loads both without an error. They have no violations; CO leaves INVENTORY's
  key to its identity column, so that key can't be checked. `hr_plants.sql` and `co_plants.sql` plant rows after
  them that break each kind `fix` acts on, CO's with a cascade, and HR's an `INSERT ALL` one clause's unknown column
  rejects whole, a table with a virtual key and a `GENERATED ALWAYS` identity column, with rows that give each a
  value, and a table whose constraints `ALTER TABLE` drops, relaxes and enables by kind before its rows; `order.txt` and the hand-written `expected.json` make the folder an export like the generator's,
  which the manifest tests and `make oracle-check` run on.
  `sqlcl/` (`make sample-sqlcl-fixtures`) is both schemas loaded into Oracle Free and exported again by SQLcl in
  SQL Developer's separate-files layout, one folder per schema with `order.txt` and `counts.csv`; the object list
  comes from Oracle's dictionary. Like `tests/fixtures/sqlcl/`, each data file has the finding for rows with no
  `COMMIT` after them and nothing else.
- Prove a fix by reverting it and watching a test fail.

### Ground truth

`make oracle-check` (`scripts/oracle/check.sh`, about three minutes) runs the ignored test
`oracle_agrees_with_the_manifest_and_the_fix` against Oracle Free in Docker: image pinned by digest, no published
port, a throwaway password. It loads generated exports and the planted sample schemas, and requires Oracle's
rejections to match the manifest, by file and line where SQL\*Plus allows: its findings' rows, and its cascade rows,
which have no finding but whose parent Oracle rejected; but not a duplicate whose key's earlier rows Oracle all
rejected for another reason, since a rejected row never holds its key. A missing `COMMIT` (one export plants it with
`omit_commit`) is no rejection, since the load commits at its end. One export (`script_statements`) loads through its
own `load.sql`, and is fixed through `--script`. Then it fixes the same exports (default policy, with `--annotate`, and
`--on-duplicate keep-last --annotate`, `--on-fk null --annotate`; `--load-order` when constraints come before the data), requires that under keep-first it removes and sets to NULL exactly the rows the
manifest lists, that each output with its removed rows put back and any `COMMIT` it added taken out to be its input byte for byte, loads it into fresh schemas, and requires that Oracle
rejects no duplicate, NULL or missing-parent row other than a child the fix leaves before its parent, that its
rejections match the fix's check of its output, and that it holds the output's rows less those it rejected. Run it
after any change to the generator's schema, plants or Oracle syntax, or to what `fix` writes. A failure is a
generator bug, a fix bug or a wrong Oracle rule: find out which before changing any. A new `ORA-` code the test
doesn't map means SQL Oracle doesn't accept.

## CI

`.github/workflows/ci.yml` runs on pushes to `main` and on pull requests: `lint` (rustfmt, cargo-deny, cargo-vet, clippy) on
Linux, and `test` (a default-features build, then nextest with all features) on Linux, Windows and macOS.

- **Pull requests from forks never run** any workflow: every job is gated on the head branch being in this
  repository. Keep that condition on every job of every workflow, and never use `pull_request_target`.
- **Actions are pinned by commit SHA** with the version in a comment; Dependabot (`.github/dependabot.yml`) proposes
  updates weekly, after a 7-day cooldown. Permissions default to `contents: read`; a job that needs more asks for it
  itself.
- Tool versions (`cargo-deny`, `cargo-vet`, `cargo-nextest`) are pinned in the workflow. Bumping one means bumping it there and
  checking the local version.
- Check workflow edits with `docker run --rm -v "$PWD:/repo" -w /repo rhysd/actionlint:1.7.7`.
- `.github/workflows/oracle.yml` runs `scripts/oracle/check.sh` on a runner, started by hand only (`workflow_dispatch`).
- `.github/workflows/perf.yml` runs `make perf` the same way, by hand only. Its numbers are a trend, not a gate.
- `.github/workflows/release.yml` runs on a `v*` tag: it fails unless the tag is `v` + Cargo.toml's `version`,
  builds `sqlca` with `--profile dist` (Linux x86_64 and aarch64 as gnu on Ubuntu 22.04 for speed and as static
  musl for reach, macOS aarch64, Windows x86_64),
  and creates a draft release with the archives, `SHA256SUMS` and a build-provenance attestation. A manual run
  only builds the archives, as workflow artifacts. `[profile.release]` is the perf baseline; shipped binaries use
  `[profile.dist]`.
- The repository setting "Require approval for all external contributors" holds a fork's run for approval as a
  second layer.

### Releasing

1. Bump `version` in `Cargo.toml` (and `Cargo.lock`, which `cargo build` updates) in a pull request; merge it.
2. Tag the merged commit on `main` and push the tag: `git tag vX.Y.Z origin/main && git push origin vX.Y.Z`.
3. Review the draft release `release.yml` creates (archives, notes) and publish it by hand.

The "release tags" ruleset protects `v*` tags: they can't be moved or deleted, so a wrong tag means a new version,
not a re-tag.

A dispatch of `release.yml` (`gh workflow run release.yml --ref <branch>`) is a dry run of the build.

## Git workflow

- **Never push to `main`.** Every change goes through a branch and a pull request. The `main` ruleset enforces it:
  no direct or force pushes, linear history, review threads resolved, and the required checks (`lint`,
  `test (ubuntu-24.04)`, `test (windows-2025)`, `test (macos-15)`) green on a branch that is up to date with `main`.
  No approval is needed. The ruleset is live GitHub state; check it with
  `gh api repos/vsalomaki/sql-constraint-analyzer/rulesets` when GitHub behaves differently from this. Renaming a CI
  job means updating the ruleset's required checks in the same change.
- **Branches:** `<type>/<issue>-<slug>` with an issue, `<type>/<slug>` without (`feat/test-data-generator`). Types:
  `feat`, `fix`, `chore`, `refactor`, `docs`, `test`, `ci`.
- **Commits:** Conventional Commits, `<type>(#<issue>): <description>` with an issue, `<type>(<area>): <description>`
  without.
- **Rebase, never merge:** rebase on `origin/main`. Review fixes amend the commit they belong to and force-push the
  branch, rather than adding fixup commits.
- **Merging:** rebase only (`gh pr merge <n> --rebase`); squash and merge commits are off, and GitHub deletes the
  branch. Rebase-merge replays every commit, so squash locally first unless each commit is meant to land.
- **PR body:** `## Summary` (what and why) and `## Test plan` (what was run, what a reviewer can rerun).
- **After a merge:** delete the local branch with `git branch -D` (rebase-merge rewrites the commits, so `-d`
  refuses).

## External review

Non-trivial PRs get an external model review before merging.

- Weigh each finding as engineering principle 7 says, and reject one with reasoning when it doesn't hold.
- When several reviewers run, wait for all of them, then make one round of changes. Say in the PR what the review
  found and what changed.
