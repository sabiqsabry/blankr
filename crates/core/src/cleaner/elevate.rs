//! Removing what needs the administrator's password, on macOS.
//!
//! **How, and why.** One call to `/usr/bin/osascript` runs AppleScript's
//! `do shell script ... with administrator privileges`. That shows the system's own
//! authorisation dialog (password, and Touch ID or Apple Watch where the Mac has them), once
//! for the whole batch, and it needs no Automation permission (no other app is scripted).
//! This program never sees, asks for or stores the password.
//!
//! What runs with the extra rights is **fixed**: [`ROOT_SCRIPT`], a short `/bin/sh` script
//! that is passed to the shell as one argument and never put together from outside text. It
//! only does this, for each item: check it again (refuse anything that is not directly inside
//! one of the allowed folders, that is a link or sits behind one, that contains `..` or `.`,
//! that SIP or a system lock flag guards, that is on another disk, or whose name is
//! protected), `mv -n` it into the user's own `~/.Trash` under a name that is not taken,
//! check that it really moved, and `chown` it to the user so the user can empty the Trash
//! later. For an item the user chose to **unlock**, it first clears the flags its owner set
//! (`uchg`, `uappnd`), never the system's. No `rm`, no `sudo`, no helper tool, no
//! recursive delete (an item on another disk is refused, so `mv` is always one rename). Every
//! path travels as its own argument, quoted by AppleScript's `quoted form of`.
//!
//! **The answer is per item and in code.** The script prints one line per item,
//! `BLANKR<TAB>number<TAB>status<TAB>code<TAB>text<TAB>extra`, where `number` is the item's
//! place in the request (never its path: a name with a newline cannot confuse the reader).
//! AppleScript turns the script's line ends into carriage returns unless told not to, and the
//! reader accepts both. What the system said (`mv`'s own message) is classified into a
//! [`Reason`] by [`reason_after_password`]; the disk still decides what counts as removed.
//!
//! Refused alternatives are in `docs/cleaner-privileges.md`: Finder scripting, Authorization
//! Services' `AuthorizationExecuteWithPrivileges` (deprecated) and a privileged helper
//! (`SMAppService` or `SMJobBless`, which need a real signing identity and leave a root
//! program running).
//!
//! Root does not get past macOS privacy protection: the process that macOS holds responsible
//! for the script is this program, so an item behind "App Management" or "Full Disk Access"
//! still fails after the password and is then reported as such, with the right Settings page.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::access::{Facts, Reason, is_app_bundle, is_os_protected, is_privacy_protected, is_user_locked};
use super::remove::{Done, Failure, Outcome, reason_for};
use super::safety::{Action, Policy};

/// Why the system did not do it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElevationError {
    /// The user closed the authorisation dialog. Not an error: nothing changed.
    Declined,
    Failed(String),
}

/// What the elevated step refused, and why, per path (plain English). The disk still
/// decides what is removed.
pub type Refused = Vec<(PathBuf, String)>;

/// One item for the elevated step. `unlock` is true only when the user has confirmed, for
/// this item, that the flags its owner set may be cleared first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElevatedItem {
    pub path: PathBuf,
    pub unlock: bool,
}

impl ElevatedItem {
    pub fn trash(path: impl Into<PathBuf>) -> ElevatedItem {
        ElevatedItem { path: path.into(), unlock: false }
    }

    pub fn unlock(path: impl Into<PathBuf>) -> ElevatedItem {
        ElevatedItem { path: path.into(), unlock: true }
    }
}

/// What the elevated step did with one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It is in the Trash. `note` says what went wrong afterwards, if anything (such as
    /// ownership that could not be handed over).
    Moved { note: Option<String> },
    /// It was no longer there.
    Gone,
    /// The script's own rules said no, with a short code (`link`, `place`, `name`, `locked`,
    /// `protected`, `disk`, `taken`...) and a sentence.
    Refused { code: String, text: String },
    /// The system said no. `code` is `eperm`, `eacces`, `ebusy`, `erofs`, `exdev`, `enoent`,
    /// `skipped` or `other`; `text` is what the system said; `acl` is set when an access
    /// control list stands on the item or its folder.
    Failed { code: String, text: String, acl: bool },
    /// The script said nothing about it. The disk decides.
    Unreported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemReport {
    pub path: PathBuf,
    pub verdict: Verdict,
}

/// Moves items to the Trash with the administrator's rights. Faked in tests.
pub trait Elevator {
    fn trash_with_password(&self, paths: &[PathBuf]) -> Result<Refused, ElevationError>;

    /// The same, with a verdict per item and the option to clear an owner's lock first. The
    /// default asks [`trash_with_password`](Self::trash_with_password) and knows only what it
    /// refused.
    fn trash_items(&self, items: &[ElevatedItem]) -> Result<Vec<ItemReport>, ElevationError> {
        let paths: Vec<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
        let refused = self.trash_with_password(&paths)?;
        Ok(reports_from_refused(items, &refused))
    }
}

/// The per-item reports for an answer that names only the refusals.
pub fn reports_from_refused(items: &[ElevatedItem], refused: &Refused) -> Vec<ItemReport> {
    items
        .iter()
        .map(|item| {
            let verdict = match refused.iter().find(|(p, _)| *p == item.path) {
                Some((_, why)) => Verdict::Refused { code: String::new(), text: why.clone() },
                None => Verdict::Unreported,
            };
            ItemReport { path: item.path.clone(), verdict }
        })
        .collect()
}

/// Most items sent in one request.
pub const MAX_BATCH: usize = 200;

/// The AppleScript, one line per `-e`. Fixed: nothing from outside is ever put into it. `argv`
/// is: the sentence for the dialog, the shell script, then the shell script's arguments. The
/// last line differs only in whether it asks for administrator rights.
const APPLESCRIPT_HEAD: &[&str] = &[
    "on run argv",
    "set sentence to item 1 of argv",
    "set body to item 2 of argv",
    "set cmd to \"/bin/sh -c \" & quoted form of body & \" blankr-remove\"",
    "repeat with i from 3 to count of argv",
    "set cmd to cmd & \" \" & quoted form of (item i of argv)",
    "end repeat",
    "with timeout of 3600 seconds",
];

const APPLESCRIPT_ADMIN: &str =
    "do shell script cmd without altering line endings with administrator privileges with prompt sentence";
const APPLESCRIPT_PLAIN: &str = "do shell script cmd without altering line endings";
const APPLESCRIPT_TAIL: &[&str] = &["end timeout", "return result", "end run"];

/// The AppleScript lines. `administrator` is false only in tests, which cannot show a
/// password dialog and run the same script as the current user.
pub fn applescript(administrator: bool) -> Vec<&'static str> {
    let mut lines = APPLESCRIPT_HEAD.to_vec();
    lines.push(if administrator { APPLESCRIPT_ADMIN } else { APPLESCRIPT_PLAIN });
    lines.extend_from_slice(APPLESCRIPT_TAIL);
    lines
}

/// The fixed shell script that runs with the administrator's rights. Arguments: user id,
/// group id, home folder, the user's temporary folder (or an empty text), then triples of
/// (`t` or `u`, item, name it gets in the Trash). It prints one `BLANKR` line per item (see
/// the module notes), and always exits 0.
pub const ROOT_SCRIPT: &str = r##"PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
LC_ALL=C
export LC_ALL
clean() { printf '%s' "$1" | tr '\t\r\n' '   ' | cut -c1-300; }
out() { printf 'BLANKR\t%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$(clean "$4")" "$5"; }
stop() { out 0 refused request "$1" ""; exit 0; }
uid=$1; gid=$2; home=$3; temp=$4
if [ $# -lt 4 ]; then stop "Nothing was asked for."; fi
shift 4
case $uid in ''|*[!0-9]*) stop "The user is not valid." ;; esac
case $gid in ''|*[!0-9]*) stop "The group is not valid." ;; esac
case $home in /?*) ;; *) stop "The home folder is not a full path." ;; esac
case "$home/" in */../*|*/./*|*//*) stop "The home folder is not a plain path." ;; esac
[ -d "$home" ] && [ ! -L "$home" ] || stop "The home folder is not a real folder."
[ "$(stat -f %u "$home")" = "$uid" ] || stop "The home folder is not this user's."
trash=$home/.Trash
if [ ! -e "$trash" ] && [ ! -L "$trash" ]; then
  mkdir -m 700 "$trash" && chown "$uid:$gid" "$trash"
fi
[ -d "$trash" ] && [ ! -L "$trash" ] || stop "The Trash is not a real folder."
[ "$(stat -f %u "$trash")" = "$uid" ] || stop "The Trash is not this user's."
tdev=$(stat -f %d "$trash")
tempreal=
if [ -n "$temp" ]; then
  case "$temp/" in */../*|*/./*|*//*) temp= ;; esac
  tempreal=$(cd "$temp" 2>/dev/null && pwd -P)
  case $tempreal in /private/var/folders/*/*/T) ;; *) tempreal= ;; esac
  if [ -n "$tempreal" ] && [ "$(stat -f %u "$tempreal")" != "$uid" ]; then tempreal=; fi
fi
code_of() {
  case $1 in
    *"Operation not permitted"*) echo eperm ;;
    *"Permission denied"*) echo eacces ;;
    *"busy"*|*"Busy"*) echo ebusy ;;
    *"Read-only file system"*) echo erofs ;;
    *"ross-device"*) echo exdev ;;
    *"No such file"*) echo enoent ;;
    *) echo other ;;
  esac
}
acl_of() {
  for f in "$1" "${1%/*}"; do
    if ls -lde "$f" 2>/dev/null | grep -q '^ [0-9]*: '; then echo acl; return; fi
  done
}
refuse() { out "$n" refused "$1" "$2" ""; }
fail() { out "$n" failed "$1" "$2" "$3"; }
item() {
  mode=$1; src=$2; dst=$3
  case $mode in t|u) ;; *) refuse mode "The request is not valid."; return ;; esac
  case $src in /?*) ;; *) refuse path "It is not a full path."; return ;; esac
  case "$src/" in */../*|*/./*|*//*) refuse path "It goes through .. or . in its path."; return ;; esac
  name=${src##*/}
  parent=${src%/*}
  case $name in ''|.*) refuse name "Its name is not one that may be removed."; return ;; esac
  lname=$(printf '%s' "$name" | tr 'A-Z' 'a-z')
  case $lname in
    *com.apple.*|documents|desktop|downloads|movies|music|pictures|public|library|applications|keychains|mail|messages|photos|addressbook|safari|caches|logs|preferences|application\ support|containers|group\ containers|cloudkit|familycircle|familycircled|geoservices|passkit)
      refuse name "It is a system item or a place where you keep things."; return ;;
  esac
  case $parent in
    /Applications|"$home/Applications")
      case $name in *.app) ;; *) refuse place "Only apps may be removed from there."; return ;; esac ;;
    "$home/Library/Preferences"|"$home/Library/Preferences/ByHost"|"$home/Library/LaunchAgents"|/Library/Preferences|/Library/LaunchAgents|/Library/LaunchDaemons)
      case $name in *.plist) ;; *) refuse place "Only property lists may be removed from there."; return ;; esac ;;
    "$home/Library/Application Support"|"$home/Library/Caches"|"$home/Library/Logs"|"$home/Library/Logs/DiagnosticReports"|"$home/Library/Logs/CrashReporter"|"$home/Library/Saved Application State"|"$home/Library/Containers"|"$home/Library/Group Containers"|"$home/Library/HTTPStorages"|"$home/Library/WebKit"|"$home/Library/Cookies"|"$home/Library/Application Scripts"|/Library/Application\ Support|/Library/Caches|/Library/Logs|/Library/PrivilegedHelperTools) ;;
    *)
      if [ -n "$tempreal" ] && [ "$parent" = "$temp" ] && [ "$(cd "$parent" 2>/dev/null && pwd -P)" = "$tempreal" ]; then
        :
      else
        refuse place "It is not in a folder the Cleaner may touch."; return
      fi ;;
  esac
  if [ "$parent" != "$temp" ]; then
    [ -d "$parent" ] && [ "$(cd "$parent" 2>/dev/null && pwd -P)" = "$parent" ] || { refuse link "A link stands in place of its folder."; return; }
  fi
  if [ ! -e "$src" ] && [ ! -L "$src" ]; then out "$n" gone ok "" ""; return; fi
  [ ! -L "$src" ] || { refuse link "It is a link, so it is left alone."; return; }
  flags=$(stat -f %f "$src") || { fail other "It could not be looked at." ""; return; }
  if [ $((flags & 1966096)) -ne 0 ]; then refuse protected "macOS protects it with a system lock."; return; fi
  [ "$(stat -f %d "$src")" = "$tdev" ] || { refuse disk "It is on another disk than the Trash."; return; }
  [ "${dst%/*}" = "$trash" ] || { refuse trash "Its place in the Trash is not valid."; return; }
  dname=${dst##*/}
  case $dname in ''|.*) refuse trash "Its name in the Trash is not valid."; return ;; esac
  if [ $((flags & 6)) -ne 0 ]; then
    if [ "$mode" = u ]; then
      if ! err=$(chflags nouchg,nouappnd "$src" 2>&1); then fail "$(code_of "$err")" "Unlocking failed: $err" "$(acl_of "$src")"; return; fi
    else
      refuse locked "It is locked with a flag its owner set."; return
    fi
  fi
  if [ -e "$dst" ] || [ -L "$dst" ]; then refuse taken "Its name in the Trash is taken."; return; fi
  if err=$(mv -n -- "$src" "$dst" 2>&1); then
    if [ -e "$src" ] || [ -L "$src" ] || { [ ! -e "$dst" ] && [ ! -L "$dst" ]; }; then
      fail skipped "mv said it was done, but the item is not in the Trash." ""; return
    fi
    note=$(chown -R -P -h "$uid:$gid" "$dst" 2>&1 >/dev/null) && note= || note="Ownership could not be handed to you: $note"
    out "$n" moved ok "$note" ""
  else
    fail "$(code_of "$err")" "$err" "$(acl_of "$src")"
  fi
}
n=0
while [ $# -ge 3 ]; do
  n=$((n+1))
  item "$1" "$2" "$3"
  shift 3
done
exit 0
"##;

/// One item and where it goes in the Trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    pub from: PathBuf,
    pub to: PathBuf,
}

/// A name in `trash` that nothing has: `name`, then `name 2`, `name 3`, and so on (before the
/// extension, as Finder does). `taken` says what is already used.
pub fn trash_name(trash: &Path, name: &str, taken: &dyn Fn(&Path) -> bool) -> PathBuf {
    let first = trash.join(name);
    if !taken(&first) {
        return first;
    }
    let (stem, extension) = match name.rfind('.') {
        Some(at) if at > 0 => (&name[..at], &name[at..]),
        _ => (name, ""),
    };
    (2..)
        .map(|n| trash.join(format!("{stem} {n}{extension}")))
        .find(|candidate| !taken(candidate))
        .expect("an unused name exists")
}

/// What `osascript` is given. Every path is a plain, full path and its own argument; nothing
/// is ever put into a command string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub arguments: Vec<OsString>,
    pub moves: Vec<Move>,
    /// For each move, whether the owner's lock is to be cleared first.
    pub unlocks: Vec<bool>,
}

/// [`plan_items`] for plain moves to the Trash, with no user temporary folder.
pub fn plan(
    paths: &[PathBuf],
    home: &Path,
    ids: (u32, u32),
    prompt: &str,
    administrator: bool,
) -> Result<Plan, String> {
    let items: Vec<ElevatedItem> = paths.iter().cloned().map(ElevatedItem::trash).collect();
    plan_items(&items, home, None, ids, prompt, administrator)
}

/// The arguments for `/usr/bin/osascript`: the fixed AppleScript (`-e` per line), `--`, then
/// the dialog's sentence, the fixed shell script, the user, group, home folder and temporary
/// folder, and each item with its mode and its name in the Trash. Refuses anything that is
/// not a plain, full path.
pub fn plan_items(
    items: &[ElevatedItem],
    home: &Path,
    temp: Option<&Path>,
    ids: (u32, u32),
    prompt: &str,
    administrator: bool,
) -> Result<Plan, String> {
    if items.is_empty() {
        return Err("There is nothing to remove.".to_owned());
    }
    if items.len() > MAX_BATCH {
        return Err("Too many items for one request.".to_owned());
    }
    let plain = |path: &Path| -> Result<(), String> {
        let text = path.to_str().ok_or("A name can't be read as text.")?;
        if !path.is_absolute() || text.len() < 2 || text.contains('\0') {
            return Err("A path is not a plain, full path.".to_owned());
        }
        // (`Path::components` quietly drops a "." in the middle, so look at the text.)
        if text.split('/').any(|part| part == ".." || part == ".") || text.contains("//") {
            return Err("A path goes through \"..\" or \".\".".to_owned());
        }
        Ok(())
    };
    plain(home)?;
    if let Some(temp) = temp {
        plain(temp)?;
    }
    if prompt.contains('\0') {
        return Err("The sentence for the dialog is not valid.".to_owned());
    }
    let trash = home.join(".Trash");
    let mut used: HashSet<PathBuf> = HashSet::new();
    let mut moves: Vec<Move> = Vec::new();
    let mut unlocks: Vec<bool> = Vec::new();
    for item in items {
        let path = &item.path;
        plain(path)?;
        if let Some(at) = moves.iter().position(|m| &m.from == path) {
            unlocks[at] |= item.unlock;
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).ok_or("A path has no name.")?;
        let to = trash_name(&trash, name, &|p| used.contains(p) || fs::symlink_metadata(p).is_ok());
        used.insert(to.clone());
        moves.push(Move { from: path.clone(), to });
        unlocks.push(item.unlock);
    }
    let mut arguments: Vec<OsString> = Vec::new();
    for line in applescript(administrator) {
        arguments.push("-e".into());
        arguments.push(line.into());
    }
    arguments.push("--".into());
    arguments.push(prompt.into());
    arguments.push(ROOT_SCRIPT.into());
    arguments.push(ids.0.to_string().into());
    arguments.push(ids.1.to_string().into());
    arguments.push(home.as_os_str().to_owned());
    arguments.push(temp.map(|t| t.as_os_str().to_owned()).unwrap_or_default());
    for (m, unlock) in moves.iter().zip(&unlocks) {
        arguments.push(if *unlock { "u" } else { "t" }.into());
        arguments.push(m.from.as_os_str().to_owned());
        arguments.push(m.to.as_os_str().to_owned());
    }
    Ok(Plan { arguments, moves, unlocks })
}

/// Reads what `osascript` said when it failed.
pub fn parse_failure(stderr: &str) -> ElevationError {
    let lower = stderr.to_lowercase();
    if lower.contains("(-128)") || lower.contains("user canceled") || lower.contains("user cancelled") {
        return ElevationError::Declined;
    }
    let first = stderr.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("macOS could not do it.");
    ElevationError::Failed(first.chars().take(200).collect())
}

/// What the script printed, per item (matched by the item's number, never by its path). Lines
/// end in a carriage return or a line feed. An item the script did not mention is
/// [`Verdict::Unreported`]; a refusal of the whole request applies to every item.
pub fn parse_items(stdout: &str, moves: &[Move]) -> Vec<ItemReport> {
    let mut verdicts: Vec<Option<Verdict>> = vec![None; moves.len()];
    let mut whole: Option<String> = None;
    for line in stdout.split(['\r', '\n']) {
        let Some(rest) = line.strip_prefix("BLANKR\t") else { continue };
        let mut fields = rest.splitn(5, '\t');
        let (Some(number), Some(status), Some(code), Some(text)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let extra = fields.next().unwrap_or("");
        let Ok(number) = number.parse::<usize>() else { continue };
        let (code, text) = (code.to_owned(), text.trim().to_owned());
        let verdict = match status {
            "moved" => Verdict::Moved { note: Some(text).filter(|t| !t.is_empty()) },
            "gone" => Verdict::Gone,
            "refused" => Verdict::Refused { code, text },
            "failed" => Verdict::Failed { code, text, acl: extra.trim() == "acl" },
            _ => continue,
        };
        match number {
            0 => whole = Some(verdict_text(&verdict)),
            n if n <= moves.len() => verdicts[n - 1] = Some(verdict),
            _ => {}
        }
    }
    moves
        .iter()
        .zip(verdicts)
        .map(|(m, verdict)| {
            let verdict = verdict.unwrap_or_else(|| match &whole {
                Some(text) => Verdict::Refused { code: "request".to_owned(), text: text.clone() },
                None => Verdict::Unreported,
            });
            ItemReport { path: m.from.clone(), verdict }
        })
        .collect()
}

fn verdict_text(verdict: &Verdict) -> String {
    match verdict {
        Verdict::Refused { text, .. } | Verdict::Failed { text, .. } => text.clone(),
        _ => String::new(),
    }
}

/// What the script printed, as the refusals only (path and sentence): the older shape of
/// [`parse_items`].
pub fn parse_report(stdout: &str, moves: &[Move]) -> Refused {
    parse_items(stdout, moves)
        .into_iter()
        .filter_map(|r| match r.verdict {
            Verdict::Refused { text, .. } | Verdict::Failed { text, .. } => Some((r.path, text)),
            _ => None,
        })
        .collect()
}

/// The real thing: the system's authorisation dialog through `osascript`.
#[cfg(target_os = "macos")]
pub struct AdminElevator {
    home: PathBuf,
    temp: Option<PathBuf>,
    ids: (u32, u32),
    prompt: String,
    administrator: bool,
}

#[cfg(target_os = "macos")]
impl AdminElevator {
    /// `prompt` is the sentence the system's dialog shows, such as "blankr. wants to move
    /// items to the Trash." (no names of items).
    pub fn new(home: &Path, ids: (u32, u32), prompt: &str) -> AdminElevator {
        AdminElevator { home: home.to_path_buf(), temp: None, ids, prompt: prompt.to_owned(), administrator: true }
    }

    /// Also allows items directly inside the user's temporary folder (`/var/folders/.../T`).
    pub fn with_temp(mut self, temp: Option<&Path>) -> AdminElevator {
        self.temp = temp.map(Path::to_path_buf);
        self
    }

    /// For tests: the same script as the current user, so that no dialog is shown.
    #[cfg(test)]
    fn without_privileges(home: &Path, ids: (u32, u32)) -> AdminElevator {
        AdminElevator { administrator: false, ..AdminElevator::new(home, ids, "Test.") }
    }
}

#[cfg(target_os = "macos")]
impl Elevator for AdminElevator {
    fn trash_with_password(&self, paths: &[PathBuf]) -> Result<Refused, ElevationError> {
        let items: Vec<ElevatedItem> = paths.iter().cloned().map(ElevatedItem::trash).collect();
        let reports = self.trash_items(&items)?;
        Ok(reports
            .into_iter()
            .filter_map(|r| match r.verdict {
                Verdict::Refused { text, .. } | Verdict::Failed { text, .. } => Some((r.path, text)),
                _ => None,
            })
            .collect())
    }

    fn trash_items(&self, items: &[ElevatedItem]) -> Result<Vec<ItemReport>, ElevationError> {
        let plan = plan_items(items, &self.home, self.temp.as_deref(), self.ids, &self.prompt, self.administrator)
            .map_err(ElevationError::Failed)?;
        let output = std::process::Command::new("/usr/bin/osascript")
            .args(&plan.arguments)
            // So that names with accents are read as they are written.
            .env("LC_ALL", "en_US.UTF-8")
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| ElevationError::Failed(e.to_string()))?;
        if output.status.success() {
            let reports = parse_items(&String::from_utf8_lossy(&output.stdout), &plan.moves);
            // The caller asked about each path it gave: answer for each, in its order.
            Ok(items
                .iter()
                .map(|item| {
                    reports
                        .iter()
                        .find(|r| r.path == item.path)
                        .cloned()
                        .unwrap_or(ItemReport { path: item.path.clone(), verdict: Verdict::Unreported })
                })
                .collect())
        } else {
            Err(parse_failure(&String::from_utf8_lossy(&output.stderr)))
        }
    }
}

fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Whether a program is running from inside this application bundle. Read-only: asks `ps`
/// for the programs' paths (no `lsof`).
#[cfg(target_os = "macos")]
pub fn app_is_running(bundle: &Path) -> bool {
    let Some(text) = bundle.to_str() else { return false };
    if !text.ends_with(".app") {
        return false;
    }
    let prefix = format!("{text}/Contents/");
    std::process::Command::new("/bin/ps")
        .args(["-axo", "comm="])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l.starts_with(&prefix)))
        .unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
pub fn app_is_running(_bundle: &Path) -> bool {
    false
}

/// The reason for an item that is still there after the elevated step, from what the script
/// said and what the disk says (`facts`: flags, Full Disk Access). Never a success, and never
/// "needs your password" again: what the password could not do is remembered as what it is.
pub fn reason_after_password(home: &Path, path: &Path, verdict: &Verdict, facts: &Facts) -> Reason {
    if is_os_protected(facts.flags) {
        return Reason::SystemProtected;
    }
    if is_user_locked(facts.flags) {
        return Reason::Locked;
    }
    let other_disk =
        || Reason::Kept("It is on another disk than the Trash. Move it to the Trash in Finder.".to_owned());
    match verdict {
        Verdict::Moved { .. } => Reason::Other("The system said it was moved, but it is still there.".to_owned()),
        Verdict::Gone => Reason::Gone,
        Verdict::Unreported => Reason::Other("It could not be removed, and macOS did not say why.".to_owned()),
        Verdict::Refused { code, text } => match code.as_str() {
            "protected" => Reason::SystemProtected,
            "locked" => Reason::Locked,
            "taken" => Reason::Other("Its name in the Trash was taken just then. Try again.".to_owned()),
            "disk" => other_disk(),
            "request" | "" => Reason::Other(if text.trim().is_empty() {
                "It could not be removed, even with your password.".to_owned()
            } else {
                text.trim().to_owned()
            }),
            _ => Reason::Kept(text.trim().to_owned()),
        },
        Verdict::Failed { code, text, acl } => match code.as_str() {
            "eperm" | "eacces" if *acl => Reason::Kept(
                "An access rule on it or its folder forbids removing it, even with your password.".to_owned(),
            ),
            // Root, no flag, no access rule: what is left is macOS privacy protection.
            "eperm" if is_app_bundle(path, home) && !is_privacy_protected(path, home) => Reason::AppManagement,
            "eperm" if facts.full_access => Reason::SystemProtected,
            "eperm" => Reason::Privacy,
            "eacces" => Reason::Kept("macOS said no, even with your password. Remove it in Finder.".to_owned()),
            "ebusy" => Reason::InUse,
            "erofs" => Reason::ReadOnly,
            "exdev" => other_disk(),
            "enoent" => Reason::Gone,
            "skipped" => Reason::Other(text.trim().to_owned()),
            _ => Reason::Kept("It could not be moved, even with your password. Remove it in Finder.".to_owned()),
        },
    }
}

/// Takes the items of `outcome` that failed for want of a password and, if the gate still
/// allows them, asks the system to remove them in one batch. `allowed` names the items the
/// confirmation said would need the password; with `|_| true` every such item that failed is
/// tried (after the user pressed the button for it).
pub fn escalate(
    policy: &Policy,
    mut outcome: Outcome,
    elevator: &dyn Elevator,
    cancel: &AtomicBool,
    allowed: &dyn Fn(&Path) -> bool,
) -> Outcome {
    let wanted = |f: &Failure| f.reason == Reason::NeedsAdmin && f.action == Action::Trash && allowed(&f.path);
    let (candidates, rest): (Vec<Failure>, Vec<Failure>) = outcome.failed.into_iter().partition(wanted);
    outcome.failed = rest;
    // The last look, immediately before asking.
    let mut approved: Vec<(Failure, bool)> = Vec::new();
    for mut failure in candidates {
        // Never a password prompt for something a password cannot change.
        let reason = policy.refine(&failure.path, Reason::NeedsAdmin);
        if reason != Reason::NeedsAdmin {
            failure.reason = reason;
            outcome.failed.push(failure);
            continue;
        }
        match policy.authorize_elevated(&failure.path) {
            Ok(()) => approved.push((failure, false)),
            Err(super::safety::Refusal::Gone) => outcome.gone.push(failure.path),
            Err(refusal) => {
                failure.reason = reason_for(refusal);
                outcome.failed.push(failure);
            }
        }
    }
    send(policy, outcome, approved, elevator, cancel)
}

/// Sends already approved items (the flag says whether the owner's lock is cleared first) to
/// the elevated step and folds the answer into `outcome`: what the disk shows as gone is done,
/// the rest is re-classified from what the system said about that very item.
pub(crate) fn send(
    policy: &Policy,
    mut outcome: Outcome,
    approved: Vec<(Failure, bool)>,
    elevator: &dyn Elevator,
    cancel: &AtomicBool,
) -> Outcome {
    // A running app is asked to quit first, as Finder does; nothing is sent for it.
    let (running, approved): (Vec<_>, Vec<_>) = approved.into_iter().partition(|(f, _)| app_is_running(&f.path));
    for (mut failure, _) in running {
        failure.reason = Reason::InUse;
        outcome.failed.push(failure);
    }
    let (batch, extra) =
        if approved.len() > MAX_BATCH { approved.split_at(MAX_BATCH) } else { (&approved[..], &[][..]) };
    outcome.failed.extend(extra.iter().map(|(f, _)| f.clone()));
    if batch.is_empty() {
        return outcome;
    }
    let items: Vec<ElevatedItem> =
        batch.iter().map(|(f, unlock)| ElevatedItem { path: f.path.clone(), unlock: *unlock }).collect();
    let result = if cancel.load(Ordering::Relaxed) {
        outcome.cancelled = true;
        Err(ElevationError::Declined)
    } else {
        elevator.trash_items(&items)
    };
    if result == Err(ElevationError::Declined) && !outcome.cancelled {
        outcome.declined = true;
    }
    for (failure, _) in batch {
        if !present(&failure.path) {
            outcome.done.push(Done { path: failure.path.clone(), size: failure.size, action: Action::Trash });
            continue;
        }
        let reason = match &result {
            Ok(reports) => {
                let verdict = reports
                    .iter()
                    .find(|r| r.path == failure.path)
                    .map(|r| r.verdict.clone())
                    .unwrap_or(Verdict::Unreported);
                let facts = policy.facts(&failure.path, None, "");
                reason_after_password(policy.home(), &failure.path, &verdict, &facts)
            }
            Err(ElevationError::Declined) => failure.reason.clone(),
            Err(ElevationError::Failed(message)) => Reason::Other(message.clone()),
        };
        outcome.failed.push(Failure { reason, ..failure.clone() });
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::access::{SF_NOUNLINK, UF_IMMUTABLE};

    #[cfg(unix)]
    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    #[cfg(unix)]
    fn text(arguments: &[OsString]) -> Vec<String> {
        arguments.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[cfg(unix)]
    const HOSTILE: [&str; 9] = [
        "/Library/Caches/with space",
        "/Library/Caches/it's \"quoted\" `x` $(touch pwned) ; & |",
        "/Library/Caches/two\nlines",
        "/Library/Caches/caf\u{e9} \u{65e5}\u{672c} \u{1f600}",
        "/Library/Caches/-rf",
        "/Library/Caches/--help",
        "/Library/Caches/\\backslash",
        "/Library/Caches/*",
        "/Library/Caches/tab\there",
    ];

    #[cfg(unix)]
    #[test]
    fn arguments_are_the_fixed_script_then_each_path_on_its_own() {
        let list = paths(&HOSTILE);
        let home = Path::new("/Users/nobody-here");
        let plan = plan(&list, home, (501, 20), "Prompt.", true).unwrap();
        let t = text(&plan.arguments);
        let lines = applescript(true);
        for (i, line) in lines.iter().enumerate() {
            assert_eq!(t[2 * i], "-e");
            assert_eq!(t[2 * i + 1], *line);
        }
        let at = lines.len() * 2;
        assert_eq!(t[at], "--");
        assert_eq!(t[at + 1], "Prompt.");
        assert_eq!(t[at + 2], ROOT_SCRIPT);
        assert_eq!(&t[at + 3..at + 7], ["501", "20", "/Users/nobody-here", ""]);
        let rest = &t[at + 7..];
        assert_eq!(rest.len(), HOSTILE.len() * 3);
        for (i, name) in HOSTILE.iter().enumerate() {
            assert_eq!(rest[3 * i], "t");
            assert_eq!(rest[3 * i + 1], *name, "each path is its own argument, untouched");
            let to = &rest[3 * i + 2];
            assert!(to.starts_with("/Users/nobody-here/.Trash/") && !to[26..].contains('/'), "{to:?}");
        }
        // Neither fixed text holds anything of the paths.
        let script = lines.join("\n");
        assert!(!script.contains("Library") && !script.contains(" rm "));
        for fixed in [script.as_str(), ROOT_SCRIPT] {
            for bad in ["sudo", "rm -", "rm \"", "eval ", "find ", "xargs", "sh -c \"$"] {
                assert!(!fixed.contains(bad), "{bad}");
            }
        }
        // Only the one administrator line asks for rights, and only when told to.
        assert_eq!(script.matches("administrator").count(), 1);
        assert!(!applescript(false).join("\n").contains("administrator"));
    }

    #[cfg(unix)]
    #[test]
    fn plain_paths_only() {
        let home = Path::new("/Users/nobody-here");
        let go = |list: &[&str]| plan(&paths(list), home, (1, 1), "x", true);
        for bad in ["relative/path", "-rf", "", "/", "/Library/Caches/../../etc/passwd", "/Library/./Caches/x", "//x"] {
            assert!(go(&[bad]).is_err(), "{bad:?}");
        }
        assert!(go(&[]).is_err());
        let many: Vec<PathBuf> = (0..=MAX_BATCH).map(|i| PathBuf::from(format!("/Library/Caches/x{i}"))).collect();
        assert!(plan(&many, home, (1, 1), "x", true).is_err());
        // One bad item among good ones refuses the whole request.
        assert!(go(&["/Library/Caches/ok", "../bad"]).is_err());
        // A bad home is refused too.
        assert!(plan(&paths(&["/Library/Caches/ok"]), Path::new("home"), (1, 1), "x", true).is_err());
        assert!(plan(&paths(&["/Library/Caches/ok"]), Path::new("/Users/../x"), (1, 1), "x", true).is_err());
        // The same path twice is sent once.
        assert_eq!(go(&["/Library/Caches/a", "/Library/Caches/a"]).unwrap().moves.len(), 1);
        use std::os::unix::ffi::OsStringExt;
        let odd = PathBuf::from(OsString::from_vec(b"/Library/Caches/\xff".to_vec()));
        assert!(plan(&[odd], home, (1, 1), "x", true).is_err(), "names that are not text are not sent");
    }

    // Mac paths: the script this plans for runs only there.
    #[cfg(unix)]
    #[test]
    fn names_in_the_trash_are_unique() {
        let trash = Path::new("/h/.Trash");
        let taken = |p: &Path| p == Path::new("/h/.Trash/a.txt") || p == Path::new("/h/.Trash/a 2.txt");
        assert_eq!(trash_name(trash, "b", &taken), PathBuf::from("/h/.Trash/b"));
        assert_eq!(trash_name(trash, "a.txt", &taken), PathBuf::from("/h/.Trash/a 3.txt"));
        let all = |p: &Path| p == Path::new("/h/.Trash/Foo") || p == Path::new("/h/.Trash/Foo 2");
        assert_eq!(trash_name(trash, "Foo", &all), PathBuf::from("/h/.Trash/Foo 3"));
        let plan = plan(
            &[PathBuf::from("/Library/Caches/x"), PathBuf::from("/Library/Logs/x")],
            Path::new("/nonexistent/home"),
            (1, 1),
            "x",
            true,
        )
        .unwrap();
        assert_eq!(plan.moves[0].to, PathBuf::from("/nonexistent/home/.Trash/x"));
        assert_eq!(plan.moves[1].to, PathBuf::from("/nonexistent/home/.Trash/x 2"), "two of one name in one batch");
    }

    #[test]
    fn what_osascript_says() {
        assert_eq!(parse_failure("execution error: User canceled. (-128)"), ElevationError::Declined);
        assert_eq!(
            parse_failure("\n  execution error: The administrator user name or password was incorrect. (-60007)\nmore"),
            ElevationError::Failed(
                "execution error: The administrator user name or password was incorrect. (-60007)".into()
            )
        );
        assert!(matches!(parse_failure(""), ElevationError::Failed(m) if !m.is_empty()));
    }

    fn two_moves() -> Vec<Move> {
        vec![
            Move { from: PathBuf::from("/Library/Caches/a"), to: PathBuf::from("/h/.Trash/a") },
            Move { from: PathBuf::from("/Library/Caches/b\nc\td"), to: PathBuf::from("/h/.Trash/b\nc\td") },
            Move { from: PathBuf::from("/Library/Caches/e"), to: PathBuf::from("/h/.Trash/e") },
        ]
    }

    #[test]
    fn the_scripts_report_is_read_back_per_item_even_with_carriage_returns() {
        let moves = two_moves();
        // AppleScript hands the output back with carriage returns instead of line feeds.
        let out = "BLANKR\t1\tmoved\tok\t\t\rBLANKR\t2\tfailed\teperm\tmv: rename x to y: Operation not permitted\tacl\rBLANKR\t3\trefused\tlocked\tIt is locked.\t\r";
        let reports = parse_items(out, &moves);
        assert_eq!(reports.len(), 3);
        assert_eq!(reports[0].verdict, Verdict::Moved { note: None });
        assert_eq!(
            reports[1].verdict,
            Verdict::Failed {
                code: "eperm".into(),
                text: "mv: rename x to y: Operation not permitted".into(),
                acl: true
            }
        );
        assert_eq!(reports[1].path, PathBuf::from("/Library/Caches/b\nc\td"), "found by number, not by name");
        assert_eq!(reports[2].verdict, Verdict::Refused { code: "locked".into(), text: "It is locked.".into() });
        // The same with line feeds, and a first line that is a success (the old reader lost
        // every refusal that did not come first).
        let lf = out.replace('\r', "\n");
        assert_eq!(parse_items(&lf, &moves), reports);
        let refused = parse_report(out, &moves);
        assert_eq!(refused.len(), 2);
        assert!(refused[0].1.contains("Operation not permitted"));
    }

    #[test]
    fn a_missing_line_is_unreported_and_a_whole_refusal_covers_everything() {
        let moves = two_moves();
        let reports =
            parse_items("BLANKR\t1\tgone\tok\t\t\nnoise\nBLANKR\tx\tmoved\tok\t\t\nBLANKR\t9\tmoved\tok\t\t\n", &moves);
        assert_eq!(reports[0].verdict, Verdict::Gone);
        assert_eq!(reports[1].verdict, Verdict::Unreported);
        assert_eq!(reports[2].verdict, Verdict::Unreported, "a number outside the request is ignored");
        let whole = parse_items("BLANKR\t0\trefused\trequest\tThe home folder is not a real folder.\t\n", &moves);
        assert!(
            whole.iter().all(|r| matches!(&r.verdict, Verdict::Refused { text, .. } if text.contains("home folder")))
        );
        assert!(parse_items("", &moves).iter().all(|r| r.verdict == Verdict::Unreported));
        let moved_with_note = parse_items("BLANKR\t1\tmoved\tok\tOwnership could not be handed to you: x\t\n", &moves);
        assert!(matches!(&moved_with_note[0].verdict, Verdict::Moved { note: Some(n) } if n.contains("Ownership")));
    }

    fn eperm(acl: bool) -> Verdict {
        Verdict::Failed { code: "eperm".into(), text: "mv: rename: Operation not permitted".into(), acl }
    }

    #[test]
    fn a_failure_after_the_password_is_reclassified_from_what_the_system_said() {
        let home = Path::new("/Users/t");
        let after =
            |path: &str, verdict: Verdict, facts: Facts| reason_after_password(home, Path::new(path), &verdict, &facts);
        let plain = Facts::default;
        // Other developers' apps: App Management, not Full Disk Access.
        assert_eq!(after("/Applications/Foo.app", eperm(false), plain()), Reason::AppManagement);
        assert_eq!(after("/Users/t/Applications/Foo.app", eperm(false), plain()), Reason::AppManagement);
        // Private places, and other apps' data (the macl mark): Full Disk Access.
        assert_eq!(after("/Users/t/Library/Containers/com.foo", eperm(false), plain()), Reason::Privacy);
        assert_eq!(
            after("/Users/t/Library/Application Support/Foo", eperm(false), Facts { macl: true, ..plain() }),
            Reason::Privacy
        );
        assert_eq!(after("/Library/Application Support/Foo", eperm(false), plain()), Reason::Privacy);
        // An access rule is not privacy protection.
        assert!(
            matches!(after("/Library/Caches/x", eperm(true), plain()), Reason::Kept(m) if m.contains("access rule"))
        );
        // With Full Disk Access already on, nothing is left to try.
        let granted = Facts { full_access: true, ..plain() };
        assert_eq!(after("/Library/Application Support/Foo", eperm(false), granted), Reason::SystemProtected);
        // Flags decide before anything else.
        assert_eq!(
            after("/Library/Caches/x", eperm(false), Facts { flags: SF_NOUNLINK, ..plain() }),
            Reason::SystemProtected
        );
        assert_eq!(after("/Library/Caches/x", eperm(false), Facts { flags: UF_IMMUTABLE, ..plain() }), Reason::Locked);
        // The script's own refusals.
        let refused = |code: &str, text: &str| Verdict::Refused { code: code.into(), text: text.into() };
        assert_eq!(after("/Library/Caches/x", refused("locked", "t"), plain()), Reason::Locked);
        assert_eq!(after("/Library/Caches/x", refused("protected", "t"), plain()), Reason::SystemProtected);
        assert_eq!(
            after("/Library/Caches/x", refused("link", "It is a link."), plain()),
            Reason::Kept("It is a link.".into())
        );
        assert!(
            matches!(after("/Library/Caches/x", refused("taken", "t"), plain()), Reason::Other(m) if m.contains("Try again"))
        );
        assert!(
            matches!(after("/Library/Caches/x", refused("disk", "t"), plain()), Reason::Kept(m) if m.contains("Finder"))
        );
        // Other system answers.
        let failed = |code: &str, text: &str| Verdict::Failed { code: code.into(), text: text.into(), acl: false };
        assert_eq!(after("/Library/Caches/x", failed("ebusy", "Resource busy"), plain()), Reason::InUse);
        assert_eq!(after("/Library/Caches/x", failed("erofs", "Read-only file system"), plain()), Reason::ReadOnly);
        assert!(
            matches!(after("/Library/Caches/x", failed("eacces", "Permission denied"), plain()), Reason::Kept(m) if m.contains("even with your password"))
        );
        assert!(
            matches!(after("/Library/Caches/x", failed("exdev", "x"), plain()), Reason::Kept(m) if m.contains("another disk"))
        );
        assert!(
            matches!(after("/Library/Caches/x", failed("skipped", "mv said it was done, but the item is not in the Trash."), plain()), Reason::Other(m) if m.contains("not in the Trash"))
        );
        assert!(
            matches!(after("/Library/Caches/x", failed("other", "mv: weird"), plain()), Reason::Kept(m) if m.contains("even with your password"))
        );
        assert!(matches!(after("/Library/Caches/x", Verdict::Unreported, plain()), Reason::Other(_)));
        assert!(
            matches!(after("/Library/Caches/x", Verdict::Moved { note: None }, plain()), Reason::Other(m) if m.contains("still there"))
        );
    }

    /// The real script, run for real as the current user on a made-up home folder: the root
    /// part cannot be exercised here, but everything else about it (the AppleScript, the
    /// quoting, the checks and the move) can.
    #[cfg(target_os = "macos")]
    mod real_script {
        use super::*;
        use crate::cleaner::testing::Tree;
        use std::os::unix::fs::MetadataExt;
        use std::process::Command;

        fn ids(tree: &Tree) -> (u32, u32) {
            let meta = fs::metadata(tree.home()).unwrap();
            (meta.uid(), meta.gid())
        }

        fn run_shell(tree: &Tree, ids: (u32, u32), home: &Path, pairs: &[(&Path, &Path)]) -> String {
            let triples: Vec<(&str, &Path, &Path)> = pairs.iter().map(|(a, b)| ("t", *a, *b)).collect();
            run_script(tree, ROOT_SCRIPT, ids, home, "", &triples)
        }

        fn run_script(
            tree: &Tree,
            script: &str,
            ids: (u32, u32),
            home: &Path,
            temp: &str,
            triples: &[(&str, &Path, &Path)],
        ) -> String {
            let mut command = Command::new("/bin/sh");
            command.arg("-c").arg(script).arg("sh").arg(ids.0.to_string()).arg(ids.1.to_string()).arg(home).arg(temp);
            for (mode, from, to) in triples {
                command.arg(mode).arg(from).arg(to);
            }
            let _ = tree;
            let out = command.output().unwrap();
            assert!(out.status.success(), "the script always exits 0");
            String::from_utf8_lossy(&out.stdout).into_owned()
        }

        #[test]
        fn both_scripts_compile_and_the_shell_part_parses() {
            let tree = Tree::new("elevate-compile");
            for administrator in [true, false] {
                let target = tree.root().join(format!("compiled-{administrator}.scpt"));
                let mut command = Command::new("/usr/bin/osacompile");
                for line in applescript(administrator) {
                    command.arg("-e").arg(line);
                }
                let out = command.arg("-o").arg(&target).output().unwrap();
                assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
                assert!(target.exists());
            }
            let file = tree.file("script.sh", ROOT_SCRIPT.as_bytes());
            let out = Command::new("/bin/sh").arg("-n").arg(&file).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }

        #[test]
        fn hostile_names_survive_applescript_and_the_shell() {
            let tree = Tree::new("elevate-hostile");
            let names = [
                "with space",
                "it's \"quoted\" `touch pwned` $(touch pwned) ; & | > pwned",
                "two\nlines",
                "caf\u{e9} \u{65e5}\u{672c} \u{1f600}",
                "-rf",
                "--help",
                "\\backslash \\n",
                "star *",
                "tab\there",
                "dup.txt",
            ];
            let mut sources = Vec::new();
            for name in names {
                sources.push(
                    tree.home_file(&format!("Library/Caches/{name}/inner/data"), b"x")
                        .parent()
                        .unwrap()
                        .parent()
                        .unwrap()
                        .to_path_buf(),
                );
            }
            let ids = ids(&tree);
            let elevator = AdminElevator::without_privileges(&tree.home(), ids);
            let refused = elevator.trash_with_password(&sources).expect("the script runs");
            assert!(refused.is_empty(), "{refused:?}");
            for (source, name) in sources.iter().zip(names) {
                assert!(!source.exists(), "{name:?} is gone from its place");
                let moved = tree.home().join(".Trash").join(name);
                assert!(moved.join("inner/data").exists(), "{name:?} is in the Trash");
                assert_eq!(fs::metadata(&moved).unwrap().uid(), ids.0);
            }
            assert!(!tree.home().join("pwned").exists() && !Path::new("pwned").exists());
            assert!(!tree.home().join("Library/Caches/pwned").exists());
        }

        #[test]
        fn a_name_that_is_taken_in_the_trash_gets_another() {
            let tree = Tree::new("elevate-taken");
            tree.home_file(".Trash/Foo.cache", b"old");
            let a = tree.home_file("Library/Caches/Foo.cache", b"new");
            let elevator = AdminElevator::without_privileges(&tree.home(), ids(&tree));
            assert!(elevator.trash_with_password(std::slice::from_ref(&a)).unwrap().is_empty());
            assert!(!a.exists());
            assert_eq!(fs::read(tree.home().join(".Trash/Foo.cache")).unwrap(), b"old", "never overwritten");
            assert_eq!(fs::read(tree.home().join(".Trash/Foo 2.cache")).unwrap(), b"new");
        }

        #[test]
        fn the_script_itself_refuses_what_the_gate_would() {
            use std::os::unix::fs::symlink;
            let tree = Tree::new("elevate-script-refuses");
            let (home, ids) = (tree.home(), ids(&tree));
            let trash = home.join(".Trash");
            let to = |n: &str| trash.join(n);
            let precious = tree.file("outside/precious/doc", b"keep");
            tree.dir("home/Library/Caches");
            let link = home.join("Library/Caches/com.foo.Link");
            symlink(precious.parent().unwrap(), &link).unwrap();
            let docs = tree.home_file("Documents/thesis.txt", b"keep");
            let apple = tree.home_file("Library/Caches/com.apple.Safari/x", b"x").parent().unwrap().to_path_buf();
            let hidden = tree.home_file("Library/Caches/.hidden/x", b"x").parent().unwrap().to_path_buf();
            let deep = tree.home_file("Library/Caches/com.foo.Deep/inner/x", b"x");
            let locked = tree.home_file("Library/Caches/com.foo.Locked", b"x");
            let flagged = Command::new("/usr/bin/chflags").arg("uchg").arg(&locked).status().unwrap();
            assert!(flagged.success());
            let plain_app = tree.home_file("Applications/readme.txt", b"x");
            let dotdot = home.join("Library/Caches/../Documents/thesis.txt");
            let system = Path::new("/usr/bin/true");
            let fine = tree.home_file("Library/Caches/com.foo.Fine/x", b"x").parent().unwrap().to_path_buf();
            let wholes: Vec<(&Path, PathBuf)> = vec![
                (&link, to("a")),
                (&docs, to("b")),
                (&apple, to("c")),
                (&hidden, to("d")),
                (&deep, to("e")),
                (&locked, to("f")),
                (&plain_app, to("g")),
                (&dotdot, to("h")),
                (system, to("i")),
                (&fine, trash.join("sub/j")),
                (&fine, home.join("Library/Caches/j")),
                (Path::new("relative"), to("k")),
            ];
            let pairs: Vec<(&Path, &Path)> = wholes.iter().map(|(a, b)| (*a, b.as_path())).collect();
            let out = run_shell(&tree, ids, &home, &pairs);
            let refused = out.lines().filter(|l| l.contains("\trefused\t")).count();
            let _ = Command::new("/usr/bin/chflags").arg("nouchg").arg(&locked).status();
            assert_eq!(refused, pairs.len(), "{out}");
            assert!(!out.contains("\tmoved\t"), "{out}");
            assert!(precious.exists() && link.exists() && docs.exists() && apple.exists() && fine.exists());
            assert!(deep.exists() && locked.exists() && plain_app.exists() && hidden.exists());
            assert_eq!(fs::read_dir(&trash).unwrap().count(), 0, "nothing reached the Trash");
        }

        #[test]
        fn the_script_refuses_everything_for_a_wrong_user_or_home() {
            let tree = Tree::new("elevate-script-user");
            let (home, (uid, gid)) = (tree.home(), ids(&tree));
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let dst = home.join(".Trash/A");
            let out = run_shell(&tree, (uid.wrapping_add(1), gid), &home, &[(&a, &dst)]);
            assert!(out.contains("refused") && !out.contains("\tmoved\t"), "{out}");
            let out = run_shell(&tree, (uid, gid), &tree.root().join("home/../home"), &[(&a, &dst)]);
            assert!(out.contains("refused") && !out.contains("\tmoved\t"), "{out}");
            let out = run_shell(&tree, (uid, gid), Path::new("home"), &[(&a, &dst)]);
            assert!(out.contains("refused") && !out.contains("\tmoved\t"), "{out}");
            let out = run_shell(&tree, (uid, gid), &home, &[(&a, &dst)]);
            assert!(out.contains("\tmoved\t") && !a.exists(), "{out}");
        }

        /// Runs one item through the script and returns its single line, split into fields.
        fn one(tree: &Tree, mode: &str, from: &Path, to: &Path) -> Vec<String> {
            let out = run_script(tree, ROOT_SCRIPT, ids(tree), &tree.home(), "", &[(mode, from, to)]);
            let line =
                out.lines().find(|l| l.starts_with("BLANKR\t1\t")).unwrap_or_else(|| panic!("no answer: {out:?}"));
            line.split('\t').map(str::to_owned).collect()
        }

        fn chflags(flag: &str, path: &Path) {
            assert!(Command::new("/usr/bin/chflags").arg(flag).arg(path).status().unwrap().success());
        }

        #[test]
        fn a_user_lock_is_refused_unless_this_item_was_confirmed_for_unlocking() {
            let tree = Tree::new("elevate-uchg");
            let to = tree.home().join(".Trash/locked");
            for flag in ["uchg", "uappnd"] {
                let item = tree.home_file("Library/Caches/com.foo.Locked/x", b"x").parent().unwrap().to_path_buf();
                chflags(flag, &item);
                let said = one(&tree, "t", &item, &to);
                assert_eq!((said[2].as_str(), said[3].as_str()), ("refused", "locked"), "{flag}: {said:?}");
                assert!(item.exists());
                // Confirmed for this item: the owner's flags are cleared, and it moves.
                let said = one(&tree, "u", &item, &to);
                assert_eq!(said[2], "moved", "{flag}: {said:?}");
                assert!(!item.exists() && to.exists());
                fs::remove_dir_all(&to).unwrap();
            }
        }

        #[test]
        fn an_unlock_that_was_not_asked_for_changes_nothing() {
            let tree = Tree::new("elevate-nodump");
            // `nodump` is not a lock, and an unflagged item in unlock mode just moves.
            let item = tree.home_file("Library/Caches/com.foo.Dump/x", b"x").parent().unwrap().to_path_buf();
            chflags("nodump", &item);
            assert_eq!(one(&tree, "t", &item, &tree.home().join(".Trash/a"))[2], "moved");
            let plain = tree.home_file("Library/Caches/com.foo.Plain/x", b"x").parent().unwrap().to_path_buf();
            assert_eq!(one(&tree, "u", &plain, &tree.home().join(".Trash/b"))[2], "moved");
            assert_eq!(one(&tree, "x", &plain, &tree.home().join(".Trash/c"))[3], "mode");
        }

        #[test]
        fn an_access_rule_that_forbids_deleting_is_reported_as_one() {
            let tree = Tree::new("elevate-acl");
            let item = tree.home_file("Library/Caches/com.foo.Acl/x", b"x").parent().unwrap().to_path_buf();
            let status = Command::new("/bin/chmod").args(["+a", "everyone deny delete"]).arg(&item).status().unwrap();
            assert!(status.success());
            let said = one(&tree, "t", &item, &tree.home().join(".Trash/Acl"));
            let _ = Command::new("/bin/chmod").args(["-N"]).arg(&item).status();
            assert_eq!(said[2], "failed", "{said:?}");
            assert_eq!(said.get(5).map(String::as_str), Some("acl"), "{said:?}");
            assert!(item.exists());
            let report = ItemReport {
                path: item.clone(),
                verdict: Verdict::Failed { code: said[3].clone(), text: said[4].clone(), acl: true },
            };
            let reason = reason_after_password(&tree.home(), &item, &report.verdict, &Facts::default());
            assert!(matches!(reason, Reason::Kept(m) if m.contains("access rule")));
        }

        #[test]
        fn what_is_inside_does_not_matter_only_the_item_moves() {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let tree = Tree::new("elevate-inside");
            let outside = tree.file("outside/keep.txt", b"keep");
            let root = tree.home().join("Library/Caches/com.foo.Big");
            for d in 0..30 {
                for f in 0..100 {
                    tree.home_file(&format!("Library/Caches/com.foo.Big/d{d}/f{f}"), b"x");
                }
            }
            // A link out, a second name for a file, a read-only file in a read-only folder.
            symlink(&outside, root.join("link-out")).unwrap();
            fs::hard_link(root.join("d0/f0"), root.join("d1/hard")).unwrap();
            fs::set_permissions(root.join("d2/f0"), fs::Permissions::from_mode(0o444)).unwrap();
            fs::set_permissions(root.join("d2"), fs::Permissions::from_mode(0o555)).unwrap();
            let said = one(&tree, "t", &root, &tree.home().join(".Trash/Big"));
            let moved = tree.home().join(".Trash/Big");
            assert_eq!(said[2], "moved", "{said:?}");
            assert!(!root.exists() && moved.join("d29/f99").exists() && moved.join("d1/hard").exists());
            assert_eq!(fs::read(&outside).unwrap(), b"keep", "a link inside is moved, never followed");
            fs::set_permissions(moved.join("d2"), fs::Permissions::from_mode(0o755)).unwrap();
        }

        #[test]
        fn one_failing_item_does_not_stop_the_rest_and_each_gets_its_own_answer() {
            let tree = Tree::new("elevate-batch");
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let b = tree.home_file("Library/Caches/com.foo.B/x", b"x").parent().unwrap().to_path_buf();
            let c = tree.home_file("Library/Caches/com.foo.C/x", b"x").parent().unwrap().to_path_buf();
            chflags("uchg", &b);
            let gone = tree.home().join("Library/Caches/com.foo.Gone");
            let list = [a.clone(), b.clone(), gone.clone(), c.clone()];
            let elevator = AdminElevator::without_privileges(&tree.home(), ids(&tree));
            let items: Vec<ElevatedItem> = list.iter().cloned().map(ElevatedItem::trash).collect();
            let reports = elevator.trash_items(&items).unwrap();
            chflags("nouchg", &b);
            let kinds: Vec<&str> = reports
                .iter()
                .map(|r| match &r.verdict {
                    Verdict::Moved { .. } => "moved",
                    Verdict::Gone => "gone",
                    Verdict::Refused { code, .. } => code.as_str(),
                    other => panic!("{other:?}"),
                })
                .collect();
            assert_eq!(kinds, ["moved", "locked", "gone", "moved"]);
            assert!(!a.exists() && b.exists() && !c.exists());
        }

        #[test]
        fn a_taken_name_in_the_trash_is_refused_not_overwritten() {
            let tree = Tree::new("elevate-race");
            tree.home_file(".Trash/Foo", b"old");
            let a = tree.home_file("Library/Caches/Foo", b"new");
            let said = one(&tree, "t", &a, &tree.home().join(".Trash/Foo"));
            assert_eq!((said[2].as_str(), said[3].as_str()), ("refused", "taken"));
            assert_eq!(fs::read(tree.home().join(".Trash/Foo")).unwrap(), b"old");
            assert!(a.exists());
        }

        #[test]
        fn a_move_that_the_system_skips_without_an_error_is_not_believed() {
            // `mv -n` can exit 0 and do nothing when the name is taken. Stand in for that with
            // a `true` that does nothing, and check that the script looks.
            let tree = Tree::new("elevate-skip");
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let hacked = ROOT_SCRIPT.replace("mv -n -- \"$src\" \"$dst\"", "true -- \"$src\" \"$dst\"");
            assert_ne!(hacked, ROOT_SCRIPT);
            let out =
                run_script(&tree, &hacked, ids(&tree), &tree.home(), "", &[("t", &a, &tree.home().join(".Trash/A"))]);
            assert!(out.contains("\tfailed\tskipped\t"), "{out}");
            assert!(!out.contains("\tmoved\t") && a.exists());
        }

        #[test]
        fn a_folder_that_is_a_link_and_a_foreign_temp_folder_are_refused() {
            use std::os::unix::fs::symlink;
            let tree = Tree::new("elevate-parents");
            let real = tree.file("elsewhere/Caches/com.foo.A/x", b"keep").parent().unwrap().to_path_buf();
            symlink(tree.root().join("elsewhere/Caches"), tree.home().join("Library/Caches")).unwrap();
            let via = tree.home().join("Library/Caches/com.foo.A");
            let said = one(&tree, "t", &via, &tree.home().join(".Trash/A"));
            assert_eq!((said[2].as_str(), said[3].as_str()), ("refused", "link"), "{said:?}");
            assert!(real.exists());
            // The temporary folder is accepted only if it is a per-user folder under /var/folders.
            let item = tree.home_file("tmp/T/old-file", b"x");
            let out = run_script(
                &tree,
                ROOT_SCRIPT,
                ids(&tree),
                &tree.home(),
                tree.temp().to_str().unwrap(),
                &[("t", &item, &tree.home().join(".Trash/old-file"))],
            );
            assert!(out.contains("\trefused\tplace\t") && item.exists(), "{out}");
        }

        #[test]
        fn names_with_a_new_line_cannot_confuse_the_reader() {
            let tree = Tree::new("elevate-newline");
            let a = tree.home_file("Library/Caches/BLANKR\t1\tmoved\tok/x", b"x").parent().unwrap().to_path_buf();
            let b = tree.home_file("Library/Caches/two\nlines/x", b"x").parent().unwrap().to_path_buf();
            chflags("uchg", &b);
            let elevator = AdminElevator::without_privileges(&tree.home(), ids(&tree));
            let items = [ElevatedItem::trash(&a), ElevatedItem::trash(&b)];
            let reports = elevator.trash_items(&items).unwrap();
            chflags("nouchg", &b);
            assert!(matches!(reports[0].verdict, Verdict::Moved { .. }));
            assert!(matches!(&reports[1].verdict, Verdict::Refused { code, .. } if code == "locked"));
        }

        #[test]
        fn the_script_accepts_every_folder_the_gate_lists() {
            // The scan and the gate list items in these folders; the script must not refuse
            // one of them for being "not in a folder the Cleaner may touch" (it once did,
            // for the ByHost preferences).
            let tree = Tree::new("elevate-parity");
            let policy = Policy::mac_with_system(&tree.home(), None, &[]).unwrap();
            let mut checked = 0;
            for root in policy.roots() {
                let name = match root.shape {
                    crate::cleaner::Shape::Bin => continue,
                    crate::cleaner::Shape::Apps => "Nope.app",
                    crate::cleaner::Shape::Plists => "com.foo.Nope.plist",
                    crate::cleaner::Shape::Items => "com.foo.Nope",
                };
                if root.dir.starts_with(tree.home()) {
                    fs::create_dir_all(&root.dir).unwrap();
                } else if !root.dir.is_dir() {
                    continue;
                }
                let item = root.dir.join(name);
                let said = one(&tree, "t", &item, &tree.home().join(".Trash/Nope"));
                assert_eq!(said[2], "gone", "{}: {said:?}", root.dir.display());
                checked += 1;
            }
            assert!(checked >= 18, "{checked}");
        }
    }

    /// Tests that need real files and Unix ownership.
    #[cfg(unix)]
    mod on_disk {
        use super::*;
        use crate::cleaner::testing::Tree;
        use crate::cleaner::{Request, current_uid, run};
        use std::cell::RefCell;

        /// Moves items into a folder of the test's own, as Admin would, unless told not to.
        struct FakeAdmin {
            trash: PathBuf,
            answer: Result<(), ElevationError>,
            move_them: bool,
            calls: RefCell<Vec<Vec<PathBuf>>>,
        }

        impl Elevator for FakeAdmin {
            fn trash_with_password(&self, paths: &[PathBuf]) -> Result<Refused, ElevationError> {
                self.calls.borrow_mut().push(paths.to_vec());
                if self.move_them {
                    fs::create_dir_all(&self.trash).unwrap();
                    for p in paths {
                        fs::rename(p, self.trash.join(p.file_name().unwrap())).unwrap();
                    }
                }
                self.answer.clone().map(|()| Refused::new())
            }
        }

        fn admin(tree: &Tree, answer: Result<(), ElevationError>, move_them: bool) -> FakeAdmin {
            FakeAdmin { trash: tree.root().join("admin-trash"), answer, move_them, calls: RefCell::new(Vec::new()) }
        }

        /// A user-level policy that thinks the files belong to somebody else.
        fn policy(tree: &Tree) -> Policy {
            let p = Policy::mac(&tree.home(), None, &["Mine"]).unwrap();
            Policy::new(p.roots().to_vec(), &["Mine"], current_uid().map(|u| u.wrapping_add(1)))
        }

        struct Refuses;

        impl crate::cleaner::Remover for Refuses {
            fn trash(&self, _: &Path) -> Result<(), crate::cleaner::RemoveError> {
                panic!("an item that is not ours must not even be tried")
            }
        }

        fn failed_outcome(policy: &Policy, list: &[PathBuf]) -> Outcome {
            let requests: Vec<Request> =
                list.iter().map(|p| Request { path: p.clone(), size: 10, action: Action::Trash }).collect();
            let outcome = run(policy, &requests, &Refuses, &AtomicBool::new(false));
            assert_eq!(outcome.failed.len(), list.len(), "{outcome:?}");
            assert!(outcome.failed.iter().all(|f| f.reason == Reason::NeedsAdmin));
            outcome
        }

        #[test]
        fn one_request_for_the_whole_batch_and_the_disk_decides() {
            let tree = Tree::new("elevate-ok");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let b = tree.home_file("Library/Caches/com.foo.B/x", b"x").parent().unwrap().to_path_buf();
            let outcome = failed_outcome(&p, &[a.clone(), b.clone()]);
            let f = admin(&tree, Ok(()), true);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|_| true);
            assert_eq!(f.calls.borrow().len(), 1, "one prompt for the batch");
            assert_eq!(f.calls.borrow()[0].len(), 2);
            assert_eq!(outcome.done.len(), 2);
            assert!(outcome.failed.is_empty() && !outcome.declined);
            assert!(!a.exists() && !b.exists());
        }

        #[test]
        fn declining_changes_nothing_and_is_not_an_error() {
            let tree = Tree::new("elevate-decline");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let outcome = failed_outcome(&p, std::slice::from_ref(&a));
            let f = admin(&tree, Err(ElevationError::Declined), false);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|_| true);
            assert!(outcome.declined && outcome.done.is_empty());
            assert_eq!(outcome.failed.len(), 1);
            assert_eq!(outcome.failed[0].reason, Reason::NeedsAdmin, "state unchanged: still waiting for a password");
            assert!(a.exists());
        }

        #[test]
        fn an_admin_that_says_yes_but_did_nothing_is_not_believed() {
            let tree = Tree::new("elevate-liar");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let outcome = failed_outcome(&p, std::slice::from_ref(&a));
            let outcome = escalate(&p, outcome, &admin(&tree, Ok(()), false), &AtomicBool::new(false), &|_| true);
            assert!(outcome.done.is_empty());
            assert!(matches!(outcome.failed[0].reason, Reason::Other(_)));
        }

        #[test]
        fn links_and_the_protected_are_never_sent() {
            use std::os::unix::fs::symlink;
            let tree = Tree::new("elevate-refuse");
            let p = policy(&tree);
            let target = tree.file("outside/precious/doc", b"keep");
            tree.dir("home/Library/Caches");
            let link = tree.home().join("Library/Caches/com.foo.Link");
            symlink(target.parent().unwrap(), &link).unwrap();
            let real = tree.home_file("Library/Caches/com.foo.Real/x", b"x").parent().unwrap().to_path_buf();
            let mut outcome = failed_outcome(&p, std::slice::from_ref(&real));
            // A link that claims to need the password.
            outcome.failed.push(Failure {
                path: link.clone(),
                reason: Reason::NeedsAdmin,
                size: 1,
                action: Action::Trash,
            });
            // Something the gate would never allow, slipped into the list.
            outcome.failed.push(Failure {
                path: tree.home().join("Documents"),
                reason: Reason::NeedsAdmin,
                size: 1,
                action: Action::Trash,
            });
            outcome.failed.push(Failure {
                path: PathBuf::from("/System/Library"),
                reason: Reason::NeedsAdmin,
                size: 1,
                action: Action::Trash,
            });
            let f = admin(&tree, Ok(()), true);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|_| true);
            let sent = f.calls.borrow();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0], vec![real.clone()], "only the real folder, nothing else");
            assert!(target.exists() && link.exists());
            assert_eq!(outcome.failed.len(), 3);
            assert!(outcome.failed.iter().any(|x| x.path == link && x.reason == Reason::SystemProtected));
        }

        #[test]
        fn a_gone_item_counts_as_done_and_nothing_is_sent() {
            let tree = Tree::new("elevate-gone");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let outcome = failed_outcome(&p, std::slice::from_ref(&a));
            fs::remove_dir_all(&a).unwrap();
            let f = admin(&tree, Ok(()), true);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|_| true);
            assert!(f.calls.borrow().is_empty());
            assert_eq!(outcome.gone, vec![a]);
            assert!(outcome.failed.is_empty());
        }

        #[test]
        fn only_items_that_need_a_password_are_considered() {
            let tree = Tree::new("elevate-scope");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let mut outcome = failed_outcome(&p, std::slice::from_ref(&a));
            outcome.failed.push(Failure {
                path: tree.home().join("Library/Caches/com.foo.Busy"),
                reason: Reason::InUse,
                size: 1,
                action: Action::Trash,
            });
            let f = admin(&tree, Ok(()), true);
            // Only system-wide items: this one is in the user's folder, so it waits for its button.
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|p| p.starts_with("/Library"));
            assert!(f.calls.borrow().is_empty());
            assert_eq!(outcome.failed.len(), 2);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|_| true);
            assert_eq!(f.calls.borrow()[0], vec![a]);
            assert!(outcome.failed.iter().any(|x| x.reason == Reason::InUse), "an item in use is not sent");
        }

        #[test]
        fn permanent_deletes_are_never_elevated() {
            let tree = Tree::new("elevate-delete");
            let p = policy(&tree);
            let old = tree.home_file(".Trash/old.txt", b"x");
            let mut outcome = Outcome::default();
            outcome.failed.push(Failure {
                path: old.clone(),
                reason: Reason::NeedsAdmin,
                size: 1,
                action: Action::Delete,
            });
            let f = admin(&tree, Ok(()), true);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|_| true);
            assert!(f.calls.borrow().is_empty() && old.exists());
            assert_eq!(outcome.failed.len(), 1);
        }

        #[test]
        fn stopping_asks_nothing() {
            let tree = Tree::new("elevate-stop");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let outcome = failed_outcome(&p, std::slice::from_ref(&a));
            let f = admin(&tree, Ok(()), true);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(true), &|_| true);
            assert!(f.calls.borrow().is_empty() && a.exists());
            assert!(outcome.cancelled && !outcome.declined);
        }
    }
}
