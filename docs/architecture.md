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

## Quit Apps on Close (macOS)

A timer that exists only while the switch is on (`mac/apps/close.rs`; it keeps running when the panel is hidden, and starts and stops the moment the switch changes or at launch). Windows are never counted from one list alone:

1. **Window server, cheap, every 1.5 s.** `CGWindowListCopyWindowInfo(OptionAll)` is full of things that are not windows: menu-bar-sized strips, 64-point helpers, transparent windows, and windows an app closed but still holds. `core::apps::is_window` keeps layer 0, visible, at least 100 by 100 points. Windows belong to the process that made them, so helper processes (Chrome, Electron) are mapped to their app by the folder their program lives in. A window that is not on screen counts only if the window server puts it on another desktop (`CGSCopySpacesForWindows`, looked up by name with `dlsym`; without it such windows are all counted, which only makes the watcher more careful). Hidden (⌘H) apps are skipped.
2. **`core::apps::CloseWatch`** needs an app to have shown a window, then none on two checks in a row (3 s) before it is a candidate. Menu bar, protected (`com.apple.*`, this program and the other product) and "Keep running" apps are never watched.
3. **Accessibility confirms**, only for candidates, on a short-lived thread (`mac/apps/ax.rs`, 0.25 s timeouts): the app's own `AXWindows` (minimised windows included, tiny helpers and the desktop left out) and `AXExtrasMenuBar` (a menu bar item). An app is asked to quit, with `terminate()` and never forced, only when both views say none. Accessibility cannot see other desktops, which is why the window server's view is kept. An unreadable answer means "stay".
4. **Asked once.** After the request the app stays "asked" until it shows an ordinary window of its own (`AXStandardWindow`), so an app that refuses, or shows its own "Quit?" question, is not asked in a loop.

The permission is checked on every tick, so allowing it in System Settings works at once. Without it the switch stays on, the line under it says "Waiting for the Accessibility permission." with an **Allow...** button (opens Privacy > Accessibility; the program to turn on is `product().panel_program`), and nothing is quit. Limits: an app that keeps a second, normal-size window open for good never quits; real-app tests could not close windows on other desktops. Test builds add `testCloseSet`, `testKeepRunning`, `testCloseTick` and `testCloseState` notifications and write decisions to `close-test.log` in the data folder; `BLANKR_TEST_MANUAL_TICKS=1` stops the timer from ticking on its own.

## Memory card (App Manager)

A card at the top of the App Manager's list: one line ("RAM 5.9 / 8 GB · Pressure Normal · Swap 1.2 GB") that opens to a RAM bar (in use, compressed, available), labelled rows and a separate swap bar. All derivations, wording and tests are in `core/src/memory.rs`; `mac/apps/memory.rs` and `win/apps/memory.rs` read the system and paint. Nothing has a timer of its own: the figures are read in the App Manager's 3-second refresh while the tab is visible. Anything the system cannot give reads "Not available"; nothing is guessed. Whether the card is open lasts until the program quits.

macOS (definitions follow Activity Monitor):

- **Memory used** = app memory (internal pages minus purgeable) + wired + compressed. **Cached files** (file-backed + purgeable pages) are not counted as used. **Available** = physical memory minus used, so free pages plus cached files.
- **Compressed** = `compressor_page_count` (RAM the compressor occupies); "saves" is the stored data size (`total_uncompressed_pages_in_compressor`) minus that.
- **Pressure** = `kern.memorystatus_vm_pressure_level` (1 Normal, 2 Warning, 4 Critical); only if that cannot be read, the free percentage `kern.memorystatus_level` (40 and up Normal, 15 to 39 Warning, lower Critical). The small bar fills with `100 - kern.memorystatus_level`.
- **Swap used** = `vm.swapusage` used. The swap file has no fixed limit, so its size is only mentioned in a tooltip and the swap bar compares used swap with the size of the RAM.
- **Swap activity** = swap-outs and swap-ins since the previous reading (bytes per second) and since start-up. Page-ins are not shown because most are ordinary file reads. Virtual size is not shown: it is a huge number with no meaning for a person.

Windows:

- **Physical memory** and **Available**: `GlobalMemoryStatusEx`; **In use** is the difference (compressed memory is inside it).
- **Commit** (the virtual memory figure) and the page file sizes: `GetPerformanceInfo` and `EnumPageFilesW`.
- **Compressed**: working set of the "Memory Compression" process; "Not available" when Windows refuses to show it.
- **Pressure** is an estimate (Windows has none): High if under 10% is available or 90% of the commit limit is promised, Rising under 20% or 75%, otherwise Normal.

## Recorder

`recorder` is self-contained: it knows nothing about the panel. `lib.rs` holds what both systems share (sizes, file names, timing, safe delivery of files), `session.rs` the state a panel shows, and `text.rs` the wording. The panel adds only the tab, the area picker and the recording indicator.

A recording is written to **Recordings in progress** in the app's data folder in a form that stays readable if the program dies (a fragmented QuickTime file on macOS, a fragmented MP4 on Windows). When it ends, the pictures are copied, without encoding them again, into an ordinary MP4 that is moved to the Desktop under a name that doesn't exist yet. Only then is the unfinished file removed. Leftovers are saved at the next start. Nothing is held while nothing records: no stream, no encoder and no thread.

Sound (`audio.rs`) takes a simpler road. Each system's code hands over 16-bit, one-channel, 48 kHz samples, which shared code writes to a WAV file as they arrive: a WAV cut off by a crash only needs its header corrected. When the recording ends, the system's encoder makes an M4A from it, and the WAV is removed only after the M4A's length shows that all of it is there. The same code keeps the level bars the panel draws, which it reads only while they are on screen.

## Cleaner

Removes an app together with what it left behind, and clears clutter. It only frees disk space; it makes no speed claims. Nothing scans, measures or polls while the tab is hidden.

All rules are in `core/src/cleaner/` with their tests; the panel's `cleaner.rs` files only draw and do what core cannot (move to the Trash or Recycle Bin, read the registry, run an uninstaller).

- `safety.rs` is the gate. A path is accepted only as a **direct child of a short list of folders** (caches, logs, Application Support and so on, `/Applications`, the Trash, the user temp folder), with a name that is not protected (system items, `com.apple.*`, hidden names, this program's own data), owned by the current user. Nothing follows a link. `Policy::check` looks at the text, and `Policy::authorize` also looks at the disk and runs again, for every item, immediately before removal. Only what is already in the Trash is ever deleted for good.
- `places.rs` matches strictly: the exact bundle identifier, the identifier followed by a full stop, or (in the few folders named after apps) the exact app name. Leftovers are "safe" (caches, logs, saved state) or "may hold your data" (everything else, never ticked for you).
- `clutter.rs` lists categories by age and ownership, marks items somebody else owns with a lock up front (`Item::locked`), and has the share and tick maths the cards draw (`share`, `CategoryResult::tick`, `Tick`); `remove.rs` removes through a `Remover`; `flow.rs` is the one cleanup flow (below); `elevate.rs` is the password step; `report.rs` has the sizes and the wording; `uninstall.rs` reads Windows' registered uninstall commands.
- **The tab's look** (`panel/src/mac/cleaner/cards.rs`, `cleaner.rs`): a summary card above the list in Clutter (big total, one caption line, a bar while scanning or cleaning, the one button that moves on); one soft glass card per category (or class of an app's leftovers) with its own symbol and colour, count, size, a thin bar for its share of the total, a tick that shows a mixed state, and a disclosure that opens its items (icon, name, size, tick, lock). Results are three kinds of card: done (green), needs your password (amber, with its button) and could not be removed (red, with the reason). Cards and bars draw in `drawRect`, so colours follow light and dark at once. Motion is Core Animation only (the system's progress bar, a table row fade and slide when a cleanup ends) and is skipped when Reduce Motion is on. Rows are built at the list's real width (`cw()`).
### Permissions: what is done when something can't be removed or read

Every item that is still there is recorded with a **reason** (`access.rs`, platform-neutral, tested from error numbers and file flags), in plain English, with its path. The result screen has "Removed" and "Still here"; the headline never reads as all done while anything remains ("Moved 12 of 15 items to the Trash. 3 could not be removed."). An item that is already gone counts as done.

| Reason | What it means | What is offered |
|---|---|---|
| Privacy (EPERM in `~/Library/Containers`, `Group Containers`, Safari, Mail, app bundles...) | macOS privacy protection | **Full Disk Access**, guided |
| Needs admin (EACCES, another owner, `/Library`) | other user or administrator | Asked for automatically, once, in the same cleanup; **Remove with password** if it was declined |
| System protected (`SF_RESTRICTED`, immutable flags, SIP paths) | cannot be removed from here | An explanation only. Nothing tries to get around it |
| In use, read-only, other | busy or odd | **Try again** (only these items) |

- **Full Disk Access** is never asked for up front: only after a failure of that class, or when a scan skipped folders. The button opens `x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles` (works on macOS 13 and later; if it is refused, Privacy & Security opens). The steps name the program as System Settings lists it (`Product::panel_program`; for blankr. it is the helper inside blankr.app, and "Show in Finder" reveals it to be dragged in). Whether access exists is found by a quiet read of `~/Library/Safari` (then Mail, Messages, Suggestions), which macOS refuses without asking anybody; Desktop, Documents, Downloads, Photos and Containers are never probed. It is checked again when the panel gets the keyboard back. macOS applies the access to a process only after it restarts, so if the user says it is on and the probe still says no, "Restart to apply" starts the same bundle again (a fixed `/bin/sh` waiter gets this process's number and the bundle path as arguments, waits for the exit, then runs `open`, so two copies never run). A recording, Keep Awake or Cleaning Mode that is on is named and the user may wait.
- **Administrator password: one flow** (`flow.rs`). The user presses Clean or Move to Trash once; the confirmation says that macOS will ask for the Mac password (or Touch ID) once, for the items marked with a lock. Then: (1) everything that needs no password is moved to the Trash; (2) the items that failed for want of the password and were announced by the confirmation are collected; (3) if there are any, and the user did not press Stop, the system's own dialog is shown once for all of them; what it removes is added to the same outcome, so there is one report. Declining leaves them in "Still here" with "Remove with password..." (`authenticate`, the same step again). Emptying the Trash is never elevated: something in the Trash that belongs to somebody else is not ticked, shown with a lock, and the confirmation says Finder can empty it.
- **How the password is asked** (`elevate.rs`): one `osascript` call, AppleScript `do shell script ... with administrator privileges`. It shows the system's authorisation dialog (password; Touch ID or Apple Watch where the Mac supports them) and needs no Automation permission. This program never sees, asks for or stores the password. What runs as root is **fixed**: `ROOT_SCRIPT`, a short `/bin/sh` script passed as one argument (never built from outside text). For each item it checks again (a full path, no `..` or `.`, directly inside one of the allowed folders, a name that is not protected or hidden or `com.apple.*`, not a link, no link above it, no SIP or lock flag, on the same disk as the Trash), then `mv -n`s it to a name that is not taken in the user's own `~/.Trash` (so it is one rename, never a recursive delete) and `chown`s it to the user, so the user can empty the Trash later. No `rm`, no `sudo`, no helper tool. Every path is its own argument, quoted by AppleScript's `quoted form of`. The cost: "Put Back" does not know where an item came from. Refused alternatives: Finder scripting (an extra Automation prompt, and it is not something an app can rely on to authenticate for items it did not make), `AuthorizationExecuteWithPrivileges` (deprecated) and a privileged helper (`SMJobBless`: far too heavy). Immediately before the request `Policy::authorize_elevated` runs again; afterwards the disk, not the script's answer, decides what was removed, and a refusal is shown in plain words. The dialog's sentence names the product (`Product::name`) and no item.
- **System-wide leftovers** (`/Library/Application Support`, `Caches`, `Logs`, `Preferences`, `LaunchAgents`, `LaunchDaemons`, `PrivilegedHelperTools`) are found only for the exact bundle identifier or exact app name, shown with a lock and "needs your password". Only caches and logs are ticked; background services are never ticked and are explained. The confirmation says the password will be asked.
- **Try again** retries only the items that failed, each gated again. The list (`pending.rs`) is kept for the visit and in `cleaner-waiting.txt` inside the product's own data folder, so it survives the restart that Full Disk Access needs; on the next visit "N items from your last cleanup are still waiting. Try again / Dismiss" appears. Every path is gated again when read back, and nothing in the file is trusted.
- **Scans** record the folders they could not read (`Skipped`) and say "N folders were skipped because macOS keeps them private". After access is granted, "Scan skipped folders" reads only those folders and merges the answer into the results (`Scan::merge`, `merge_found`), keeping the user's ticks.
- **Windows** uses the same data model: access denied, sharing violation (in use), read-only and write-protect are classified, and "Try again" retries only the failed items. Items that need administrator rights get **Remove as administrator** on the result page, which uses Windows' own prompt (`core/src/cleaner/winelevate.rs`, `panel/src/win/cleaner/native.rs` and `elevated.rs`):
  1. The panel makes a per-run folder `<data folder>\elevated\<random token>` with an access list that lets only the user, Administrators and SYSTEM in (`CreateDirectoryW` with an SDDL descriptor; not inherited), writes `request.txt` (the paths, sizes and the user's AppData roots, escaped, one record per line) and an empty `result.txt` the user owns.
  2. It starts **its own panel program again** with `ShellExecuteExW` and the `runas` verb and `--elevated-remove "<folder>" <token>`. Windows shows the UAC prompt and takes any credential (Windows Hello, PIN, password, secure desktop); this program never sees or stores one. The program's manifest is unchanged (`asInvoker`): elevation happens only this way. Closing the prompt (error 1223) means nothing changed, and it is not asked again by itself. No administrator account, or a rule that forbids it, is reported in words.
  3. `win::run` hands that start to `cleaner::run_elevated` **before** `start_up`, the single-copy lock, the tray, hotkeys or any window, so it can never become a second panel; it ends with the job. Both products get this through the shared entry point.
  4. The elevated copy checks everything again, as if nobody had before: the token must match the command line; the AppData roots must be this account's own or `X:\Users\<name>\AppData\...` of one profile; every item must pass `Policy::windows` and `Policy::authorize_elevated` (a direct child of an allow-listed folder, not protected, not a link, no `..`); only moves to the Recycle Bin are accepted, never a permanent delete. It moves what passes to the Recycle Bin with `IFileOperation`, writes `result.txt` and exits. Even a tampered request can therefore remove only the kinds of items the Cleaner lists anyway, and the answer is advisory: the panel looks at the disk to decide what was removed.
  5. Items that even an administrator may not remove (owned by the system) are reported as "protected by Windows", never worked around. If a standard user types an administrator's credentials, the items go to **that account's** Recycle Bin (never deleted for good) and the page says so.
  The run folder is deleted afterwards, and any left by a crash at the next run. Permanent deletion (emptying the Recycle Bin) is never elevated.
- Never done, on any system: clearing flags, switching off or working around SIP or TCC, editing the TCC database, installing a helper, using `sudo`.
- **What cannot be removed**, said plainly and never worked around: items protected by SIP or a lock flag, privacy-protected places without Full Disk Access, sealed system volumes, and what the system refuses even with the password (reported as protected).
- Test builds: `BLANKR_TEST_REMOVE_ERRNO`, `BLANKR_TEST_FDA_FILE`, `BLANKR_TEST_ELEVATE=decline|fail|move` (and `BLANKR_TEST_SLOW`), `BLANKR_TEST_TRASH`, `BLANKR_TEST_LOCKED` (items named "locked" stand in for ones somebody else owns), `BLANKR_TEST_TEMP` and `BLANKR_TEST_HOME_APPS_ONLY` stand in for the system's refusal, access, the password prompt, the Trash, the other owner and the real temp and application folders (all behind `test-hooks`); the script steps `primary`, `tickall`, `bottom`, `expand:all|<category>`, `untick:<category>`, `act:<Button>` drive the tab. Run the test copy from a bundle under `target/` with `CFFIXED_USER_HOME` set to a made-up home and `BLANKR_TEST_OFFSCREEN=1`; the pictures it saves are transparent, so lay them on a light or dark background to look at them.
- The elevated script is tested for real as the current user (`elevate.rs`, macOS only): the AppleScript is compiled with `osacompile`, and hostile names (spaces, quotes, `$(...)`, newlines, tabs, accents, emoji, leading dashes, `*`) are moved through the same `osascript` and `sh` into a made-up home, plus its refusals (links, `..`, protected names, locks, wrong user or home). Only the root part, and the dialog itself, cannot be exercised.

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
