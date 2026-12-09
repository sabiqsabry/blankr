# How the code is organised

Two small programs share their libraries. Each system's own interface toolkit draws the windows, so there is no bundled browser and no UI framework.

```
crates/
  core       Rules with no platform code: tabs and sessions, saving, file naming,
             file types, syntax highlighting, Markdown, zoom, colours, utility logic
  store      The panel's data: notes, clipboard history, settings, privacy rules (SQLite)
  ui         Small helpers over AppKit (macOS) and Win32 (Windows); which product is running
  monitor    The System Monitor: reading the computer, history, and the page's layout
  recorder   The Recorder: screen and sound capture, encoding, files     src/mac.rs, src/win, src/audio
  editor     The text editor                      src/mac, src/win
  panel      The menu bar / tray panel, a library src/mac, src/win
  panel-app  blankr.'s own panel program: a few lines that run the library
```

| Program | macOS | Windows |
|---|---|---|
| Editor | `blankr.app` | `blankr.exe` |
| Panel | `blankr. panel.app`, inside `blankr.app/Contents/Library/LoginItems` | `blankrPanel.exe`, beside the editor |

## Two products

The [buddi](https://github.com/sabiqsabry/buddi) repository builds `crates/panel` at a pinned commit and ships it as an app of its own. `ui/src/product.rs` is the whole difference: name, app id, data folder, default shortcuts and whether there is an editor. Shared code asks `product()` rather than naming one. See [CLAUDE.md](../CLAUDE.md) for how changes reach both.

## Why two programs

The panel runs all the time, so it holds only what it needs. It uses little memory and no processor time while idle, and quitting the editor does not stop it. The programs talk through short system messages (distributed notifications on macOS, `WM_COPYDATA` on Windows) and share one preferences store.

## What draws what

| | macOS | Windows |
|---|---|---|
| Text editing | `NSTextView` | Rich Edit |
| Markdown preview | `WKWebView`, created only while visible | WebView2, created only while visible |
| Custom surfaces | AppKit drawing | Direct2D and DirectWrite |
| Glass | `NSGlassEffectView`, or `NSVisualEffectView` before macOS 26 | DWM system backdrop |
| Keep Awake | Power assertions | Power requests |
| Screen capture | ScreenCaptureKit | Windows Graphics Capture, scaled with Direct2D |
| Video encoding | AVAssetWriter (hardware H.264) | Media Foundation sink writer (hardware H.264 where present) |
| Microphone capture | AVCaptureSession | WASAPI, shared mode |
| Sound encoding | AVAudioFile (AAC) | Media Foundation sink writer (AAC) |
| Leaving the panel out of videos | The capture filter excludes the panel's process | `SetWindowDisplayAffinity` on its windows |
| Cleaning Mode | Event tap | Low-level keyboard and mouse hooks |

The open panel closes by itself when the user clicks anywhere outside it, uses another menu bar or tray item, or switches to another program (Cmd-Tab, a Space change, a click on another window). It only hides: recording, clipboard watching, Keep Awake, Cleaning Mode, hotkeys and the rest keep running, and only the panel's own on-screen timers stop. `crates/panel/src/dismissal.rs` holds the rules without any window system in it, with tests: a short grace after the panel appears (the activation that follows is not the user leaving), a "modal" count for the file chooser, alerts and menus the panel opens, and the Windows tray rule that the click which closed the panel (by taking the foreground) does not open it again. macOS hears clicks with a global mouse monitor and program changes through `NSWorkspaceDidActivateApplicationNotification`; Windows uses raw mouse input and a foreground-window event hook. Neither needs a permission. Opening and closing use the system fade on macOS (none with Reduce Motion) and are instant on Windows.

Behaviour lives in `core` and `store` where it can be tested; the platform folders translate it into native controls. The two panel folders have matching file names, so a change to one shows where the other needs it.

## Appearance

Two settings, shared by editor and panel and announced from whichever changes them: the theme (System, Light or Dark) and how much shows through. `core/src/theme.rs` holds both, with the one tint strength used over the whole window.

**System follows live.** With System chosen, nothing is read only at start-up. On macOS the panel listens for `AppleInterfaceThemeChangedNotification` (and the accent colour one), waits a moment for the system to finish, then re-applies the glass, has every view draw again and refreshes the menu bar icon and settings page. Colours are dynamic `NSColor`s resolved when a view draws (`ui/src/mac/mod.rs::dynamic`), never cached as `CGColor`s, so Light and Dark forced from the settings go through the same paths. On Windows, `WM_SETTINGCHANGE` "ImmersiveColorSet" re-reads `AppsUseLightTheme`, sets the DWM dark-mode attribute and backdrop, repaints every window and re-picks the tray icon. The pure choices are tested: `Appearance::is_dark` (setting plus system flag) and `mark::tray_ink` (icon colour for the taskbar).

**The menu bar and tray icon** is the product's brand mark in one colour, not the full-colour app icon. `core/src/mark.rs` holds each product's mark as a few shapes (a line, a bowl, a dot) on the 1024 canvas of its icon artwork; `Product::mark` says which one is in use, so shared code never names a product. macOS draws the shapes into a template `NSImage` (`ui/src/mac/mark.rs`, 18 pt, redrawn at every screen scale), so the system tints it for light, dark and wallpaper-coloured menu bars and when highlighted. Windows rasterises the same shapes at the tray's size (`Mark::coverage`) in white or near-black, whichever `SystemUsesLightTheme` calls for, and sends `NIM_MODIFY` when that setting changes. There are no extra image files to keep in step. If a product's artwork changes shape, change its `Mark` constant.

The system draws the blur itself (`ui/src/mac/glass.rs`, `ui/src/win/glass.rs`), so glass costs these programs nothing while nothing moves, and a solid window has no glass at all. Everything above the material is drawn without a fill of its own, so the glass looks the same everywhere.

## System Monitor

`monitor` reads the computer only when the panel asks, which it does every two seconds while the tab is on screen and never otherwise. Slow-changing values are read less often. The library also decides where every gauge, chart and line of text goes (`scene.rs`); each platform only paints those shapes, so both show the same page.

## Recorder

`recorder` is self-contained: it knows nothing about the panel. `lib.rs` holds what both systems share (sizes, file names, timing, safe delivery of files), `session.rs` the state a panel shows, and `text.rs` the wording. The panel adds only the tab, the area picker and the recording indicator.

A recording is written to **Recordings in progress** in the app's data folder in a form that stays readable if the program dies (a fragmented QuickTime file on macOS, a fragmented MP4 on Windows). When it ends, the pictures are copied, without encoding them again, into an ordinary MP4 that is moved to the Desktop under a name that doesn't exist yet. Only then is the unfinished file removed. Leftovers are saved at the next start. Nothing is held while nothing records: no stream, no encoder and no thread.

Sound (`audio.rs`) takes a simpler road. Each system's code hands over 16-bit, one-channel, 48 kHz samples, which shared code writes to a WAV file as they arrive: a WAV cut off by a crash only needs its header corrected. When the recording ends, the system's encoder makes an M4A from it, and the WAV is removed only after the M4A's length shows that all of it is there. The same code keeps the level bars the panel draws, which it reads only while they are on screen.

## Cleaner

Removes an app together with what it left behind, and clears clutter. It only frees disk space; it makes no speed claims. Nothing scans, measures or polls while the tab is hidden.

All rules are in `core/src/cleaner/` with their tests; the panel's `cleaner.rs` files only draw and do what core cannot (move to the Trash or Recycle Bin, read the registry, run an uninstaller).

- `safety.rs` is the gate. A path is accepted only as a **direct child of a short list of folders** (caches, logs, Application Support and so on, `/Applications`, the Trash, the user temp folder), with a name that is not protected (system items, `com.apple.*`, hidden names, this program's own data), owned by the current user. Nothing follows a link. `Policy::check` looks at the text, and `Policy::authorize` also looks at the disk and runs again, for every item, immediately before removal. Only what is already in the Trash is ever deleted for good.
- `places.rs` matches strictly: the exact bundle identifier, the identifier followed by a full stop, or (in the few folders named after apps) the exact app name. Leftovers are "safe" (caches, logs, saved state) or "may hold your data" (everything else, never ticked for you).
- `clutter.rs` lists categories by age and ownership; `remove.rs` removes through a `Remover`; `report.rs` has the sizes and the wording; `uninstall.rs` reads Windows' registered uninstall commands.
- Tests build fake `Library` trees under `target/cleaner-tests` and inject the home folder. No test touches real files. The Windows code cannot be built on a Mac with the rest of the panel: check it by compiling `win/cleaner.rs`, `win/cleaner/native.rs`, `win/page.rs` and `win/slider.rs` in a small scratch crate for `x86_64-pc-windows-msvc`.

## Adding a utility to the "Other" tab

1. In `crates/core/src/tools/mod.rs`, add an `Id` and describe it: name, summary and any options. The tab builds its card from this.
2. Implement the `Tool` trait (`is_on`, `start`, `stop`) in `crates/panel/src/mac/tools/` and `crates/panel/src/win/tools/`.
3. Add it to `all()` in each `tools/mod.rs`.

A tool holds nothing until it is switched on, and the app calls `stop` when it quits.

## Safety rules for Cleaning Mode

Keep all of these when changing it: a time limit that always applies; a keyboard way out; ending on screen lock, sleep and quit; input handlers that die with the process; and a watchdog that exits the process if it stops responding.

## Testing

Builds with the `test-hooks` feature read `BLANKR_TEST_DIR` (and on macOS a separate bundle id), keep all data there, open without taking focus, and never block real input. Release builds contain none of this. `scripts/test-windows.ps1` drives the Windows app this way, including real recordings of a build machine's screen into a test folder; `cargo run -p blankr-recorder --example record` records on either system without the panel.

When testing the recorder on your own Mac, set `CFFIXED_USER_HOME` to a scratch folder and `BLANKR_TEST_DESKTOP_ONLY=1`, which records only the wallpaper and Dock. Test builds make a tone instead of opening the microphone; `BLANKR_TEST_MICROPHONE=denied` shows a refusal.

## Dependencies

Apple bindings (`objc2`), Microsoft bindings (`windows`, `webview2-com`), `rusqlite` (macOS uses the system SQLite; Windows builds it in), `serde` / `serde_json`, `pulldown-cmark` and `regex-lite`. Think twice before adding another.
