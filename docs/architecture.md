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
| Panel | `blankr.app/Contents/Helpers/blankr.app`, with the app's own identifier | `blankrPanel.exe`, beside the editor |
| Login item | `blankr.app/Contents/Library/LoginItems/blankr. panel.app`, a few lines that start the panel | A registry value that starts the panel |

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

## Pasting from history

`mac/paste.rs` and `win/paste.rs`. Choosing an entry writes it to the clipboard first, so every failure leaves it there to paste by hand. Then, if "Paste straight away after choosing" is on (the default for new installations):

1. **Where to.** The program in front; if that is this program, the last other one (noted when the panel opens and whenever programs change).
2. **Can it?** No Accessibility permission, or on Windows a program run as administrator, or nothing to paste into: the panel stays open and says why under the list.
3. **Step aside.** The panel closes at once. On macOS it never activated this program, so the app still has its window and field; on Windows the target is given the front first, while the panel still may do that.
4. **Press.** Only once the target is seen in front and the modifier keys used to choose are let go. If the target never comes back, the panel reopens and says so.

On macOS the key pressed for ⌘V is the one that types "v" in the current keyboard layout (Dvorak differs). ⌘ is pressed and released as a key of its own around it: a V that only carries the ⌘ flag leaves macOS believing ⌘ is still down. Pictures go back as PNG and TIFF. Test builds press keys only in apps named by `BLANKR_TEST_PASTE_ONLY`, never when running on a private clipboard, and `BLANKR_TEST_NO_ACCESSIBILITY` pretends the permission is missing.

## Appearance

Two settings, shared by editor and panel and announced from whichever changes them: the theme (System, Light or Dark) and how much shows through. `core/src/theme.rs` holds both, with the one tint strength used over the whole window.

**System follows live.** With System chosen, nothing is read only at start-up. On macOS the panel listens for `AppleInterfaceThemeChangedNotification` (and the accent colour one), waits a moment for the system to finish, then re-applies the glass, has every view draw again and refreshes the menu bar icon and settings page. Colours are dynamic `NSColor`s resolved when a view draws (`ui/src/mac/mod.rs::dynamic`), never cached as `CGColor`s, so Light and Dark forced from the settings go through the same paths. On Windows, `WM_SETTINGCHANGE` "ImmersiveColorSet" re-reads `AppsUseLightTheme`, sets the DWM dark-mode attribute and backdrop, repaints every window and re-picks the tray icon. The pure choices are tested: `Appearance::is_dark` (setting plus system flag) and `mark::tray_ink` (icon colour for the taskbar).

**The menu bar and tray icon** is the product's brand mark in one colour, not the full-colour app icon. `core/src/mark.rs` holds each product's mark as a few shapes (a line, a bowl, a dot) on the 1024 canvas of its icon artwork; `Product::mark` says which one is in use, so shared code never names a product. macOS draws the shapes into a template `NSImage` (`ui/src/mac/mark.rs`, 18 pt, redrawn at every screen scale), so the system tints it for light, dark and wallpaper-coloured menu bars and when highlighted. Windows rasterises the same shapes at the tray's size (`Mark::coverage`) in white or near-black, whichever `SystemUsesLightTheme` calls for, and sends `NIM_MODIFY` when that setting changes. There are no extra image files to keep in step. If a product's artwork changes shape, change its `Mark` constant.

The system draws the blur itself (`ui/src/mac/glass.rs`, `ui/src/win/glass.rs`), so glass costs these programs nothing while nothing moves, and a solid window has no glass at all. Everything above the material is drawn without a fill of its own, so the glass looks the same everywhere.

## System Monitor

`monitor` reads the computer only when the panel asks, which it does every two seconds while the tab is on screen and never otherwise. Slow-changing values are read less often. The library also decides where every gauge, chart and line of text goes (`scene.rs`); each platform only paints those shapes, so both show the same page.

## The App Manager's list

The list of running apps is read in the background and never makes the tab wait. The rules are in `core/src/list_state.rs` (pure, tested, no clock of its own); `mac/apps.rs` draws.

- **Showing the tab** draws the last answer at once (kept while the program runs: names, ids and memory, a few KB), refreshes the Memory card, and starts a read in the same moment. A 3-second timer then repeats it, only while the tab is in view. Hidden: no timer, no work, 0% CPU.
- **A read** is split in two. The main thread asks `NSWorkspace` for the apps (a short in-memory list). The slow part, listing every process and reading the memory of those that belong to an app (`read::measure`, libproc only, no AppKit), runs on the utility-priority global queue and sends its answer back to the main queue. One read runs at a time: a tick that finds one running is skipped (a quit/force quit asks for one more afterwards). A read stuck for 20 s is given up on.
- **An answer is dropped only if it belongs to a read that was given up on**, never because of what the tab is doing: it is stored even while hidden and drawn at the next visit. (The first version tested "is the timer running" before the timer existed, so every visit started empty for up to 3 s.)
- **Sign.** "Updating..." with a small spinner shows when there is nothing to show yet and the read has run 150 ms, or when the answer is over 2 s old and the read has run 400 ms; once up it stays 600 ms. A fast read never shows it. The empty message ("No apps are open.") needs a finished read that found none.
- **Cache.** The answer stays. The rows, with their icons, are let go 60 s after the tab was hidden, or at once on a memory-pressure notice (`mac/apps/pressure.rs`, a `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` source; a kernel notice, nothing runs until it fires) while the tab is hidden. The next visit rebuilds them from the answer.
- Test builds: `testApps` notification with `tab:<name>`, `state:<file>` (rows, phase, sign), `pressure`, `bench:<file>` (times each part of a read); `BLANKR_TEST_SLOW_READ_MS` slows the background read to look at the sign.
- Windows (`win/apps.rs`) has not been moved to these rules yet: it reads synchronously on the UI thread (ToolHelp snapshot, `EnumWindows`, per-process memory, `SHGetFileInfo` icons) in `on_show` and every 3 s, and drops the list and icons on hide, so the tab can stall rather than show nothing. Moving it means the same split (a worker thread posting the answer back with a window message) using `core::list_state`; it needs a Windows build to test.

## Quit Apps on Close (macOS)

A timer that exists only while the switch is on (`mac/apps/close.rs`, every 1.5 s with room for macOS to coalesce it; it goes on when the panel is hidden). It needs **no permission**: the window server says enough about each window. The Accessibility permission only adds a second opinion before a quit.

**What a check reads** (`mac/apps/windows.rs`). `CGWindowListCopyWindowInfo(OptionAll)` lists far more than windows. Helper processes (Chrome, Electron, WPS) are counted with their app by the folder their program lives in. A window under 100 by 100 points, fully transparent or below the normal layer is ignored. For the rest that are not on screen, private window server calls looked up with `dlsym` say whether it is still placed in a desktop's window order, which desktops it belongs to, and two tags. Measured on macOS 27 with test apps:

| The window was | placed | tag | counted as |
|---|---|---|---|
| on screen | yes | | a window |
| on a desktop not in view (full screen too) | yes | | a window on another desktop |
| minimised | no | bit 60 | a minimised window |
| hidden with its app (⌘H) | no | bit 39 | hidden |
| ordered out and kept (every Qt app does this) | no | none | **a leftover: not a window** |
| closed | no desktop | | **a leftover** |

Windows above the normal layer (alerts, "Save changes?" boxes, floating palettes) keep the app too. Where the system will not say (older than macOS 26 for the tags, or a missing call), the window is "cannot tell" and the app stays unless Accessibility settles it.

**The decision** (`blankr_core::apps::CloseWatch`, tested without any system). An app is asked to quit when it was seen with a window, and then two checks in a row find none (four while it is new), it has finished starting, it is not on the "Don't Quit on Close" list, not from Apple or part of this program, not a declared menu bar or background program (`LSUIElement`, `LSBackgroundOnly`), still shows in the Dock, and no other running app says it lives inside it. With Accessibility working, a short thread first asks the app for minimised windows (`mac/apps/ax.rs`). Then one last look, and a normal `terminate()`: never forced, so an app may ask about unsaved work. An app that stays is asked again only after it has had a window open again; nothing exempts an app for good. Nothing is counted while the screen is locked or asleep, or another user's session is in front.

**Diagnostics.** One line in the unified log per change of what is known about an app, never per check and never with a window title: subsystem the product's id, category `quit-on-close`. zsh has a `log` command of its own, so give the full path:

    /usr/bin/log show --last 5m --predicate 'category == "quit-on-close"'

Each line has the app, a reason (`has-window`, `no-windows-counting`, `checking-accessibility`, `asked-to-quit`, `asked-and-still-running`, `window-on-another-desktop`, `minimised-window`, `hidden-with-its-windows`, `dialog-or-panel-open`, `window-out-of-sight-cannot-tell`, `menu-bar-or-background-app`, `another-app-runs-inside-it`, `no-window-seen-yet`, `excluded`, ...) and the window counts. A quit reads `asking it to quit (normal quit, never forced)` and then `it has quit, 1.4 s after being asked`. The same reason is the tip on the app's row in the App Manager.

Limits: an app that was already without a window when the switch went on is left alone until it has had one; a regular app that keeps a normal-size window open for good never quits; a window of an app that was ordered out on purpose (to come back later) is treated as closed. Test builds add `testCloseSet`, `testKeepRunning`, `testCloseTick` and `testCloseState` notifications and write to `close-test.log` in the data folder; `BLANKR_TEST_MANUAL_TICKS=1` stops the timer, `BLANKR_TEST_ONLY=<id prefixes>` limits what is watched (so a test cannot touch the apps someone is using) and `BLANKR_TEST_IGNORE_LOCK=1` ignores the locked screen.

Windows does not have the switch: closing a window there normally ends its program already, and what stays behind is usually meant to (a tray program that hid its window), which cannot be told apart reliably from outside.

## Memory card (App Manager)

A card at the top of the App Manager's list: one line ("RAM 5.9 / 8 GB · Pressure Normal · Swap 1.2 GB") that opens to a RAM bar (in use, compressed, available), labelled rows and a separate swap bar. All derivations, wording and tests are in `core/src/memory.rs`; `mac/apps/memory.rs` and `win/apps/memory.rs` read the system and paint. Nothing has a timer of its own: the figures are read in the App Manager's tick (when the tab is shown, then every 3 seconds) while the tab is visible. Anything the system cannot give reads "Not available"; nothing is guessed. Whether the card is open lasts until the program quits.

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
- **The tab's look** (`panel/src/mac/cleaner/cards.rs`, `cleaner.rs`): in Clutter a compact summary row stays above the list while the list scrolls under it: the total in tabular digits, one short line (the longer explanation is the (i) tooltip), a bar only while scanning or cleaning, and the buttons (Scan / Clean / Stop / Rescan / Try again). Each category is one collapsed row (symbol, name and count, a bar for its share, size, tick, chevron), so all of them fit one screen; opening one closes the last, lists its first six items, and "Show all" lists up to 40. Columns are measured from the right edge so every row lines up. Anything that needs the Mac's password is marked with a small amber lock (per item), and a lock-shield button with a count sits on the category row and, for everything, in the summary row; it starts the same one-prompt flow as Clean for just those items (`Inner::lock`; after a cleanup it runs `authenticate` on what is waiting). Results are short cards: done (green check), needs your password (amber lock, with the lock button) and could not be removed (red mark, with the reason). Two more, on Clutter and an app's result alike: **App Management** ("Open Settings", at `Fix::AppManagement.settings_url()`, and "Try again") and **Locked** ("Unlock and remove" on each item, which asks in the card before it calls `flow::unlock_and_clean`). Cards and bars draw in `drawRect`, so colours follow light and dark at once. Motion is Core Animation only (the system's progress bar, a table row fade and slide when a cleanup ends) and is skipped when Reduce Motion is on. Rows are built at the list's real width (`cw()`). The apps section keeps its roomier cards.
### Permissions: what is done when something can't be removed or read

Every item that is still there is recorded with a **reason** (`access.rs`, platform-neutral, tested from error numbers and file flags), in plain English, with its path. The result screen has "Removed" and "Still here"; the headline never reads as all done while anything remains ("Moved 12 of 15 items to the Trash. 3 could not be removed."). An item that is already gone counts as done.

| Reason | What it means | What is offered |
|---|---|---|
| Needs admin (EACCES, another owner, `/Library`) | other user or administrator | Asked for automatically, once, in the same cleanup; **Remove with password** if it was declined |
| Privacy (EPERM in `~/Library/Containers`, `Group Containers`, Safari, Mail, items carrying `com.apple.macl`, and what still fails with EPERM after the password) | macOS privacy protection | **Full Disk Access**, guided |
| App Management (EPERM on another developer's `.app`) | macOS 13+ protects app bundles, even from the administrator | **App Management** pane (`Privacy_AppBundles`), guided (`Fix::AppManagement`, `Fix::settings_url`) |
| Locked (`uchg` or `uappnd`, set by the owner) | the owner's flag, not macOS | **Unlock and remove**, one confirmed item at a time (`flow::unlock_and_clean`) |
| System protected (`SF_RESTRICTED`, `SF_IMMUTABLE`, `SF_APPEND`, `SF_NOUNLINK`, `UF_NOUNLINK`, SIP paths) | cannot be removed from here | An explanation only. Nothing tries to get around it |
| In use, read-only, other | busy or odd | **Try again** (only these items) |

- **Full Disk Access** is never asked for up front: only after a failure of that class, or when a scan skipped folders. The button opens `x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles` (works on macOS 13 and later; if it is refused, Privacy & Security opens). The steps name the app as System Settings lists it: macOS counts what the panel does as done by the outermost app, so for blankr. that is **blankr.** itself (not the helper inside it), and "Show in Finder" reveals that app to be dragged in. Whether access exists is found by a quiet read of `~/Library/Safari` (then Mail, Messages, Suggestions), which macOS refuses without asking anybody; Desktop, Documents, Downloads, Photos and Containers are never probed. It is checked when the tab is shown and when the panel gets the keyboard back. macOS applies the access to a process only after it restarts, so if the user says it is on and the probe still says no, "Restart to apply" starts the same bundle again (a fixed `/bin/sh` waiter gets this process's number and the bundle path as arguments, waits for the exit, then runs `open`, so two copies never run). A recording, Keep Awake or Cleaning Mode that is on is named and the user may wait.
- **Administrator password: one flow** (`flow.rs`). The user presses Clean or Move to Trash once; the confirmation says that macOS will ask for the Mac password (or Touch ID) once, for the items marked with a lock. Then: (1) everything that needs no password is moved to the Trash; (2) the items that failed for want of the password and were announced by the confirmation are collected; (3) if there are any, and the user did not press Stop, the system's own dialog is shown once for all of them; what it removes is added to the same outcome, so there is one report. Declining leaves them in "Still here" with "Remove with password..." (`authenticate`, the same step again). Emptying the Trash is never elevated: something in the Trash that belongs to somebody else is not ticked, shown with a lock, and the confirmation says Finder can empty it.
- **How the password is asked** (`elevate.rs`): one `osascript` call, AppleScript `do shell script ... without altering line endings with administrator privileges`. It shows the system's authorisation dialog (password; Touch ID or Apple Watch where the Mac supports them) and needs no Automation permission. This program never sees, asks for or stores the password. What runs as root is **fixed**: `ROOT_SCRIPT`, a short `/bin/sh` script passed as one argument (never built from outside text). For each item it checks again (a full path, no `..` or `.`, directly inside one of the allowed folders (the same list as the gate; a test keeps them equal), a name that is not protected or hidden or `com.apple.*`, not a link, no link above it, no system flag, on the same disk as the Trash), then `mv -n`s it to a name that is not taken in the user's own `~/.Trash` (one rename, never a recursive delete), **checks that it really moved** (`mv -n` can exit 0 and do nothing) and `chown -R`s it to the user. For an item the user confirmed for unlocking it first clears the owner's `uchg`/`uappnd` flags, never a system flag. No `rm`, no `sudo`, no helper tool. Every path is its own argument, quoted by AppleScript's `quoted form of`. The cost: "Put Back" does not know where an item came from.
- **The answer is per item** (`elevate.rs`: `parse_items`, `Verdict`, `reason_after_password`). The script prints one `BLANKR<TAB>number<TAB>status<TAB>code<TAB>text<TAB>extra` line per item, by the item's number (never its path, so a name with a newline cannot confuse the reader). AppleScript returns the output with carriage returns, which the reader accepts (the first version read lines only on line feeds and lost every refusal after the first line). What failed is reclassified from the code and from the disk, never from a guess: flags first (system flag: protected; owner's flag: locked), then `eperm` on another developer's app: App Management; `eperm` in a private place or on an item with `com.apple.macl`, or `eperm` that nothing else explains: Full Disk Access; an access control list: said so; `ebusy`: in use; `erofs`: read-only; another disk: move it in Finder. The report never says done while any selected item is still on the disk.
- **Root does not get past macOS privacy protection.** The program macOS holds responsible for the script is this one (it started `osascript`), so after the password a protected item still fails with "Operation not permitted" unless this program has Full Disk Access (or, for apps, App Management). That is reported with the right Settings page (`docs/cleaner-privileges.md`). Refused alternatives, with reasons, are in that file: Finder scripting, `AuthorizationExecuteWithPrivileges`, and a privileged helper (`SMAppService` or `SMJobBless`: needs a real signing identity and leaves a root program running). Immediately before the request `Policy::authorize_elevated` runs again; a running app is not sent (asked to quit, as Finder does). The dialog's sentence names the product (`Product::name`) and no item.
- **System-wide leftovers** (`/Library/Application Support`, `Caches`, `Logs`, `Preferences`, `LaunchAgents`, `LaunchDaemons`, `PrivilegedHelperTools`) are found only for the exact bundle identifier or exact app name, shown with a lock and "needs your password". Only caches and logs are ticked; background services are never ticked and are explained. The confirmation says the password will be asked.
- **Try again** retries only the items that failed, each gated again. The list (`pending.rs`) is kept for the visit and in `cleaner-waiting.txt` inside the product's own data folder, so it survives the restart that Full Disk Access needs; on the next visit "N items from your last cleanup are still waiting. Try again / Dismiss" appears. Every path is gated again when read back, and nothing in the file is trusted.
- **Scans** record the folders they could not read (`Skipped`) and say "N folders were skipped because macOS keeps them private". After access is granted, "Scan again" reads only those folders and merges the answer into the results (`Scan::merge`, `merge_found`), keeping the user's ticks. Items that can never be removed are not listed at all, and what failed for good is remembered (`gate.rs`, see [cleaner-privileges.md](cleaner-privileges.md)).
- **Windows** uses the same data model and the same compact rows (a top card with the buttons, one row per category, one open at a time, first six items, a lock button named "Remove as administrator" in the top card, on a category that has such items and on the needs-permission result; the page scrolls as a whole, there is no pinned header): access denied, sharing violation (in use), read-only and write-protect are classified, and "Try again" retries only the failed items. Items that need administrator rights get **Remove as administrator** on the result page, which uses Windows' own prompt (`core/src/cleaner/winelevate.rs`, `panel/src/win/cleaner/native.rs` and `elevated.rs`):
  1. The panel makes a per-run folder `<data folder>\elevated\<random token>` with an access list that lets only the user, Administrators and SYSTEM in (`CreateDirectoryW` with an SDDL descriptor; not inherited), writes `request.txt` (the paths, sizes and the user's AppData roots, escaped, one record per line) and an empty `result.txt` the user owns.
  2. It starts **its own panel program again** with `ShellExecuteExW` and the `runas` verb and `--elevated-remove "<folder>" <token>`. Windows shows the UAC prompt and takes any credential (Windows Hello, PIN, password, secure desktop); this program never sees or stores one. The program's manifest is unchanged (`asInvoker`): elevation happens only this way. Closing the prompt (error 1223) means nothing changed, and it is not asked again by itself. No administrator account, or a rule that forbids it, is reported in words.
  3. `win::run` hands that start to `cleaner::run_elevated` **before** `start_up`, the single-copy lock, the tray, hotkeys or any window, so it can never become a second panel; it ends with the job. Both products get this through the shared entry point.
  4. The elevated copy checks everything again, as if nobody had before: the token must match the command line; the AppData roots must be this account's own or `X:\Users\<name>\AppData\...` of one profile; every item must pass `Policy::windows` and `Policy::authorize_elevated` (a direct child of an allow-listed folder, not protected, not a link, no `..`); only moves to the Recycle Bin are accepted, never a permanent delete. It moves what passes to the Recycle Bin with `IFileOperation`, writes `result.txt` and exits. Even a tampered request can therefore remove only the kinds of items the Cleaner lists anyway, and the answer is advisory: the panel looks at the disk to decide what was removed.
  5. Items that even an administrator may not remove (owned by the system) are reported as "protected by Windows", never worked around. If a standard user types an administrator's credentials, the items go to **that account's** Recycle Bin (never deleted for good) and the page says so.
  The run folder is deleted afterwards, and any left by a crash at the next run. Permanent deletion (emptying the Recycle Bin) is never elevated.
- Never done, on any system: clearing a flag the system set, switching off or working around SIP or TCC, editing the TCC database, installing a helper, using `sudo`. The one flag that is cleared is the owner's `uchg`/`uappnd`, for one item the user confirmed.
- **What cannot be removed**, said plainly and never worked around: items protected by SIP or a lock flag, privacy-protected places without Full Disk Access, sealed system volumes, and what the system refuses even with the password (reported as protected).
- Test builds: `BLANKR_TEST_REMOVE_ERRNO`, `BLANKR_TEST_FDA_FILE`, `BLANKR_TEST_ELEVATE=decline|fail|move` (and `BLANKR_TEST_SLOW`), `BLANKR_TEST_TRASH`, `BLANKR_TEST_APPMGMT` (apps are refused as without App Management), `BLANKR_TEST_TEMP` and `BLANKR_TEST_HOME_APPS_ONLY` stand in for the system's refusal, access, the password prompt, the Trash and the real temp and application folders (all behind `test-hooks`); the script steps `primary`, `tickall`, `bottom`, `open:<category>` (as a click would), `more:<category>`, `lock:<category index or -1>`, `unlock:<place in the report>`, `unlockgo:<place>`, `scanning:<category>`, `expand:all|<category>`, `untick:<category>`, `act:<Button>` drive the tab. Run the test copy from a bundle under `target/` with `CFFIXED_USER_HOME` set to a made-up home and `BLANKR_TEST_OFFSCREEN=1`; the pictures it saves are transparent, so lay them on a light or dark background to look at them.
- The elevated script is tested for real as the current user (`elevate.rs`, macOS only): the AppleScript is compiled with `osacompile`, and hostile names (spaces, quotes, `$(...)`, newlines, tabs, accents, emoji, leading dashes, `*`) are moved through the same `osascript` and `sh` into a made-up home, plus its refusals (links, `..`, protected names, locks, wrong user or home), owner's locks (`uchg`, `uappnd`) with and without the unlock, an access rule that denies deleting, big trees with links, hard links and read-only folders, a batch where one item fails, a taken Trash name, a `mv` that does nothing, and that every folder the gate lists is accepted. Only the root part, and the dialog itself, cannot be exercised.

- Tests build fake `Library` trees under `target/cleaner-tests` and inject the home folder. No test touches real files. The Windows panel can be type-checked on a Mac, without linking, by pointing the SQLite library at an empty folder: `LIBSQLITE3_SYS_USE_PKG_CONFIG=1 SQLITE3_LIB_DIR=<empty folder> scripts/cargo.sh clippy -p blankr-panel --target x86_64-pc-windows-msvc`.

## Permissions

### One program for macOS

Every permission is granted to **blankr.** (`com.blankr.app`), whichever of its two programs asks; buddi's are granted to **buddi** (`com.buddi.app`), which is a single program. The panel is an app inside the app with the same identifier, and both are signed with the same certificate, so their designated requirements are the same text (docs/signing.md).

| Permission (System Settings → Privacy & Security) | Used for | Listed as |
|---|---|---|
| Accessibility | Pasting from history, Cleaning Mode, optionally Quit Apps on Close | blankr. |
| Screen & System Audio Recording | Screen Recording | blankr. |
| Microphone | Audio Recording | blankr. |
| Full Disk Access, App Management | Cleaner | blankr. |
| Files and Folders (Desktop), Paste from Other Apps | Recordings, clipboard history | blankr. |

Evidence (macOS 27, throwaway bundles signed with the certificate, the subjects `tccd` logged as `AUTHREQ_SUBJECT`): with the panel's own identifier (up to 2.2.0) Accessibility and Input Monitoring belonged to `…app.panel` while Screen Recording, Full Disk Access and Microphone belonged to `…app`, so people had two entries to grant. With one identifier all of them are `…app`. Signing the inner bundle with the app's identifier while leaving its `CFBundleIdentifier` alone did not change the subject. App Management, Desktop and the clipboard were not measured.

What sharing an identifier costs, and how it is handled:

- LaunchServices would answer "open the panel" with the running editor: the editor asks for a new instance, and the panel ignores later copies of itself (`another_instance`). The panel opens the editor with `/usr/bin/open`. Opening `blankr.app`, or a document with it, still reaches the editor.
- Programs are told apart by the file name of their executable (`blankr_ui::mac::running_programs`).
- A login item is filed under an identifier, which the editor and panel would take from each other. It therefore belongs to the small program `blankr-login`, at the path and with the identifier (`com.blankr.app.panel`) the panel had, so items already switched on keep working; it starts the panel and ends. The panel runs it with `--login-item status|on|off` (`mac/login.rs`). System Settings → Login Items may show it as "blankr. panel"; it is not a permission and never asks for one.
- Windows has no permission list, so there is nothing to unify there.

### Accessibility

Every feature that needs it goes through `crates/panel/src/mac/permissions.rs`; nothing else calls `AXIsProcessTrusted`. The rules (once-per-identity prompting, stale-entry detection, when to poll, what may be reset) are plain code in `blankr_core::permissions`, with tests.

- `Accessibility::status()` asks macOS, silently. Cheap; the answer is live (no restart after granting).
- `Accessibility::request_once()` for the moment a person asks for the feature: shows macOS's own question at most once per code identity, remembered in preferences.
- `Accessibility::watch(on_change)` returns a guard. While at least one guard exists and the answer is "no", a 1.5 s timer checks; it also checks when the program becomes active and when the panel opens, and stops once granted. Hold a guard only while something on screen is waiting.
- `Accessibility::repair()` is the **Fix Permission** button, for an entry that is on in System Settings and does not match: it runs `tccutil reset Accessibility` for this program's own identifiers only, then asks again. Only a click calls it.
- `Accessibility::explain(what)` is the one plain-English sentence for every feature; `help()`, `open_settings()` and `panel_name_in_settings()` complete it.
- Each change of answer is written to the system log once: `/usr/bin/log show --last 5m --predicate 'eventMessage CONTAINS "blankr permissions"'`.

Windows: no permission list, but programs run as administrator are out of reach (keys, close messages, termination, hooks). `win/permissions.rs` has `Blocked`, the small mapping to plain English used by pasting, Cleaning Mode and the App Manager's Quit and Force Quit, instead of ignoring the refusal.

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
