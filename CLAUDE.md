# Working on blankr.

## Two products, one shared codebase

| | blankr. (this repository) | buddi (`github.com/sabiqsabry/buddi`) |
|---|---|---|
| What it is | Text editor with the productivity panel inside | The panel on its own |
| Editor | Yes | No |
| Panel: Quick Notes, Clipboard, Recorder, System Monitor, App Manager, Cleaner, Other | Yes | Yes |
| Name, icon, app id, version, releases | Its own | Its own |
| App id | `com.blankr.app` | `com.buddi.app` |

**Names.** Write **blankr.** in lowercase with the full stop, and **buddi** in lowercase without one, everywhere people can read them: interface, settings, app metadata, installers, documentation and releases. Code identifiers (crate names, `BlankrPanelWindow`, the `%APPDATA%\Blankr` data folder, `com.blankr.app`) keep their old spelling; changing them would break upgrades.

## The rule that keeps them together

The panel's code lives **only here** (`crates/core`, `store`, `ui`, `monitor`, `recorder`, `panel`). buddi is a thin product that builds `crates/panel` from this repository at a pinned commit.

Every panel feature, fix, improvement or optimisation reaches both products:

1. Make the change here. Never name a product in shared code: ask `blankr_ui::product()` for names, ids, folders and whether there is an editor. Anything both programs could clash over (window titles, registry values, shortcuts, data) must come from `Product`.
2. Check it here, then commit and push.
3. In buddi, run `scripts/update-shared.sh <that commit>`, test, update its docs, commit and push.
4. Report both. A panel change is not finished until buddi has it.

Editor features stay in `crates/editor` and never reach buddi. The products have separate versions, branding, build settings and releases.

## Checks

```bash
scripts/cargo.sh fmt --all --check
scripts/cargo.sh clippy --workspace --all-targets -- -D warnings
scripts/cargo.sh test --workspace
BLANKR_TEST_HOOKS=1 BLANKR_BUNDLE_ID=com.blankr.test scripts/build-macos.sh   # test copy
scripts/build-macos.sh --universal --dmg                                      # release
```

Windows is built and driven by `.github/workflows/ci.yml` (`scripts/test-windows.ps1`). buddi runs the same script with its own parameters, so keep it able to test a panel on its own.

## Releases

Visitors download from GitHub Releases, and the owner's website links to the files directly. Follow [docs/releasing.md](docs/releasing.md):

- Version in `Cargo.toml`, notes in `docs/release-notes/vX.Y.Z.md`, **CI** and **Real recording** green on `main`, then push the tag `vX.Y.Z`. The workflow publishes and then verifies the downloads; the release is done when **Verify release** passes.
- Never rename `blankr-macOS-universal.dmg`, `blankr-macOS.dmg`, `blankr-Windows-x64-Setup.exe` or `blankr-Windows-x64-portable.zip`: website links depend on them.
- A change to shared code is finished only when both products are updated, tested and released: release here, move buddi's pin, release buddi. Editor-only changes release here alone.

## Safety

- Test a Mac copy under a separate bundle id. Never change the system appearance, start a real event tap or keyboard hook, take focus or cover the user's work on their computer.
- Recorder tests on someone's computer must not capture what is on their screen, listen to their microphone or write to their Desktop: use `CFFIXED_USER_HOME` and `BLANKR_TEST_DESKTOP_ONLY=1` (test builds only). Test builds make up their sound; never set `BLANKR_TEST_MICROPHONE=real` there. The real permission and microphone paths are tested only on GitHub's machines (`devices.yml`, `scripts/test-macos-permissions.sh`, `scripts/test-windows-microphone.ps1`).
- Test hooks (`test-hooks` feature) must never ship.
- Never delete or overwrite people's notes, history or settings. Uninstallers keep them.
- Keep downloads and build output inside the project folder (`scripts/cargo.sh`, not plain `cargo`, on macOS), and leave no copies, caches or test builds elsewhere on the computer.
- This Rust code is the application. Work on `main`. Version 1 (Swift and C#) lives only in the Git history (tag `v1.5.1`). A `legacy/` folder, where present, is a local copy that Git ignores: **never delete anything in it without the owner's explicit approval**.

## More

[Architecture](docs/architecture.md) · [What is tested](docs/parity.md) · [Releasing](docs/releasing.md)
