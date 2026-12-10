# blankr.

A minimal notes app for **macOS** and **Windows**: open it, write, close. Nothing else in the way. Written in Rust, using each system's own controls, with no bundled browser and no account.

[![blankr. video: write and close a note, code and Markdown, Liquid Glass, the menu bar panel with screen and audio recording, and how version 2 measures up](docs/media/blankr-launch.jpg)](docs/media/blankr-launch.mp4)

<sub>▶ [Watch the 51-second video (MP4)](docs/media/blankr-launch.mp4).</sub>

## Download and install

| Your computer | Download |
|---|---|
| **Mac**, macOS 13 or later, Apple silicon or Intel | [blankr-macOS-universal.dmg](https://github.com/sabiqsabry/blankr/releases/latest/download/blankr-macOS-universal.dmg) |
| **Windows** 10 or 11, x64 (Arm PCs need Windows 11, which runs it by emulation) | [blankr-Windows-x64-Setup.exe](https://github.com/sabiqsabry/blankr/releases/latest/download/blankr-Windows-x64-Setup.exe) |
| Windows, without installing, x64 | [blankr-Windows-x64-portable.zip](https://github.com/sabiqsabry/blankr/releases/latest/download/blankr-Windows-x64-portable.zip) |

[All releases and checksums](https://github.com/sabiqsabry/blankr/releases) · [Product page](https://sabiq.dev/products)

One download holds everything: the editor and the menu bar / system tray panel. Nothing else needs installing.

**macOS:** open the disk image and drag **blankr.** into Applications.
**Windows:** run the installer. It installs for your account only and needs no administrator rights. The portable zip needs only unpacking.

**Updating from version 1 (macOS):** quit blankr., then drag the new app over the old one. Your open tabs and preferences carry over.

Want only the panel? [**buddi**](https://github.com/sabiqsabry/buddi) is the same panel as an app of its own.

**First launch.** The builds are not signed with a paid developer certificate, so both systems warn once.

- macOS: open **System Settings → Privacy & Security**, scroll down and click **Open Anyway**.
- Windows: in the blue SmartScreen box click **More info → Run anyway**.

## The editor

It opens as a compact, roughly square window that you can resize, maximize or take full screen, and it remembers where you left it.

- **Tabs** for several documents at once, restored the next time you open the app. Double-click a tab to rename it.
- **Auto-save.** Closing a tab or quitting saves it: back to the file it came from, or to your Desktop as `<title>.txt` (`.rtf` if it has formatting). Existing files are never overwritten.
- **Markdown** files open rendered; flip to the source with the pencil.
- **Code** in 80+ languages is highlighted, with line numbers. Read-only until you unlock it.
- **Find and replace**, and zoom (including a separate reading zoom for Markdown and code).
- **Quiet formatting:** bold, italic, underline, size, alignment, checklists and numbered lists.
- Optional line numbers, and an option to copy with or without line breaks.

Shortcuts use ⌘ on macOS and Ctrl on Windows.

## The panel

An icon in the macOS menu bar or the Windows system tray opens a small panel. It closes when you click the icon again, press Esc, click anywhere outside it, or switch to another program; closing only hides it, so recording and the other tools keep going. Switch it on from the editor's side panel; it can start when you sign in.

| Tab | What it does |
|---|---|
| **Quick Notes** | Notes that save as you type. |
| **Clipboard History** | Searchable history of text, images and files, with pins, limits, and excluded apps. Off until you turn it on. |
| **Recorder** | Record your screen (all of it or an area) to an MP4, or your voice to an M4A, straight to your Desktop. |
| **System Monitor** | Processor, memory, network, storage, graphics, battery, temperature and system details, with gauges and live charts. It reads the computer only while you are looking. |
| **App Manager** | Running apps with their memory use (an app's helper processes are counted together), plain Quit and confirmed Force Quit. An optional **Quit Apps on Close** switch (macOS, off by default) quits an app when its last window closes, with a list of apps to keep running. |
| **Cleaner** | Uninstall apps together with their leftover files, and clear caches, old logs, crash reports, temporary files and the Trash. You review everything first; items go to the Trash, and nothing runs until you press Scan. |
| **Other** | **Keep Awake** stops the screen turning off and the computer sleeping on its own. **Cleaning Mode** switches the keyboard (and optionally the pointer) off for up to five minutes while you wipe them. |

Computers differ in what they report; the monitor says **Not available** rather than guess. macOS has no public interface for temperatures, and many Windows PCs report none without extra drivers.

### Recorder

The **Recorder** tab records one of two things: **Screen Recording** or **Audio Recording**. It remembers which you used last.

#### Screen Recording

1. Open the **Recorder** tab and choose **Screen Recording**. Then choose **Entire screen** or **Selected area**, and the display if you have more than one.
2. Click **Record** (or **Select area**, drag a rectangle, then press Return / Enter).
3. Pause or stop from the panel, from the timer in the macOS menu bar, or from the small floating bar and tray icon on Windows.
4. The video is on your Desktop, named like `blankr. recording 2026-11-30 at 14.05.09.mp4`.

There are no settings: videos are H.264 MP4 at 30 frames a second, up to **1440p** (smaller screens and areas are not enlarged), **without sound**. The panel and its controls are left out of the video. A recording is saved if you quit, lock the screen or the computer sleeps, and one cut off by a crash is recovered, all but its last few seconds, the next time the panel starts. If a video can't be saved (a full disk, for example), the recording is kept and saving is tried again at the next start. Recording uses the system's own screen capture and video encoder (in hardware where the computer has it), and nothing runs when you are not recording.

#### Audio Recording

1. Open the **Recorder** tab, choose **Audio Recording** and click **Record**. The first time, your computer may ask you to allow the microphone.
2. The panel shows the time and the microphone's level. **Pause**, **Resume** and **Stop** are there, in the menu you get by right-clicking the menu bar timer on macOS, and in the small floating bar and tray icon on Windows. You can close the panel; recording carries on.
3. The recording is on your Desktop, named like `blankr. audio 2026-11-30 at 14.05.09.m4a`.

There are no settings: your default microphone, saved as one-channel AAC in an M4A file at 96 kbit/s (about 43 MB an hour), which phones, computers and browsers play. Sound carries on while the screen is locked; it stops, and is saved, if the computer sleeps, you quit, or you switch to another account. A recording cut off by a crash is recovered the next time the panel starts. The microphone is open only while you record.

| Default shortcut | macOS | Windows |
|---|---|---|
| Clipboard history | ⌃⌘V | Ctrl+Alt+V |
| Quick notes | ⌃⌘N | Ctrl+Alt+N |

In clipboard history: click an entry (or press Return, or ⌘1–9 / Ctrl+1–9) and it is pasted where you were typing; arrows to move, ⌥Return / Alt+Enter to paste, ⌥P / Alt+P to pin. To only copy, switch off **Paste straight away after choosing** in the settings, or use **Copy** in an entry's menu. (Updating keeps the choice you had.)

**Cleaning Mode ends** when you hold both ⌘ keys (macOS) or both Shift keys (Windows) for three seconds, when its time runs out, or when the screen locks or sleeps.

## Appearance

Choose **System**, **Light** or **Dark** from the editor's side panel (or the View menu on macOS) or in the panel's settings. The editor and panel change together, at once, and remember the choice.

The **Glass** slider in the panel's settings sets how much shows through the whole of both windows, tinted white in light and black in dark. 0% is solid pure white or black; the default is 60%. The tint never goes away completely, so text stays readable.

| System | What you see |
|---|---|
| macOS 26 and later | Apple's Liquid Glass |
| macOS 13 to 15 | A frosted blur |
| Windows 11, 22H2 and later | Windows' frosted material |
| Windows 10 and earlier Windows 11 | Solid |

Windows stay solid while **Reduce transparency** (macOS) is on, or while **Transparency effects** are off or high contrast is on (Windows).

## Privacy

Everything stays on your computer. blankr. makes no network connections of its own, recordings included, and uses the microphone only while you record audio; a Markdown preview may load images the document links to. Clipboard history skips copies that apps mark as private, password managers, and text that looks like a password or access key. That last check is a safety net and cannot catch everything. History is stored unencrypted in your user folder, readable only by your account.

| Data | macOS | Windows |
|---|---|---|
| Tabs, preferences, panel notes and history | `~/Library/Application Support/Blankr` (editor preferences in `defaults`, domain `com.blankr.app`) | `%APPDATA%\Blankr` |
| Screen and audio recordings | Your Desktop (while recording: `Recordings in progress` in the folder above) | The same |

## Permissions and limits

| Feature | macOS | Windows |
|---|---|---|
| Audio Recording | Needs **Microphone** permission, and asks once to use the Desktop | **Microphone access**, for desktop apps too, must be on in Windows' privacy settings |
| Screen Recording | Needs **Screen & System Audio Recording** permission (then reopen the panel), and asks once to use the Desktop | Windows 10 version 1903 or later. Leaving the panel out of videos needs version 2004; Windows 10 may draw a yellow border around what is recorded |
| Paste straight from history | Needs **Accessibility** permission; without it the entry is copied and the panel says so | Not into apps run as administrator; the entry is copied and the panel says so |
| Clipboard history | macOS may ask to allow reading the clipboard | No permission needed |
| Cleaning Mode | Needs **Accessibility** permission. Cannot block the power / Touch ID button; some trackpad gestures may still work; no way to switch off a Touch Bar | Cannot block Ctrl+Alt+Del, Win+L, the power button or keys handled by the keyboard itself |
| Keep Awake | Closing the lid or choosing Sleep still sleeps | The same; on some laptops running on battery, Windows ends the request about five minutes after its sleep timeout |

On a Mac every permission is given to one entry, **blankr.**. Releases are signed with the project's own certificate (not an Apple Developer ID), so macOS keeps what you grant across updates. Updating from 2.2 or earlier, allow **blankr.** under Accessibility once; an old **blankr. panel** entry there does nothing and can be removed. If an entry is switched on and the panel still says it is not, press **Fix Permission** in the panel's settings.

## Build from source

You need [Rust](https://rustup.rs) 1.90 or later.

```bash
# macOS (needs Xcode's command line tools and actool)
scripts/build-macos.sh --universal --dmg      # dist/blankr-<version>-macOS-universal.dmg
```

```powershell
# Windows (needs the Visual Studio C++ build tools and NSIS)
pwsh scripts/build-windows.ps1                # dist\blankr-<version>-Windows-x64-Setup.exe
```

Checks (on Windows, type `cargo` for `scripts/cargo.sh`): `scripts/cargo.sh fmt --all --check`, `scripts/cargo.sh clippy --workspace --all-targets`, `scripts/cargo.sh test --workspace`.

On a Mac, use `scripts/cargo.sh` wherever you would type `cargo`. It keeps every downloaded library in `.cargo-home/` inside this folder, so the project builds from wherever it lives (an external drive included) and leaves nothing elsewhere. Only the Rust toolchain and Xcode's tools come from the computer. Run `scripts/cargo.sh fetch --locked` once to be able to build offline.

See [how the code is organised](docs/architecture.md), [what is tested](docs/parity.md), [how version 2 measures against version 1](docs/performance.md) and [how to release](docs/releasing.md).

## History

Version 2.0 is a rewrite in Rust that replaced the separate Swift (macOS) and C# (Windows) programs of version 1. Their code remains in the Git history, up to the tag [`v1.5.1`](https://github.com/sabiqsabry/blankr/tree/v1.5.1).

## License and credits

**blankr.** by [Sabiq Sabry](https://sabiq.dev) / novusian. Open-source libraries it includes are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
