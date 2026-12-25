# Contributing

Read [AGENTS.md](AGENTS.md) before changing behavior; its invariants are not optional. Use the terms in [GLOSSARY.md](GLOSSARY.md).

## Setup

You need the Xcode Command Line Tools, [Bun](https://bun.sh), Node.js 22.12 or newer, and stable Rust (CI uses 1.98).

```sh
bun install
bun run tauri dev   # the menu bar app, on your real Bruny account
bun run dev         # the popover in a browser, on mock data
```

## Checks

CI runs these on every pull request. Run them before you open one.

```sh
bun run typecheck
bun test
bun run build

cd src-tauri
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

## Live tests

Tests against real Bruny are ignored by default. They use the account `bruny` is signed in to, and some cost money:

```sh
cargo test --manifest-path src-tauri/Cargo.toml --test it live -- --ignored
```

Some wake the Paused Machine named by `T3BRUNY_LIVE_VM` and pause it again. One of them leaves T3 Code set up on it with an extra chat, and needs an agent signed in there. If that Machine is in a Worker Pool, take its Lease first. See [`live.rs`](src-tauri/tests/it/live.rs).

## Branches and commits

- Don't push to `main`. Work on a branch named `feat/`, `fix/`, `docs/`, `perf/`, `refactor/`, `test/`, or `chore/` and open a pull request.
- Use [Conventional Commits](https://www.conventionalcommits.org): `feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `chore:`, `ci:`.
