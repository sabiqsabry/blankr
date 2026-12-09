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
//! that SIP or a lock flag guards, that is on another disk, or whose name is protected),
//! `mv -n` it into the user's own `~/.Trash` under a name that is not taken, and `chown` it
//! to the user so the user can empty the Trash later. No `rm`, no `sudo`, no helper tool, no
//! recursive delete (an item on another disk is refused, so `mv` is always one rename).
//! Every path travels as its own argument, quoted by AppleScript's `quoted form of`.
//!
//! Refused alternatives: Finder scripting (needs the Automation permission, an extra hurdle;
//! whether Finder will authenticate for items it did not make is not something an app can
//! rely on), Authorization Services' `AuthorizationExecuteWithPrivileges` (deprecated), and a
//! privileged helper (`SMJobBless`: far too heavy).
//!
//! Before the request every path is checked by [`Policy::authorize_elevated`], and the script
//! checks again as root. Afterwards the disk, not the script's answer, decides what counts as
//! removed.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::access::{Reason, is_app_bundle, is_privacy_protected};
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

/// Moves items to the Trash with the administrator's rights. Faked in tests.
pub trait Elevator {
    fn trash_with_password(&self, paths: &[PathBuf]) -> Result<Refused, ElevationError>;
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

const APPLESCRIPT_ADMIN: &str = "do shell script cmd with administrator privileges with prompt sentence";
const APPLESCRIPT_PLAIN: &str = "do shell script cmd";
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
/// group id, home folder, then pairs of (item, name it gets in the Trash). It prints one line
/// per item: `moved<TAB>path`, `gone<TAB>path` or `refused<TAB>path<TAB>why`, and always
/// exits 0.
pub const ROOT_SCRIPT: &str = r##"PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
uid=$1; gid=$2; home=$3
if [ $# -lt 3 ]; then printf 'refused\t\tNothing was asked for.\n'; exit 0; fi
shift 3
stop() { printf 'refused\t\t%s\n' "$1"; exit 0; }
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
while [ $# -ge 2 ]; do
  src=$1; dst=$2; shift 2
  refuse() { printf 'refused\t%s\t%s\n' "$src" "$1"; }
  case $src in /?*) ;; *) refuse "It is not a full path."; continue ;; esac
  case "$src/" in */../*|*/./*|*//*) refuse "It goes through .. or . in its path."; continue ;; esac
  name=${src##*/}
  parent=${src%/*}
  case $name in ''|.*) refuse "Its name is not one that may be removed."; continue ;; esac
  lname=$(printf '%s' "$name" | tr 'A-Z' 'a-z')
  case $lname in
    *com.apple.*|documents|desktop|downloads|movies|music|pictures|public|library|applications|keychains|mail|messages|photos|addressbook|safari|caches|logs|preferences|application\ support|containers|group\ containers)
      refuse "It is a system item or a place where you keep things."; continue ;;
  esac
  case $parent in
    /Applications|"$home/Applications")
      case $name in *.app) ;; *) refuse "Only apps may be removed from there."; continue ;; esac ;;
    "$home/Library/Preferences"|"$home/Library/LaunchAgents"|/Library/Preferences|/Library/LaunchAgents|/Library/LaunchDaemons)
      case $name in *.plist) ;; *) refuse "Only property lists may be removed from there."; continue ;; esac ;;
    "$home/Library/Application Support"|"$home/Library/Caches"|"$home/Library/Logs"|"$home/Library/Logs/DiagnosticReports"|"$home/Library/Logs/CrashReporter"|"$home/Library/Saved Application State"|"$home/Library/Containers"|"$home/Library/Group Containers"|"$home/Library/HTTPStorages"|"$home/Library/WebKit"|"$home/Library/Cookies"|"$home/Library/Application Scripts"|/Library/Application\ Support|/Library/Caches|/Library/Logs|/Library/PrivilegedHelperTools) ;;
    *) refuse "It is not in a folder the Cleaner may touch."; continue ;;
  esac
  [ -d "$parent" ] && [ "$(cd "$parent" 2>/dev/null && pwd -P)" = "$parent" ] || { refuse "A link stands in place of its folder."; continue; }
  if [ ! -e "$src" ] && [ ! -L "$src" ]; then printf 'gone\t%s\n' "$src"; continue; fi
  [ ! -L "$src" ] || { refuse "It is a link, so it is left alone."; continue; }
  flags=$(stat -f %f "$src")
  [ $((flags & 655362)) -eq 0 ] || { refuse "macOS protects it with a lock."; continue; }
  [ "$(stat -f %d "$src")" = "$tdev" ] || { refuse "It is on another disk than the Trash."; continue; }
  [ "${dst%/*}" = "$trash" ] || { refuse "Its place in the Trash is not valid."; continue; }
  dname=${dst##*/}
  case $dname in ''|.*) refuse "Its name in the Trash is not valid."; continue ;; esac
  if [ -e "$dst" ] || [ -L "$dst" ]; then refuse "Its name in the Trash is taken."; continue; fi
  if err=$(mv -n -- "$src" "$dst" 2>&1); then
    chown -R -P -h "$uid:$gid" "$dst" 2>/dev/null
    printf 'moved\t%s\n' "$src"
  else
    refuse "$(printf '%s' "$err" | tr '\n' ' ')"
  fi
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
}

/// The arguments for `/usr/bin/osascript`: the fixed AppleScript (`-e` per line), `--`, then
/// the dialog's sentence, the fixed shell script, the user, group and home folder and each
/// item with its name in the Trash. Refuses anything that is not a plain, full path.
pub fn plan(
    paths: &[PathBuf],
    home: &Path,
    ids: (u32, u32),
    prompt: &str,
    administrator: bool,
) -> Result<Plan, String> {
    if paths.is_empty() {
        return Err("There is nothing to remove.".to_owned());
    }
    if paths.len() > MAX_BATCH {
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
    if prompt.contains('\0') {
        return Err("The sentence for the dialog is not valid.".to_owned());
    }
    let trash = home.join(".Trash");
    let mut used: HashSet<PathBuf> = HashSet::new();
    let mut moves: Vec<Move> = Vec::new();
    for path in paths {
        plain(path)?;
        if moves.iter().any(|m| &m.from == path) {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).ok_or("A path has no name.")?;
        let to = trash_name(&trash, name, &|p| used.contains(p) || fs::symlink_metadata(p).is_ok());
        used.insert(to.clone());
        moves.push(Move { from: path.clone(), to });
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
    for m in &moves {
        arguments.push(m.from.as_os_str().to_owned());
        arguments.push(m.to.as_os_str().to_owned());
    }
    Ok(Plan { arguments, moves })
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

/// What the script printed: the refusals, as plain sentences.
pub fn parse_report(stdout: &str, moves: &[Move]) -> Refused {
    let mut refused = Vec::new();
    for line in stdout.lines() {
        let Some(rest) = line.strip_prefix("refused\t") else { continue };
        let found = moves.iter().find_map(|m| {
            let path = m.from.to_str()?;
            rest.strip_prefix(path).and_then(|r| r.strip_prefix('\t')).map(|why| (m.from.clone(), why.to_owned()))
        });
        match found {
            Some(entry) => refused.push(entry),
            // A refusal of the whole request names no item.
            None if rest.starts_with('\t') => {
                let why = rest.trim_start_matches('\t').to_owned();
                refused.extend(moves.iter().map(|m| (m.from.clone(), why.clone())));
            }
            None => {}
        }
    }
    refused
}

/// The real thing: the system's authorisation dialog through `osascript`.
#[cfg(target_os = "macos")]
pub struct AdminElevator {
    home: PathBuf,
    ids: (u32, u32),
    prompt: String,
    administrator: bool,
}

#[cfg(target_os = "macos")]
impl AdminElevator {
    /// `prompt` is the sentence the system's dialog shows, such as "blankr. wants to move
    /// items to the Trash." (no names of items).
    pub fn new(home: &Path, ids: (u32, u32), prompt: &str) -> AdminElevator {
        AdminElevator { home: home.to_path_buf(), ids, prompt: prompt.to_owned(), administrator: true }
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
        let plan =
            plan(paths, &self.home, self.ids, &self.prompt, self.administrator).map_err(ElevationError::Failed)?;
        let output = std::process::Command::new("/usr/bin/osascript")
            .args(&plan.arguments)
            // So that names with accents are read as they are written.
            .env("LC_ALL", "en_US.UTF-8")
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| ElevationError::Failed(e.to_string()))?;
        if output.status.success() {
            Ok(parse_report(&String::from_utf8_lossy(&output.stdout), &plan.moves))
        } else {
            Err(parse_failure(&String::from_utf8_lossy(&output.stderr)))
        }
    }
}

fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// The reason for an item the elevated step left in place.
fn after_elevation(policy: &Policy, path: &Path, why: Option<&str>) -> Reason {
    let Some(why) = why else { return Reason::Other("It could not be removed, even with your password.".to_owned()) };
    if why.to_lowercase().contains("not permitted") {
        return if is_privacy_protected(path, policy.home()) || is_app_bundle(path, policy.home()) {
            Reason::Privacy
        } else {
            Reason::Other("macOS would not allow it even with your password. It may be protected.".to_owned())
        };
    }
    let why = why.trim();
    if why.is_empty() || why.starts_with("mv:") {
        Reason::Other("It could not be moved, even with your password.".to_owned())
    } else {
        Reason::Other(why.to_owned())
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
    let mut approved: Vec<Failure> = Vec::new();
    for mut failure in candidates {
        match policy.authorize_elevated(&failure.path) {
            Ok(()) => approved.push(failure),
            Err(super::safety::Refusal::Gone) => outcome.gone.push(failure.path),
            Err(refusal) => {
                failure.reason = reason_for(refusal);
                outcome.failed.push(failure);
            }
        }
    }
    let (batch, extra) =
        if approved.len() > MAX_BATCH { approved.split_at(MAX_BATCH) } else { (&approved[..], &[][..]) };
    outcome.failed.extend(extra.iter().cloned());
    if batch.is_empty() {
        return outcome;
    }
    let paths: Vec<PathBuf> = batch.iter().map(|f| f.path.clone()).collect();
    let result = if cancel.load(Ordering::Relaxed) {
        outcome.cancelled = true;
        Err(ElevationError::Declined)
    } else {
        elevator.trash_with_password(&paths)
    };
    if result == Err(ElevationError::Declined) && !outcome.cancelled {
        outcome.declined = true;
    }
    let refused: Refused = result.clone().unwrap_or_default();
    for failure in batch {
        if !present(&failure.path) {
            outcome.done.push(Done { path: failure.path.clone(), size: failure.size, action: Action::Trash });
            continue;
        }
        let reason = match &result {
            Ok(_) => {
                let why = refused.iter().find(|(p, _)| *p == failure.path).map(|(_, w)| w.as_str());
                after_elevation(policy, &failure.path, why)
            }
            Err(ElevationError::Declined) => Reason::NeedsAdmin,
            Err(ElevationError::Failed(message)) => Reason::Other(message.clone()),
        };
        outcome.failed.push(Failure { reason, ..failure.clone() });
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(&t[at + 3..at + 6], ["501", "20", "/Users/nobody-here"]);
        let rest = &t[at + 6..];
        assert_eq!(rest.len(), HOSTILE.len() * 2);
        for (i, name) in HOSTILE.iter().enumerate() {
            assert_eq!(rest[2 * i], *name, "each path is its own argument, untouched");
            let to = &rest[2 * i + 1];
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

    #[test]
    fn the_scripts_report_is_read_back_per_item() {
        let moves = vec![
            Move { from: PathBuf::from("/Library/Caches/a"), to: PathBuf::from("/h/.Trash/a") },
            Move { from: PathBuf::from("/Library/Caches/b\tc"), to: PathBuf::from("/h/.Trash/b\tc") },
        ];
        let out = "moved\t/Library/Caches/a\nrefused\t/Library/Caches/b\tc\tIt is a link.\n";
        assert_eq!(
            parse_report(out, &moves),
            vec![(PathBuf::from("/Library/Caches/b\tc"), "It is a link.".to_owned())]
        );
        let whole = parse_report("refused\t\tThe home folder is not a real folder.\n", &moves);
        assert_eq!(whole.len(), 2);
        assert!(parse_report("moved\t/Library/Caches/a\n", &moves).is_empty());
    }

    #[test]
    fn a_refusal_after_the_password_is_explained_in_plain_words() {
        let policy = Policy::mac(Path::new("/Users/t"), None, &[]).unwrap();
        let apps = Path::new("/Applications/Foo.app");
        assert_eq!(after_elevation(&policy, apps, Some("mv: rename: Operation not permitted")), Reason::Privacy);
        assert!(matches!(
            after_elevation(&policy, Path::new("/Library/Caches/x"), Some("mv: Operation not permitted")),
            Reason::Other(m) if m.contains("even with your password")
        ));
        assert!(matches!(after_elevation(&policy, apps, None), Reason::Other(_)));
        assert_eq!(
            after_elevation(&policy, apps, Some("It is a link, so it is left alone.")),
            Reason::Other("It is a link, so it is left alone.".to_owned())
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
            let mut command = Command::new("/bin/sh");
            command.arg("-c").arg(ROOT_SCRIPT).arg("sh").arg(ids.0.to_string()).arg(ids.1.to_string()).arg(home);
            for (from, to) in pairs {
                command.arg(from).arg(to);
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
            let refused = out.lines().filter(|l| l.starts_with("refused\t")).count();
            let _ = Command::new("/usr/bin/chflags").arg("nouchg").arg(&locked).status();
            assert_eq!(refused, pairs.len(), "{out}");
            assert!(!out.contains("moved\t"), "{out}");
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
            assert!(out.contains("refused") && !out.contains("moved"), "{out}");
            let out = run_shell(&tree, (uid, gid), &tree.root().join("home/../home"), &[(&a, &dst)]);
            assert!(out.contains("refused") && !out.contains("moved"), "{out}");
            let out = run_shell(&tree, (uid, gid), Path::new("home"), &[(&a, &dst)]);
            assert!(out.contains("refused") && !out.contains("moved"), "{out}");
            let out = run_shell(&tree, (uid, gid), &home, &[(&a, &dst)]);
            assert!(out.contains("moved\t") && !a.exists(), "{out}");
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
            let mut outcome = failed_outcome(&p, &[link.clone(), real.clone()]);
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
            assert!(outcome.failed.iter().any(|x| x.path == link && matches!(x.reason, Reason::Kept(_))));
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
