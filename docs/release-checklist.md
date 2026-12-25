# Pre-Public Release Sign-Off Checklist (`ready-for-human`)

Keep `deeno13/t3bruny` private until every automated gate and human sign-off item below is verified.

## Automated Gates (Verified in CI & Local Bundle)

- [x] `cargo fmt --manifest-path src-tauri/Cargo.toml --check`
- [x] `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
- [x] `cargo test --manifest-path src-tauri/Cargo.toml` (including `tests/it/invariants.rs`)
- [x] `bun run typecheck && bun test && bun run build`
- [x] `bun run tauri build --bundles app` produces `t3bruny.app` containing verbatim `LICENSE` (`Copyright (c) 2026 Pau Kraft`) and `NOTICE` under `Contents/Resources/`

## Human Sign-Off Gates (`ready-for-human`)

- [ ] **Apple Developer code signing & notarization:** Sign `t3bruny.app` / `.dmg` with a `Developer ID Application` certificate, submit to Apple `notarytool`, staple the notarization ticket, and confirm `spctl --assess --verbose=4 --type execute t3bruny.app` passes on a clean macOS machine.
- [ ] **Live macOS menu bar & actionable notifications check:** Launch the signed `t3bruny.app` on an unlocked macOS desktop, verify tray icon positioning and light/dark popover appearance, approve macOS notification permission, and run the manual checklist in [docs/spikes/macos-idle-nudge-notifications.md](spikes/macos-idle-nudge-notifications.md) (clicking **Pause** and **Snooze 30m** on a live Trial Idle Nudge banner).
- [ ] **Live Work/Company-plan Native Idle Pause verification:** On a Bruny Work/Company account (if v1 was previously tested only on Trial), verify configuring `idle_pause_minutes` (`10–60m`), activating **Stay Awake** (`idle_pause_minutes: 0`), and confirming the prior value restores cleanly on cancel, expiration, app restart, Mac sleep, and logout.
- [ ] **Optional Bruny team courtesy note:** Send a short, friendly heads-up note to `help@bruny.dev` before flipping `deeno13/t3bruny` public, noting the unofficial disclaimer and polite polling/plan-tier boundaries.
