# Why items survive the password, and what the Cleaner does about it

In plain words. The code is in `crates/core/src/cleaner/` (`gate.rs`, `elevate.rs`, `access.rs`, `pending.rs`, `flow.rs`, `report.rs`) and `crates/panel/src/mac/cleaner/native.rs`.

## The problem

"Even after I typed my password, some files are still not removed."

The password step runs one fixed `/bin/sh` script as root through `osascript ... with administrator privileges`. For each item it moves the item into the user's `~/.Trash` and hands it to the user. It then printed a line per item. Rust read those lines and decided what had worked.

## What was wrong (found by reading the code and running it)

1. **The report was thrown away.** AppleScript's `do shell script` returns its output with carriage returns instead of line feeds. Proof: `osascript -e 'do shell script "printf \"a\nb\n\""' | od -c` prints `a \r b \n`. Rust cut the text only at line feeds, so a whole batch was one line. A refusal was read only when it was the very first line. In a real run of the old script, with one locked item and two good ones, the first line was `moved`, the refusal was lost, and the Cleaner said "It could not be removed, even with your password." with no reason. Fixed: the script now prints `BLANKR<TAB>number<TAB>status<TAB>code<TAB>text<TAB>extra`, asks AppleScript not to alter line ends, and the reader accepts both line ends and finds the item by its number.
2. **Items were found by their path in the output.** A name with a newline or tab could not be matched. Fixed by the item number.
3. **"moved" was believed without looking.** `mv -n` quietly does nothing and exits 0 when the destination exists (a race with the Trash). The script now checks that the item left and arrived. A test replaces `mv` with a `true` that does nothing to prove the check.
4. **A failed `chown` was hidden** (`2>/dev/null`). It is now reported on that item as a note.
5. **The script's folder list was shorter than the gate's.** `~/Library/Preferences/ByHost` and the user's temporary folder were refused as "not in a folder the Cleaner may touch" although the scan lists them. A test now takes every root of `Policy::mac_with_system` and checks that the script accepts it.
6. **Flags.** The script refused `uchg`, `schg` and `restricted` but not the system's "no unlink" and "append only" flags (`sunlnk`, `sappnd`). Those make `mv` fail even for root. Now they are named and refused as "protected". The owner's flags (`uchg`, `uappnd`) are a separate class: **Locked**, see below.
7. **Every failure after the password was called "Privacy" or "protected" by a guess.** Only the path decided it. Now the system's own message (`Operation not permitted`, `Permission denied`, `Resource busy`, read-only, another disk, an access control list) and the disk (flags, `com.apple.macl`) decide, per item.
8. **Another developer's app** that still failed with "Operation not permitted" was sent to the Full Disk Access page. App Management is the page Apple documents for apps (`Privacy_AppBundles`). It is now its own class with its own page.

## What stood in the way on this Mac (read-only look; nothing was changed)

macOS 27.2.1, SIP on, sealed system volume, one data volume (so no item is on a different disk from the Trash).

- **Root-owned apps in `/Applications`**: 15 `.app` bundles (CapCut, Telegram, WhatsApp, Xcode, Tailscale, Google Drive, Docs, Sheets and Slides, FastVPN, Microsoft Edge, The Unarchiver, Unsplash Wallpapers, SF Symbols, Developer). `/Applications` is `root:admin drwxrwxr-x`. Moving a folder out of its parent needs write access to the folder itself, so the user cannot do it (Apple's DTS says the same: "there is no good solution to this problem" without escalation). Root can. Ten of the fifteen carry `com.apple.macl`.
- **After the password these hit macOS App Management.** Apple's protection (macOS 13 and later) stops a process from changing another developer's app unless it was allowed in System Settings. It is not lifted by being root: a forum log shows `/usr/sbin/installer` with `euid=0` refused by `tccd` for `kTCCServiceSystemPolicyAppBundles`. macOS holds the **outermost app** responsible for what the panel does (seen in the `tccd` log: accessing `com.blankr.app.panel`, subject `com.blankr.app`), so Full Disk Access and App Management are given to **blankr.**, not to "blankr. panel". This is the most likely reason apps survived the password; I could not run the real root step to prove it on this Mac (see the end).
- **System-wide leftovers**: `/Library/Application Support/{Adobe,Google,Mozilla,VMware,Logi,Inspera Integrity Browser}` (`root:wheel 755`: need the password), `/Library/LaunchDaemons/com.macpaw.CleanMyMac5.Agent.plist` and `/Library/PrivilegedHelperTools/com.macpaw.CleanMyMac5.Agent` (root-owned). `/Library/Application Support/Microsoft` is refused by name (protected on purpose).
- **The user's own data that even the user cannot touch**: `~/Library/Application Support/discord` and `Microsoft Edge` carry `com.apple.macl` and answer "Operation not permitted" to listing and writing, though they are mine and mode 700. Every item in `~/Library/Group Containers` (about 200) and `~/Library/Containers` is the same. This is macOS privacy protection (App Data / Full Disk Access). The look was made from a tool process without Full Disk Access, which is the same position as this program without it. These items fail with EPERM in the first pass. They are not "needs password", and root is no better off, so they are now reported as Privacy with Full Disk Access.
- **System items that are never touched**: about 100 `com.apple.*` folders in the user temp folder with flags `sunlnk` and the `com.apple.rootless` attribute (kept by name and by flag); `/Applications/Safari.app` is a link into the system volume with the `restricted` flag.
- **Not a cause**: the `everyone deny delete` entries on `~/Library`, `Caches`, `Application Support`, `Logs` and `~/.Trash` are on the folders themselves, which the Cleaner never removes. No item had an ACL, an immutable flag or a hard-link problem. Items in use: renaming a folder works while a program runs from it, so "in use" appears only when the system says busy; a running app is asked to quit first, as Finder does.
- **Reading `~/.Trash`** is refused to a program without Full Disk Access, but looking up a name inside it works. The script only looks up names, so this does not block it (the real run could not be tried).

## How other cleaners work, and what fits here

| Mechanism | How it works | Safety | Fits us? |
|---|---|---|---|
| One-time `osascript ... with administrator privileges` (what we use) | System dialog, a command runs once as root through `security_authtrampoline`. | Nothing stays running. We never see the password. The script is fixed and checks everything again as root. | Yes. This is it. |
| Privileged helper: `SMJobBless` (old) and `SMAppService.daemon` (macOS 13+) | A root program lives in `/Library/PrivilegedHelperTools` with a plist in `/Library/LaunchDaemons`; the app talks to it over XPC. The user approves it once (admin password, and Login Items in System Settings). | A root program stays installed. Pearcleaner's helper had CVE-2025-54595: any local process could make it run shell commands (fixed in 4.5.2). | No. Needs a real signing identity (below) and leaves a root daemon. |
| Full Disk Access | The user adds the app in System Settings > Privacy & Security. Apple: an app with it can "read, change, delete" all files. | The user decides. It is never asked for up front. | Yes, as guidance for what only it can reach. |
| App Management | The user allows the app in System Settings > Privacy & Security > App Management. | Narrow: only changes to other apps. | Yes, as guidance (new here). |
| Finder / `NSWorkspace` authorisation | Finder asks for the password itself. `NSWorkspace` has no privileged delete. | Safe, but not available to an app for items it did not make. | No. |

How the well-known tools do it, as far as the sources say:

- **CleanMyMac** installs a helper ("CleanMyMac Agent") as a root daemon. This Mac has it: `/Library/LaunchDaemons/com.macpaw.CleanMyMac5.Agent.plist` with a Mach service and `/Library/PrivilegedHelperTools/com.macpaw.CleanMyMac5.Agent` (signed with a certificate, not ad hoc). MacPaw says the helper is installed after the user gives the admin password once, and also asks for Full Disk Access for each of its components.
- **Pearcleaner** is open source: a privileged XPC helper for system folders, Full Disk Access for searching.
- **DaisyDisk** says it raises its rights automatically where it can, asks for the password for protected folders, and uses Full Disk Access to scan the whole disk. I found nothing that says how its helper works, so I do not claim that.
- **AppCleaner and Onyx**: I found no documentation of their privilege handling; nothing is claimed.

Sources: Apple DTS on removing root-owned apps (https://developer.apple.com/forums/thread/800574); App Management refusing root (https://groups.google.com/g/munki-dev/c/hFy4y4g4okc, https://developer.apple.com/forums/thread/779326); Apple on Full Disk Access (https://support.apple.com/en-bn/149699); `SMAppService` and ad hoc signing (https://developer.apple.com/forums/thread/757463, https://developer.apple.com/forums/thread/756846, https://developer.apple.com/forums/thread/733046); responsible process and root not beating TCC (https://eclecticlight.co/2025/02/24/gaining-access-to-privacy-protected-folders/, https://developer.apple.com/forums/thread/708765); helpers needing Full Disk Access themselves (https://developer.apple.com/forums/thread/702907, https://developer.apple.com/forums/thread/704206); CleanMyMac (https://macpaw.com/support/cleanmymac/knowledgebase/cleanmymac-helper-tool, https://macpaw.com/support/cleanmymac/knowledgebase/full-disk-access); Pearcleaner (https://nvd.nist.gov/vuln/detail/CVE-2025-54595, https://github.com/alienator88/Pearcleaner); DaisyDisk (https://daisydiskapp.com/guide/full-disk-access); `do shell script` (https://developer.apple.com/library/content/technotes/tn2065/_index.html).

## Decision

1. **The one-time `osascript` root script stays, and is repaired** (all of the list above). It is enough for what a password can fix: items that belong to root or another user.
2. **`SMAppService` helper: not done.** Apple's own engineer tells people to sign the app and the helper with the same Apple-issued identity, and says ad hoc ("Sign to Run Locally") builds show exactly the kind of failures reported; one report shows a daemon of an unidentified developer that would not run even when switched on. blankr. is ad hoc signed (`codesign -dv` says `Signature=adhoc`, no team). I found no Apple text that says an ad hoc app can never register a daemon, so this is "not supported in practice and not worth it", not proven impossible. It would also mean a root daemon that stays, which the owner's rule rules out unless clearly justified. A helper would still be blocked by privacy protection unless it gets Full Disk Access itself (the forum threads above).
3. **Full Disk Access guidance** stays for private places and for what still fails with "Operation not permitted" after the password.
4. **App Management guidance is new**: `Reason::AppManagement`, `Fix::AppManagement`, `Fix::settings_url()` (`x-apple.systempreferences:com.apple.preference.security?Privacy_AppBundles`), and a line in the report that names the app as System Settings lists it (the product's name; one function, `native::program_name`). Whether Full Disk Access also covers app bundles I could not confirm from a source, so only App Management is named for apps.
5. **Locked items**: a flag the **owner** set (`uchg`, `uappnd`) is not "protected by macOS". The Cleaner offers "Unlock and remove" (`flow::unlock_and_clean`): per item, after the user confirmed that item, it clears only those two flags on the item itself (not inside it) and moves it to the Trash. A user's own item needs no password; another owner's goes through the same password step with unlock switched on for exactly those items. It never touches `schg`, `restricted`, `sunlnk`, `sappnd` or SIP paths, and these are reported as "macOS protects it".
6. **Other users' files are never touched**: the allow-list is the current user's roots and exact app matches in `/Library`; the script re-checks the home folder belongs to the user.

## Asking first, and remembering (the second round)

Reports of "needs your password" that came back after the password had two causes: macOS's own caches (CloudKit, FamilyCircle) refused their **owner** with the same words as a permission problem, so they were called "needs your password"; and what could never work was forgotten, so the next scan offered it again.

- `gate.rs` looks before anything is offered (it reads and asks, `access(2)`, and changes nothing). `EACCES` means ownership or modes: the password helps. `EPERM` means macOS itself refuses: a password does not. The result is Open, Password, Full Disk Access, Locked or **Never**.
- What is Never is not listed, not measured and not counted. Private clutter is left out; an app's private leftovers are shown but cannot be ticked until Full Disk Access is on.
- Apple's caches that are not named `com.apple.*` (CloudKit, FamilyCircle, familycircled, GeoServices, PassKit) are protected by name, in the gate and in the root script.
- "Needs your password" is said only where ownership or modes are in the way, and the root script is never started for anything else.
- What was refused even with the password, or is protected, is remembered in `cleaner-waiting.txt` (on both systems). It is not shown as waiting and not offered again. A saved "needs your password" that a password cannot help is corrected when read.

## Classes after this change

| Class | When | What the report says and offers |
|---|---|---|
| Needs administrator | owned by root or another user, or modes that forbid it (`EACCES`) | The password step, once |
| Privacy | EPERM in a private place, on an item with `com.apple.macl`, or EPERM after the password that nothing else explains | Full Disk Access, for the named program |
| App Management | EPERM on another developer's app | App Management, for the named program |
| In use | the system says busy; a running app | Quit it, then try again |
| Locked | the owner's `uchg` / `uappnd` | Unlock and remove, per item |
| Protected by macOS | `restricted`, `schg`, `sappnd`, `sunlnk`, SIP paths, `com.apple.*` | Explanation only |
| Other | an access rule (ACL), read-only disk, another disk, Trash name taken | The system's own words |

An item still on the disk after the password is never reported as done; the headline counts what is gone, and each remaining item has its own reason from its own error.

## What still cannot be removed

SIP and sealed-volume items; `com.apple.*`; anything with a system flag; another developer's app until App Management is on for this program; private data until Full Disk Access is on; links (left for Finder); items on another disk than the Trash.

## What was not tested

The real root step: this was run as the current user only (same script, same quoting, same parsing, hostile attributes made without root). I did not use `sudo` and did not type a password. So the claim that root is refused by App Management and Full Disk Access for the script's responsible process rests on Apple forum evidence and the settings seen here, not on a run on this Mac. The first real run will show it in the per-item lines.
