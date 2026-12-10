# What is tested

Status of each feature. Update this when something is verified.

- **Unit** — covered by `cargo test` (runs on both platforms in CI).
- **Mac** — exercised on a Mac with a separate test copy of the app. The recorder is also run on GitHub's Mac (macOS 15) by `scripts/test-macos-recorder.sh`.
- **Win CI** — exercised by `scripts/test-windows.ps1` on a Windows build machine.
- **Real recording** (`.github/workflows/devices.yml`) — the real permission requests and capture, with virtual microphones, on GitHub's macOS 15, macOS 26 and Windows machines. Counted in the Mac and Win CI columns below.
- **Hands-on** — needs a person at a real computer; not yet done.

## The editor

| Feature | Unit | Mac | Win CI | Hands-on still needed |
|---|---|---|---|---|
| Tabs, rename, restore on launch | ✓ | ✓ | opens, saves session | Windows |
| Auto-save to file or Desktop, never overwriting | ✓ | ✓ | | Windows |
| Rich text (.rtf), checklists, numbered lists | ✓ | ✓ | | Windows |
| Markdown preview and source | ✓ | ✓ | screenshot | Windows |
| Syntax highlighting, read-only code | ✓ | ✓ | screenshot | Windows |
| Find and replace (each system's own) | | | ✓ (replace, replace all, locked files left alone) | Mac; pinch zoom too |
| Zoom and reading zoom | ✓ | ✓ | | Moving between screens |
| Line numbers, copy line breaks | ✓ | shown | | Both |
| Light and dark follow the system, live | | ✓ (forced in the test copy) | ✓ (setting switched) | Changing the real Mac setting |
| Open With, opening files from a second launch | ✓ | ✓ | ✓ | |
| Reading version 1's saved session and preferences | ✓ | ✓ (on a copy of real data) | n/a | First launch of the installed app |

## The panel, appearance and installing

| Feature | Unit | Mac | Win CI | Hands-on still needed |
|---|---|---|---|---|
| Panel closes from its icon (toggle), Esc and Cmd-W | ✓ (rules) | partly | partly | Icon toggle on both |
| Panel closes on a click elsewhere, another menu bar or tray item, or switching program (Cmd-Tab, Spaces); only hides, everything keeps running | ✓ (rules) | | | Clicks, Cmd-Tab, Spaces, full-screen apps, two screens, both systems |
| Panel stays while a file chooser, menu or alert of its own is open | ✓ (rules) | | | Add-app chooser, context menus, both |
| Seven icon tabs with tooltips and an active mark | | ✓ | ✓ | |
| System Monitor: processor, memory, storage, network, battery, graphics, temperature | ✓ (reads the computer) | ✓ (M2 only) | ✓ (virtual machine: no battery or temperature) | A Windows laptop; an Intel Mac |
| System Monitor reads only while its tab is shown | | ✓ | ✓ | |
| Theme: System, Light or Dark, in the editor and the panel, kept in step | ✓ | ✓ (forced in the test copy) | ✓ | Changing the real Mac setting |
| Editor opens compact and square, remembers size and place, maximizes, full screen | | partly (size) | ✓ | Full screen on a Mac |
| Audio Recording: start, pause, resume, stop, level bars, M4A on the Desktop, dated names | ✓ (files, timing, encoding, levels) | ✓ (real capture, virtual microphone) | ✓ (made-up sound; real capture, virtual sound card) | **A physical microphone, both; long recordings** |
| An audio recording is saved on quit and recovered after a crash | ✓ (cut-off files) | ✓ | ✓ | Power cut, sleep |
| A recording that ends by itself says why | ✓ (what is shown) | | | Unplugging a microphone or display; a full disk |
| Microphone permission on macOS: asked in the app's name, refused, allowed | | ✓ (macOS 15 and 26) | n/a | The first request after installing |
| A refused or missing microphone is explained | | ✓ (real refusal) | ✓ (setting switched off; no sound card) | A real PC |
| Screen Recording: entire screen and selected area, pause, 1440p limit, dated names, never overwriting | ✓ (sizes, names, timing, delivery) | ✓ | ✓ | **A real Windows PC; a second display; long recordings** |
| The panel and its controls are left out of videos | | ✓ (GitHub's Mac) | ✓ (colors in the video checked) | Windows 10 |
| A recording is saved on quit and recovered after a crash | ✓ (leftover files) | ✓ | ✓ | Power cut, sleep, screen lock, unplugging a display |
| A video that can't be saved is kept, said to be kept, and saved at the next start | ✓ (kept) | ✓ | ✓ | A really full disk |
| Screen recording permission on macOS: request and refusal | | ✓ (the request and the explanation) | n/a | Allowing it, then recording, after installing |
| Quick Notes | ✓ | ✓ | typing is saved | |
| Clipboard history: text, images, files | ✓ | ✓ (private clipboard) | ✓ | Real apps |
| Skipping private copies, secrets, excluded apps | ✓ | ✓ | private mark and token | Password managers |
| Search, pins, limits, retention, clearing | ✓ | ✓ | | |
| Paste straight into the previous app | ✓ (settings default, closing rules) | | text into a test window's focused field, by a real click | Real apps, both; an app run as administrator on Windows |
| Global shortcuts | ✓ (wording) | registration | | Pressing them, both |
| Open at login | | ✓ | | Signing in again, both |
| Glass over the whole editor and panel: live slider, both programs, saved | ✓ (tint levels) | ✓ | saved, solid black and white, even tint (the machine shows no frosted material) | **How it looks and reads on a real Windows 11 PC**; an older Mac |
| No system frame over the panel's edges when the keyboard comes and goes | | n/a | edge colors checked | Switching windows on a real PC |
| Keep Awake | | ✓ (assertion listed) | ✓ (request listed) | Screen saver and sleep, both |
| Cleaning Mode | ✓ (exit rules) | dry run | dry run | **Real keyboard and pointer, both** |
| Windows installer: install, update, uninstall | | n/a | ✓ | SmartScreen on a real PC |
| Published downloads install and start (Apple silicon, Intel, Windows x64 and Arm) | | ✓ (M2, data kept) | ✓ (**Verify release**) | First launch warnings on another computer |
| buddi, the panel on its own, beside or without blankr. | ✓ (separate names, data, shortcuts) | ✓ | buddi's own workflow | Both installed on one computer |

The "Win CI" column describes what the script checks; it passes on GitHub for the code on `main`. A build machine has one virtual screen and no hardware video encoder, so a real PC is still worth a try.

## Known differences on Windows

- Dragging selected text to move it inside the editor is off, so that dropped files open as tabs.
- Frosted glass needs Windows 11 22H2 or later; earlier versions keep solid colors.
- Text boxes and lists are blended with the glass as a whole, so their text is slightly see-through at higher glass levels.
- The editor draws its own title bar for the glass; it has no Alt+Space window menu.
- The Markdown preview needs the Microsoft Edge WebView2 runtime (included with Windows 11 and most Windows 10 PCs). Without it a message says how to get it, and the pencil button still shows the source.
