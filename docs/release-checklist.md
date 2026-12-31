# Release Checklist (`ready-for-human`)

`t3bruny` ships as a free, open source macOS download on GitHub Releases. There is no Apple Developer account, so the app is ad-hoc signed and **not notarized**: macOS blocks its first launch until the user allows it.

## Automated Gates

CI must be green on the commit you tag:

- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked` (including `tests/it/invariants.rs`)
- `bun run typecheck`, `bun test` and `bun run build`

[`release.yml`](../.github/workflows/release.yml) fails the release unless:

- the tag matches the version in `package.json`, `src-tauri/tauri.conf.json` and `src-tauri/Cargo.toml`
- the app inside the `.dmg` has Apple silicon and Intel code, carries `LICENSE` and `NOTICE` verbatim, passes `codesign --verify --deep --strict`, and doesn't contain the building Mac's home folder path

## Before Making the Repository Public (blocks 0.1.0)

- [ ] **CI on GitHub-hosted runners:** Every job in `ci.yml` and `release.yml` asks for a self-hosted runner. Move them to GitHub-hosted labels first (and install Node.js and Bun there), or CI and the release build will wait forever once the runners are gone.
- [ ] **No self-hosted runner on a public repo:** Remove every runner under **Settings > Actions > Runners**, and the `workflow_job` webhook that wakes the Agent37 one. Taking the labels out of the workflows isn't enough: a fork's pull request can put them back.

## Before Publishing the Draft Release

Blocks 0.1.0:

- [ ] **Dry run:** Run the **Release** workflow by hand from `main` and confirm it passes. It publishes nothing.
- [ ] **Third-party licenses:** Read the list under **For the owner to check** in that run's **Collect third-party licenses** step, and confirm you're happy to ship it.
- [ ] **Quarantined install:** Download the `.dmg` from the draft release in a browser on a Mac that has never run `t3bruny`. Check it against `SHA256SUMS`, confirm `xattr -p com.apple.quarantine <file>.dmg` prints a value, drag the app to Applications, and follow the README's install steps until it opens.
- [ ] **Menu bar and notifications:** In that installed copy, check the tray icon position and the popover in light and dark, allow notifications, and run the manual checklist in [the notification spike](spikes/macos-idle-nudge-notifications.md) (**Pause** and **Snooze 30m** on a live Trial Idle Nudge). If macOS refuses notifications to the ad-hoc signed app, confirm the popover shows the nudge instead and list it as a known limitation.

Can ship as a known limitation in the release notes:

- [ ] **Work/Company Native Idle Pause:** On a Work or Company account, set `idle_pause_minutes` (`10–60m`), turn on **Stay Awake** (`idle_pause_minutes: 0`), and confirm the earlier value comes back on cancel, expiry, app restart, Mac sleep and logout.
- [ ] **Updating over an older version:** Each ad-hoc build has a new code identity. Replace an installed version with the next one and note whether macOS asks again to open it, to notify, or to run at login. There is no older version to test for 0.1.0.
- [ ] **Intel Mac:** Launch the app on one. CI only checks that the Intel code is there.

Optional: a short courtesy note to `help@bruny.dev` before going public, covering the unofficial disclaimer, polite polling and plan boundaries. It doesn't block a release.
