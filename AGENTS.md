# Trufflepig — agent guide

Trufflepig is a pre-alpha search engine for agentic coders navigating
complex repositories. Favor clear contracts, searchable names, and a
small, coherent implementation.

No compatibility layers (board schema migrations are the one exception; see
`docs/board-contract.md`). Change callers with their contracts; remove
obsolete paths instead of preserving a bad design.

## Verification and commits

- Start with the narrowest relevant test, for example
  `cargo test -p <crate> <name_substring>` (crates: `docs/DESIGN.md`).
  Expand verification when the change crosses boundaries or leaves
  uncertainty.
- Run full suites sparingly, at meaningful checkpoints. Do not repeat
  broad checks without a new change, failure, or unresolved concern.
- Add tests for meaningful behavior and regressions, not to mirror the
  implementation. Complete relevant checks before committing.
- Use Conventional Commits: `type(scope): subject`, imperative, no
  period, at most 50 characters for the complete subject. Put details in
  the body. Include one `Co-authored-by: Name <email>` trailer per
  contributing model, orchestrators included, with its actual
  attribution identity. Trailers are the final paragraph of the commit
  message, with no blank lines between them.

## Code organization

- Follow the `rust-standards` skill for new and edited Rust code; repository
  contracts in `docs/*.md` win where they are stricter or project-specific.
- Aim for 5–15 files and 3–10 subdirectories per directory; avoid
  directories approaching 50 entries. Keep depth at most seven levels.
  These are organization guides, not reasons to add empty structure.
- Prefer files under 300 lines; keep them under 1,000, and functions at most
  100 lines. Keep agent guides and documentation files at most 200 lines;
  split by responsibility.
- Use Rust's `xyz.rs` with `xyz/` for child modules, never `mod.rs`.
  Keep unit tests inline or in `xyz/tests.rs` (not `xyz_tests.rs`); do not use
  `#[path]` to relocate modules or put unit tests in the crate's
  integration-test directory. Put test scratch under `target/`, never `/tmp`.
- Use distinct, descriptive file, type, and shared-helper names so an
  agent can find definitions and uses with a repository search. Prefer
  unique basenames apart from conventional entry points and test files;
  avoid generic names such as `Data`, `State`, and `utils`.
- Wrap reusable domain concepts in structs or newtypes instead of loose
  primitives. Reuse existing wrappers and keep their operations together.
- Suppress lints with `#[expect(lint, reason = "...")]`, never `#[allow]`.
  Keep repo `.cargo/config.toml` free of `target-dir`, `rustc-wrapper`, and
  `[target.*] rustflags` arrays so plain `cargo install` and cross-worktree
  `sccache` both work.

## Data and allocation

- Follow the `rust-standards` size ladder on hot-path and shared value types:
  `Copy` only at `<= 32 B` (target `<= 16 B`), pass by `&T` above 32 B, box
  outlier enum/error variants and cold scanned fields, and pin hot sizes with
  `const _: () = assert!(size_of::<T>() <= N);` beside the type.
- Use `NonZero*` for positive IDs so `Option<Id>` is free, `u32` for in-memory
  indices/offsets, `Box<str>`/`Box<[T]>`/`Arc<str>` for immutable data, and
  typed enums instead of closed-set strings or multi-bool parameters.
- When heap allocation is appropriate, predict capacity from available
  input sizes or domain bounds and reserve accordingly; avoid repeated
  growth and speculative oversized buffers. When growth is unavoidable,
  grow in large steps rather than one element at a time.
- Do not use `&'static`, leaks, or static storage to hold dynamic data.
  Documented interners are the exception; explain their ownership and
  lifetime contract.

## Comments and documentation

- Keep module documentation to eight lines and item documentation to
  four lines where possible. State contracts, invariants, and useful
  references, not change history or repository policy.
- Repository rules live in `AGENTS.md`; `docs/*.md` is authoritative for
  design contracts. Proactively fix stale docs. Link to sources rather than
  duplicating them or inventing documents and tooling.
- Write documentation as present-tense contracts. Give each fact one
  home and reference it elsewhere with normal Markdown links or
  `path:function` references, never `@` imports. Avoid milestones,
  dates, and screenshots in documentation of record.
- Follow applicable nested `AGENTS.md` files when present.

## Licensing

Licensing belongs exclusively to Josh. Never edit `LICENSE`,
`ATTRIBUTION`, or license declarations. Flag licensing questions and
leave those files and declarations unchanged.
