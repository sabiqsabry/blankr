//! Removing what needs administrator rights, on Windows: the parts with no Windows code in
//! them.
//!
//! How it works: the panel writes the items it wants removed into a request file, then starts
//! **its own program again** with the `runas` verb. Windows itself shows the UAC prompt (and
//! whatever sign-in it offers: Windows Hello, PIN, password, the secure desktop), so this
//! program never sees or keeps a credential. The second copy is short-lived and has no window,
//! tray icon, hotkeys or settings. It reads the request, **checks every path again** with the
//! same gate as an ordinary cleanup ([`Policy::windows`] and [`Policy::authorize_elevated`]),
//! moves what passes to the Recycle Bin, writes an answer file and exits.
//!
//! Why this is safe:
//! - The request and the answer live in a folder only the user, the administrators and the
//!   system can write to (the panel makes it), named after a fresh random token, and both
//!   are deleted afterwards. Even so, nothing in the request is trusted: the second copy
//!   accepts only direct children of the allow-listed folders of a user profile, never links,
//!   never anything the policy protects, and never a permanent delete. A tampered request can
//!   therefore only ever remove the kinds of items the Cleaner lists anyway.
//! - The answer is advisory. The panel looks at the disk to see what is gone.
//! - Cancelling the prompt changes nothing and is not retried.
//! - What Windows forbids even to an administrator (system-owned items) is reported as
//!   protected, never worked around.
//!
//! Format: text, one record per line, fields separated by a tab. Every field is escaped
//! (`%` and control characters become `%XX`), so a name with a newline or a tab in it can
//! neither start a new record nor change one.

use std::fs;
use std::path::{Path, PathBuf};

use super::access::Reason;
use super::remove::{Done, Failure, Outcome, Request, reason_for};
use super::safety::{Action, Policy, Refusal};

/// The command-line flag that makes the program do this job and nothing else.
pub const FLAG: &str = "--elevated-remove";
pub const REQUEST_FILE: &str = "request.txt";
pub const RESULT_FILE: &str = "result.txt";
/// Most items in one request (one prompt).
pub const MAX_ITEMS: usize = 400;
/// Files bigger than this are not read.
pub const MAX_FILE_BYTES: u64 = 2 << 20;

const REQUEST_HEADER: &str = "blankr-elevated-request 1";
const RESULT_HEADER: &str = "blankr-elevated-result 1";

/// A fresh token (32 lowercase hexadecimal digits) that names one run. It makes the run's
/// folder unguessable and ties an answer to its request. It is not a secret on its own: the
/// protection is the folder's access list and the second look at every path.
pub fn new_nonce() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let clock = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or_default();
    let mut text = String::with_capacity(32);
    for round in 0..2u64 {
        // `RandomState` is seeded by the system's random number generator.
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(round);
        hasher.write_u64(clock);
        hasher.write_u32(std::process::id());
        text.push_str(&format!("{:016x}", hasher.finish()));
    }
    text
}

pub fn valid_nonce(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// Escaping

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '%' || ch.is_control() {
            let mut buffer = [0u8; 4];
            for byte in ch.encode_utf8(&mut buffer).bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn unescape(text: &str) -> Result<String, String> {
    if text.chars().any(char::is_control) {
        return Err("The file holds a stray control character.".to_owned());
    }
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = text.get(at + 1..at + 3).ok_or("The file has a cut-off escape.")?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("The file has a bad escape.".to_owned());
            }
            out.push(u8::from_str_radix(hex, 16).map_err(|_| "The file has a bad escape.")?);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "The file has text that is not valid.".to_owned())
}

fn path_text(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| "A name can't be read as text.".to_owned())
}

/// The lines of a file that starts with `header` and ends with `end`, in between.
fn body<'a>(text: &'a str, header: &str) -> Result<Vec<&'a str>, String> {
    let text = text.strip_suffix('\n').ok_or("The file is not complete.")?;
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.first() != Some(&header) {
        return Err("The file is not one of ours.".to_owned());
    }
    if lines.last() != Some(&"end") {
        return Err("The file is not complete.".to_owned());
    }
    lines.remove(0);
    lines.pop();
    Ok(lines)
}

fn fields(line: &str) -> Vec<&str> {
    line.split('\t').collect()
}

// The request

/// The folders the second copy builds its allow-list from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roots {
    /// `%APPDATA%`.
    pub roaming: PathBuf,
    /// `%LOCALAPPDATA%`.
    pub local: PathBuf,
    /// The user's temporary folder.
    pub temp: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub nonce: String,
    pub roots: Roots,
    pub items: Vec<Request>,
}

/// The text of the request file. Refuses anything the second copy would not do anyway.
pub fn encode_request(job: &Job) -> Result<String, String> {
    if !valid_nonce(&job.nonce) {
        return Err("The request has no valid token.".to_owned());
    }
    if job.items.is_empty() {
        return Err("There is nothing to remove.".to_owned());
    }
    if job.items.len() > MAX_ITEMS {
        return Err("Too many items for one request.".to_owned());
    }
    let mut text = format!("{REQUEST_HEADER}\nnonce\t{}\n", job.nonce);
    text.push_str(&format!("roaming\t{}\n", escape(path_text(&job.roots.roaming)?)));
    text.push_str(&format!("local\t{}\n", escape(path_text(&job.roots.local)?)));
    if let Some(temp) = &job.roots.temp {
        text.push_str(&format!("temp\t{}\n", escape(path_text(temp)?)));
    }
    for item in &job.items {
        if item.action != Action::Trash {
            return Err("Only moving to the Recycle Bin is done with administrator rights.".to_owned());
        }
        text.push_str(&format!("item\t{}\t{}\n", item.size, escape(path_text(&item.path)?)));
    }
    text.push_str("end\n");
    Ok(text)
}

/// Reads a request file. Strict: anything unexpected is an error.
pub fn decode_request(text: &str) -> Result<Job, String> {
    let (mut nonce, mut roaming, mut local, mut temp) = (None, None, None, None);
    let mut items: Vec<Request> = Vec::new();
    for line in body(text, REQUEST_HEADER)? {
        let parts = fields(line);
        let once = |slot: &mut Option<PathBuf>, value: &str| -> Result<(), String> {
            if slot.is_some() {
                return Err("The request names a folder twice.".to_owned());
            }
            *slot = Some(PathBuf::from(unescape(value)?));
            Ok(())
        };
        match parts.as_slice() {
            ["nonce", value] => {
                if nonce.replace((*value).to_owned()).is_some() {
                    return Err("The request has two tokens.".to_owned());
                }
            }
            ["roaming", value] => once(&mut roaming, value)?,
            ["local", value] => once(&mut local, value)?,
            ["temp", value] => once(&mut temp, value)?,
            ["item", size, path] => {
                if items.len() >= MAX_ITEMS {
                    return Err("Too many items for one request.".to_owned());
                }
                let size = size.parse::<u64>().map_err(|_| "An item has no valid size.")?;
                items.push(Request { path: PathBuf::from(unescape(path)?), size, action: Action::Trash });
            }
            _ => return Err("The request has a line that is not understood.".to_owned()),
        }
    }
    let nonce = nonce.filter(|n| valid_nonce(n)).ok_or("The request has no valid token.")?;
    let (Some(roaming), Some(local)) = (roaming, local) else {
        return Err("The request does not say where the user's folders are.".to_owned());
    };
    Ok(Job { nonce, roots: Roots { roaming, local, temp }, items })
}

// The command line

/// The arguments for the second copy: the flag, the run's folder in quotes, the token.
pub fn arguments(dir: &Path, nonce: &str) -> Result<String, String> {
    let text = path_text(dir)?;
    if !valid_nonce(nonce) {
        return Err("The token is not valid.".to_owned());
    }
    if text.is_empty()
        || text.contains(['"', '\0'])
        || text.ends_with(['\\', '/'])
        || text.chars().any(char::is_control)
    {
        return Err("The run's folder can't be passed safely.".to_owned());
    }
    if last_part(text) != nonce {
        return Err("The run's folder is not named after the token.".to_owned());
    }
    Ok(format!("{FLAG} \"{text}\" {nonce}"))
}

fn last_part(text: &str) -> &str {
    text.rsplit(['/', '\\']).next().unwrap_or("")
}

/// `None` when the flag is absent (an ordinary start). Otherwise the run's folder and token,
/// or what is wrong with them: a start with the flag never becomes an ordinary start.
/// `args` are the arguments after the program's own name.
pub fn parse_arguments(args: &[String]) -> Option<Result<(PathBuf, String), String>> {
    if !args.iter().any(|a| a == FLAG) {
        return None;
    }
    let [flag, dir, nonce] = args else {
        return Some(Err("The administrator step was started with the wrong arguments.".to_owned()));
    };
    if flag != FLAG || !valid_nonce(nonce) || dir.is_empty() || last_part(dir) != nonce {
        return Some(Err("The administrator step was started with the wrong arguments.".to_owned()));
    }
    Some(Ok((PathBuf::from(dir), nonce.clone())))
}

// Checking the request

/// The folders of the account that is running the second copy. When the user is an
/// administrator these equal the request's; when a standard user typed an administrator's
/// credentials they are that administrator's, and the request is accepted only if its folders
/// are those of a profile under `Users`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Own<'a> {
    pub roaming: Option<&'a Path>,
    pub local: Option<&'a Path>,
    pub temp: Option<&'a Path>,
}

fn parts(path: &Path) -> Vec<String> {
    path.to_string_lossy().split(['/', '\\']).filter(|p| !p.is_empty()).map(str::to_owned).collect()
}

fn normal(path: &Path) -> String {
    parts(path).join("\\").to_lowercase()
}

fn is_drive(part: &str) -> bool {
    let bytes = part.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// The parts of `X:\Users\<name>` when `path` is `X:\Users\<name>\<tail>`.
fn profile_of(path: &Path, tail: &[&str]) -> Option<Vec<String>> {
    let found = parts(path);
    if found.len() != tail.len() + 3 || !is_drive(&found[0]) || !found[1].eq_ignore_ascii_case("users") {
        return None;
    }
    // A full stop is fine in a profile name ("a.b"), "." and ".." and stream or wildcard
    // characters are not.
    let name = &found[2];
    if name == "." || name == ".." || name.contains([':', '?', '*', '<', '>', '"', '|']) {
        return None;
    }
    if !found[3..].iter().zip(tail).all(|(a, b)| a.eq_ignore_ascii_case(b)) {
        return None;
    }
    Some(found[..3].iter().map(|p| p.to_lowercase()).collect())
}

/// Whether the account running the second copy is the one that asked (its own folders are the
/// request's). If not, an administrator's credentials were typed, and what is moved to a
/// Recycle Bin lands in that administrator's bin.
pub fn same_account(roots: &Roots, own: &Own) -> bool {
    own.local.is_some_and(|local| normal(local) == normal(&roots.local))
}

/// Checks that the request's folders are a user's own: the ones this account has, or those
/// of a profile under `Users`, and the same profile for AppData's two halves.
pub fn check_roots(roots: &Roots, own: &Own) -> Result<(), String> {
    let same = |a: &Path, b: Option<&Path>| b.is_some_and(|b| normal(a) == normal(b));
    let roaming = profile_of(&roots.roaming, &["AppData", "Roaming"]);
    let local = profile_of(&roots.local, &["AppData", "Local"]);
    let roaming_ok = roaming.is_some() || same(&roots.roaming, own.roaming);
    let local_ok = local.is_some() || same(&roots.local, own.local);
    if !roaming_ok || !local_ok {
        return Err("The folders in the request are not those of a user profile.".to_owned());
    }
    if let (Some(a), Some(b)) = (&roaming, &local)
        && a != b
    {
        return Err("The request mixes two user profiles.".to_owned());
    }
    if let Some(temp) = &roots.temp
        && !same(temp, own.temp)
        && profile_of(temp, &["AppData", "Local", "Temp"]).is_none()
    {
        return Err("The temporary folder in the request is not a user's.".to_owned());
    }
    Ok(())
}

/// What the second copy found when it looked at the request again.
pub struct Vetted {
    pub policy: Policy,
    /// May be moved to the Recycle Bin: each passed the elevated gate just now.
    pub approved: Vec<Request>,
    /// Refused, with the reason.
    pub failed: Vec<Failure>,
    /// Already gone.
    pub gone: Vec<PathBuf>,
}

/// Looks at every item again, as the second copy does before it touches anything. `names`
/// are this program's own data names, which are never removed.
pub fn vet(job: &Job, own: &Own, names: &[&str]) -> Result<Vetted, String> {
    check_roots(&job.roots, own)?;
    let policy = Policy::windows(&job.roots.roaming, &job.roots.local, job.roots.temp.as_deref(), names)
        .ok_or("The folders in the request can't be used.")?;
    let mut vetted = Vetted { policy, approved: Vec::new(), failed: Vec::new(), gone: Vec::new() };
    let mut seen: Vec<String> = Vec::new();
    for item in job.items.iter().take(MAX_ITEMS) {
        let key = normal(&item.path);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let refuse = |reason: Reason| Failure { path: item.path.clone(), reason, size: item.size, action: item.action };
        if item.action != Action::Trash {
            vetted
                .failed
                .push(refuse(Reason::Kept("Permanent deletion is never done with administrator rights.".to_owned())));
            continue;
        }
        match vetted.policy.authorize_elevated(&item.path) {
            Ok(()) => vetted.approved.push(item.clone()),
            Err(Refusal::Gone) => vetted.gone.push(item.path.clone()),
            Err(refusal) => vetted.failed.push(refuse(reason_for(refusal))),
        }
    }
    Ok(vetted)
}

// The answer

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    pub done: Vec<Done>,
    pub gone: Vec<PathBuf>,
    pub failed: Vec<Failure>,
    /// The administrator who approved is another account than the user's, so what was moved
    /// to a Recycle Bin is in that account's bin.
    pub other_account: bool,
}

/// What the second copy tells the panel: its removals and its refusals. An item that even
/// an administrator may not remove is called protected, not "needs administrator rights".
pub fn answer(vetted: Vetted, outcome: Outcome, other_account: bool) -> Answer {
    let mut gone = vetted.gone;
    gone.extend(outcome.gone);
    let mut failed = vetted.failed;
    failed.extend(outcome.failed);
    for failure in &mut failed {
        if failure.reason == Reason::NeedsAdmin {
            failure.reason = Reason::SystemProtected;
        }
    }
    Answer { done: outcome.done, gone, failed, other_account }
}

pub fn encode_answer(nonce: &str, answer: &Answer) -> String {
    let mut text = format!("{RESULT_HEADER}\nnonce\t{nonce}\n");
    text.push_str(&format!("account\t{}\n", if answer.other_account { "other" } else { "same" }));
    for done in &answer.done {
        text.push_str(&format!("done\t{}\t{}\n", done.size, escape(&done.path.to_string_lossy())));
    }
    for path in &answer.gone {
        text.push_str(&format!("gone\t{}\n", escape(&path.to_string_lossy())));
    }
    for failure in &answer.failed {
        let message = match &failure.reason {
            Reason::Kept(m) | Reason::Other(m) => m.as_str(),
            _ => "",
        };
        text.push_str(&format!(
            "failed\t{}\t{}\t{}\t{}\n",
            failure.reason.key(),
            failure.size,
            escape(message),
            escape(&failure.path.to_string_lossy())
        ));
    }
    text.push_str("end\n");
    text
}

/// Reads an answer file, if it belongs to the request with this token.
pub fn decode_answer(text: &str, nonce: &str) -> Result<Answer, String> {
    let mut answer = Answer::default();
    let mut seen_nonce = false;
    for line in body(text, RESULT_HEADER)? {
        match fields(line).as_slice() {
            ["nonce", value] => {
                if *value != nonce {
                    return Err("The answer belongs to another request.".to_owned());
                }
                seen_nonce = true;
            }
            ["account", value] => answer.other_account = *value == "other",
            ["done", size, path] => answer.done.push(Done {
                path: PathBuf::from(unescape(path)?),
                size: size.parse().map_err(|_| "An answer has no valid size.")?,
                action: Action::Trash,
            }),
            ["gone", path] => answer.gone.push(PathBuf::from(unescape(path)?)),
            ["failed", key, size, message, path] => {
                let message = unescape(message)?;
                let reason = match *key {
                    "kept" => Reason::Kept(if message.is_empty() { "It was kept.".to_owned() } else { message }),
                    "other" => Reason::Other(message),
                    other => Reason::from_key(other).ok_or("An answer has a reason that is not understood.")?,
                };
                answer.failed.push(Failure {
                    path: PathBuf::from(unescape(path)?),
                    reason,
                    size: size.parse().map_err(|_| "An answer has no valid size.")?,
                    action: Action::Trash,
                });
            }
            _ => return Err("The answer has a line that is not understood.".to_owned()),
        }
    }
    if !seen_nonce {
        return Err("The answer has no token.".to_owned());
    }
    Ok(answer)
}

// Back in the panel

/// How the second copy ended, as far as the panel can tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// It started and ended.
    Finished,
    /// The user closed the prompt (Windows error 1223). Nothing changed.
    Declined,
    /// Windows would not start it (no administrator, or a rule forbids it).
    Unavailable(String),
}

/// Splits off the items that failed for want of administrator rights and may be tried this
/// way (only moves to the Recycle Bin). The rest stay as they are.
pub fn needing_admin(failed: Vec<Failure>) -> (Vec<Failure>, Vec<Failure>) {
    failed.into_iter().partition(|f| f.reason == Reason::NeedsAdmin && f.action == Action::Trash)
}

fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Puts what the administrator step did into `outcome`. The disk decides what counts as
/// removed: an item that is no longer there is done, whatever the answer says. An item that
/// is still there keeps its reason, or takes the one the answer gave.
pub fn merge(mut outcome: Outcome, asked: Vec<Failure>, launch: &Launch, answer: Option<&Answer>) -> Outcome {
    if *launch == Launch::Declined && !asked.is_empty() {
        outcome.declined = true;
    }
    for failure in asked {
        if !present(&failure.path) {
            outcome.done.push(Done { path: failure.path, size: failure.size, action: Action::Trash });
            continue;
        }
        let reason = match launch {
            Launch::Declined => failure.reason.clone(),
            Launch::Unavailable(message) => Reason::Other(message.clone()),
            Launch::Finished => answer
                .and_then(|a| a.failed.iter().find(|f| f.path == failure.path))
                .map(|f| f.reason.clone())
                .unwrap_or_else(|| Reason::Other("It is still there, and Windows did not say why.".to_owned())),
        };
        outcome.failed.push(Failure { reason, ..failure });
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONCE: &str = "0123456789abcdef0123456789abcdef";

    fn job(paths: &[&str]) -> Job {
        Job {
            nonce: NONCE.to_owned(),
            roots: Roots {
                roaming: PathBuf::from(r"C:\Users\bob\AppData\Roaming"),
                local: PathBuf::from(r"C:\Users\bob\AppData\Local"),
                temp: Some(PathBuf::from(r"C:\Users\bob\AppData\Local\Temp")),
            },
            items: paths
                .iter()
                .enumerate()
                .map(|(i, p)| Request { path: PathBuf::from(p), size: 10 + i as u64, action: Action::Trash })
                .collect(),
        }
    }

    #[test]
    fn nonces_are_fresh_and_well_formed() {
        let (a, b) = (new_nonce(), new_nonce());
        assert!(valid_nonce(&a) && valid_nonce(&b));
        assert_ne!(a, b);
        let bad = ["".to_owned(), "abc".to_owned(), "g".repeat(32), "A".repeat(32), "a".repeat(33), ".".repeat(32)];
        for text in &bad {
            assert!(!valid_nonce(text), "{text:?}");
        }
    }

    #[test]
    fn a_request_survives_hostile_names() {
        let nasty = [
            r"C:\Users\bob\AppData\Local\with space",
            "C:\\Users\\bob\\AppData\\Local\\two\nlines",
            "C:\\Users\\bob\\AppData\\Local\\tab\there",
            "C:\\Users\\bob\\AppData\\Local\\carriage\rreturn",
            "C:\\Users\\bob\\AppData\\Local\\100% real %41 %",
            "C:\\Users\\bob\\AppData\\Local\\caf\u{e9} \u{65e5}\u{672c} \u{1f600}",
            "C:\\Users\\bob\\AppData\\Local\\end\nend\n",
            "C:\\Users\\bob\\AppData\\Local\\item\t1\tC:\\Windows",
            "C:\\Users\\bob\\AppData\\Local\\\u{2028}\u{85}",
        ];
        let sent = job(&nasty);
        let text = encode_request(&sent).unwrap();
        // Every record is one line: nothing a name holds starts another.
        assert_eq!(text.lines().count(), nasty.len() + 6);
        assert!(text.ends_with("end\n"));
        let back = decode_request(&text).unwrap();
        assert_eq!(back, sent);
        assert_eq!(back.items.len(), nasty.len());
    }

    #[test]
    fn a_request_is_read_strictly() {
        let good = encode_request(&job(&[r"C:\Users\bob\AppData\Local\Foo"])).unwrap();
        assert!(decode_request(&good).is_ok());
        let cut = good.trim_end_matches("end\n").to_owned();
        for bad in [
            String::new(),
            "hello\n".to_owned(),
            cut,
            good.replace("end\n", ""),
            good.replace(REQUEST_HEADER, "blankr-elevated-request 2"),
            good.replace("item\t", "items\t"),
            good.replace(&format!("nonce\t{NONCE}"), "nonce\tshort"),
            good.replace("\nlocal\t", "\nroaming\t"),
            good.replace("\nitem\t", "\n\nitem\t"),
            good.replace("end\n", "end"),
            good.replace("\t10\t", "\t-10\t"),
            good.replace("Foo", "F%zz"),
            good.replace("Foo", "F%4"),
            good.replace("Foo", "F%C3%28"),
            good.replace("Foo", "F\u{7}oo"),
            good.replace("end\n", "item\t1\tX\nend\n").replace("local\t", "locale\t"),
        ] {
            assert!(decode_request(&bad).is_err(), "{bad:?}");
        }
        // No folders, no request.
        assert!(decode_request(&good.replace("roaming\t", "roam\t")).is_err());
    }

    #[test]
    fn a_request_is_refused_when_made_wrongly() {
        assert!(encode_request(&job(&[])).is_err());
        let mut bad = job(&[r"C:\Users\bob\AppData\Local\Foo"]);
        bad.nonce = "nope".to_owned();
        assert!(encode_request(&bad).is_err());
        let mut permanent = job(&[r"C:\Users\bob\AppData\Local\Foo"]);
        permanent.items[0].action = Action::Delete;
        assert!(encode_request(&permanent).is_err(), "permanent deletion is never asked for");
        let many: Vec<String> = (0..=MAX_ITEMS).map(|i| format!(r"C:\Users\bob\AppData\Local\x{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(encode_request(&job(&many)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn names_that_are_not_text_are_not_sent() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let mut odd = job(&[]);
        odd.items.push(Request {
            path: PathBuf::from(OsString::from_vec(b"/x/\xff".to_vec())),
            size: 1,
            action: Action::Trash,
        });
        assert!(encode_request(&odd).is_err());
    }

    #[test]
    fn the_command_line_is_fixed() {
        let dir = format!(r"C:\Users\bob\AppData\Roaming\Blankr\elevated\{NONCE}");
        let text = arguments(Path::new(&dir), NONCE).unwrap();
        assert_eq!(text, format!("--elevated-remove \"{dir}\" {NONCE}"));
        for bad in [
            format!("C:\\x\\{NONCE}\\"),
            format!("C:\\x\"y\\{NONCE}"),
            "C:\\x\\other".to_owned(),
            String::new(),
            format!("C:\\x\n\\{NONCE}"),
        ] {
            assert!(arguments(Path::new(&bad), NONCE).is_err(), "{bad:?}");
        }
        assert!(arguments(Path::new(&dir), "short").is_err());
    }

    #[test]
    fn the_flag_is_never_an_ordinary_start() {
        let args = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let dir = format!(r"C:\data\elevated\{NONCE}");
        assert!(parse_arguments(&args(&[])).is_none());
        assert!(parse_arguments(&args(&["--show", "Cleaner"])).is_none());
        assert!(parse_arguments(&args(&["--login"])).is_none());
        let (path, nonce) = parse_arguments(&args(&[FLAG, &dir, NONCE])).unwrap().unwrap();
        assert_eq!((path, nonce.as_str()), (PathBuf::from(&dir), NONCE));
        for bad in [
            args(&[FLAG]),
            args(&[FLAG, &dir]),
            args(&[FLAG, &dir, "nonce"]),
            args(&[FLAG, r"C:\data\elevated\other", NONCE]),
            args(&[FLAG, &dir, NONCE, "--show"]),
            args(&["--show", FLAG, &dir, NONCE]),
            args(&[FLAG, "", NONCE]),
        ] {
            assert!(matches!(parse_arguments(&bad), Some(Err(_))), "{bad:?}");
        }
    }

    #[test]
    fn only_a_users_own_folders_are_accepted() {
        let roots = |roaming: &str, local: &str, temp: Option<&str>| Roots {
            roaming: PathBuf::from(roaming),
            local: PathBuf::from(local),
            temp: temp.map(PathBuf::from),
        };
        let none = Own::default();
        let good = roots(
            r"C:\Users\bob\AppData\Roaming",
            r"c:\users\BOB\appdata\local\",
            Some(r"C:\Users\bob\AppData\Local\Temp"),
        );
        assert!(check_roots(&good, &none).is_ok());
        assert!(
            check_roots(&roots(r"D:\Users\a.b\AppData\Roaming", r"D:\Users\a.b\AppData\Local", None), &none).is_ok()
        );
        for (roaming, local, temp) in [
            (r"C:\Windows", r"C:\Windows\System32", None),
            (r"C:\Users\bob\AppData\Roaming", r"C:\Users\alice\AppData\Local", None),
            (r"C:\Users\bob\AppData\Roaming", r"C:\Users\bob\AppData\Local", Some(r"C:\Windows\Temp")),
            (r"C:\Users\bob\AppData\Roaming", r"C:\Users\bob\AppData\Local", Some(r"C:\Users\bob\Documents")),
            (r"C:\Users\bob\Documents", r"C:\Users\bob\AppData\Local", None),
            (r"C:\Users\bob", r"C:\Users\bob\AppData\Local", None),
            (r"C:\Users\bob\AppData\Roaming\..\..", r"C:\Users\bob\AppData\Local", None),
            (r"C:\Users\..\AppData\Roaming", r"C:\Users\..\AppData\Local", None),
            (r"C:\Users\bob:x\AppData\Roaming", r"C:\Users\bob:x\AppData\Local", None),
            (r"\\server\share\Users\bob\AppData\Roaming", r"\\server\share\Users\bob\AppData\Local", None),
            (r"C:\Users\bob\AppData\Roaming\x", r"C:\Users\bob\AppData\Local\x", None),
            (r"C:\Other\bob\AppData\Roaming", r"C:\Other\bob\AppData\Local", None),
            ("", "", None),
        ] {
            assert!(check_roots(&roots(roaming, local, temp), &none).is_err(), "{roaming} {local} {temp:?}");
        }
    }

    #[test]
    fn folders_that_are_this_accounts_own_are_accepted_even_if_redirected() {
        let roots = Roots {
            roaming: PathBuf::from(r"E:\Redirected\Roaming"),
            local: PathBuf::from(r"E:\Redirected\Local"),
            temp: Some(PathBuf::from(r"E:\Redirected\Local\Tmp")),
        };
        assert!(check_roots(&roots, &Own::default()).is_err());
        let own = Own {
            roaming: Some(Path::new(r"e:\redirected\roaming")),
            local: Some(Path::new(r"E:\Redirected\Local\")),
            temp: Some(Path::new(r"E:\Redirected\Local\Tmp")),
        };
        assert!(check_roots(&roots, &own).is_ok());
        let other_temp = Roots { temp: Some(PathBuf::from(r"E:\Redirected\Elsewhere")), ..roots };
        assert!(check_roots(&other_temp, &own).is_err());
    }

    fn answer_with_everything() -> Answer {
        Answer {
            done: vec![Done { path: PathBuf::from("C:\\a\\one\nx"), size: 5, action: Action::Trash }],
            gone: vec![PathBuf::from(r"C:\a\two")],
            failed: vec![
                Failure {
                    path: PathBuf::from("C:\\a\\three\t%"),
                    reason: Reason::SystemProtected,
                    size: 7,
                    action: Action::Trash,
                },
                Failure {
                    path: PathBuf::from(r"C:\a\four"),
                    reason: Reason::Kept("Kept\nbecause\tof 100%.".to_owned()),
                    size: 8,
                    action: Action::Trash,
                },
                Failure {
                    path: PathBuf::from(r"C:\a\five"),
                    reason: Reason::Other("It broke.".to_owned()),
                    size: 9,
                    action: Action::Trash,
                },
                Failure { path: PathBuf::from(r"C:\a\six"), reason: Reason::InUse, size: 1, action: Action::Trash },
            ],
            other_account: true,
        }
    }

    #[test]
    fn an_answer_round_trips_and_belongs_to_its_request() {
        let sent = answer_with_everything();
        let text = encode_answer(NONCE, &sent);
        assert_eq!(decode_answer(&text, NONCE).unwrap(), sent);
        let other = "f".repeat(32);
        assert!(decode_answer(&text, &other).is_err(), "an answer for another request is not read");
        assert!(!decode_answer(&encode_answer(NONCE, &Answer::default()), NONCE).unwrap().other_account);
    }

    #[test]
    fn an_answer_is_read_strictly() {
        let good = encode_answer(NONCE, &answer_with_everything());
        for bad in [
            String::new(),
            good.replace("end\n", ""),
            good.replace(RESULT_HEADER, "x"),
            good.replace(&format!("nonce\t{NONCE}\n"), ""),
            good.replace("failed\tsystem", "failed\tmade-up"),
            good.replace("done\t5", "done\tfive"),
            good.replace("gone\t", "gone\t%zz"),
            good.replace("account\tother", "account\tother\textra\tfields"),
            good.replace("done\t", "finished\t"),
        ] {
            assert!(decode_answer(&bad, NONCE).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_account_is_told_from_its_folders() {
        let roots = job(&[]).roots;
        let own = |local: &'static str| Own { local: Some(Path::new(local)), ..Own::default() };
        assert!(same_account(&roots, &own(r"c:\users\BOB\AppData\Local\")));
        assert!(!same_account(&roots, &own(r"C:\Users\admin\AppData\Local")));
        assert!(!same_account(&roots, &Own::default()));
    }

    #[test]
    fn what_even_an_administrator_may_not_remove_is_called_protected() {
        let vetted = Vetted {
            policy: Policy::windows(
                // A full path needs a drive letter on Windows.
                Path::new(if cfg!(windows) { r"C:\x\Users\a\AppData\Roaming" } else { "/x/Users/a/AppData/Roaming" }),
                Path::new(if cfg!(windows) { r"C:\x\Users\a\AppData\Local" } else { "/x/Users/a/AppData/Local" }),
                None,
                &[],
            )
            .unwrap(),
            approved: Vec::new(),
            failed: Vec::new(),
            gone: vec![PathBuf::from("/gone")],
        };
        let mut outcome = Outcome::default();
        outcome.failed.push(Failure {
            path: PathBuf::from("/x/denied"),
            reason: Reason::NeedsAdmin,
            size: 1,
            action: Action::Trash,
        });
        outcome.gone.push(PathBuf::from("/also-gone"));
        let result = answer(vetted, outcome, false);
        assert_eq!(result.failed[0].reason, Reason::SystemProtected);
        assert_eq!(result.gone.len(), 2);
    }

    #[test]
    fn only_items_that_need_administrator_rights_are_sent() {
        let failure =
            |name: &str, reason: Reason, action: Action| Failure { path: PathBuf::from(name), reason, size: 1, action };
        let (asked, rest) = needing_admin(vec![
            failure("a", Reason::NeedsAdmin, Action::Trash),
            failure("b", Reason::InUse, Action::Trash),
            failure("c", Reason::NeedsAdmin, Action::Delete),
            failure("d", Reason::SystemProtected, Action::Trash),
        ]);
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].path, PathBuf::from("a"));
        assert_eq!(rest.len(), 3);
    }

    /// Tests that need real files.
    #[cfg(unix)]
    mod on_disk {
        use super::*;
        use crate::cleaner::testing::Tree;

        struct Fixture {
            tree: Tree,
            roaming: PathBuf,
            local: PathBuf,
            temp: PathBuf,
        }

        fn fixture(name: &str) -> Fixture {
            let tree = Tree::new(name);
            let roaming = tree.dir("home/AppData/Roaming");
            let local = tree.dir("home/AppData/Local");
            let temp = tree.dir("home/AppData/Local/Temp");
            Fixture { tree, roaming, local, temp }
        }

        impl Fixture {
            fn own(&self) -> Own<'_> {
                Own { roaming: Some(&self.roaming), local: Some(&self.local), temp: Some(&self.temp) }
            }

            fn job(&self, paths: &[PathBuf]) -> Job {
                Job {
                    nonce: NONCE.to_owned(),
                    roots: Roots {
                        roaming: self.roaming.clone(),
                        local: self.local.clone(),
                        temp: Some(self.temp.clone()),
                    },
                    items: paths
                        .iter()
                        .map(|p| Request { path: p.clone(), size: 100, action: Action::Trash })
                        .collect(),
                }
            }
        }

        #[test]
        fn every_item_is_checked_again_and_only_the_allowed_pass() {
            use std::os::unix::fs::symlink;
            let f = fixture("winelevate-vet");
            let ok = f.tree.file("home/AppData/Local/Foo/data", b"x").parent().unwrap().to_path_buf();
            let in_temp = f.tree.file("home/AppData/Local/Temp/junk.tmp", b"x");
            let in_roaming = f.tree.file("home/AppData/Roaming/Bar/data", b"x").parent().unwrap().to_path_buf();
            let documents = f.tree.file("home/Documents/thesis.txt", b"precious");
            let system = f.tree.file("home/AppData/Local/Microsoft/x", b"x").parent().unwrap().to_path_buf();
            let own_data = f.tree.file("home/AppData/Roaming/Mine/notes.db", b"x").parent().unwrap().to_path_buf();
            let hidden = f.tree.file("home/AppData/Local/.secret/x", b"x").parent().unwrap().to_path_buf();
            let deep = f.tree.file("home/AppData/Local/Foo/data", b"x");
            let target = f.tree.file("home/outside/keep", b"keep");
            let link = f.local.join("Linked");
            symlink(target.parent().unwrap(), &link).unwrap();
            let gone = f.local.join("Vanished");
            let dotdot = f.local.join("Foo").join("..").join("Foo");
            let relative = PathBuf::from("Foo");
            let root_itself = f.local.clone();
            let outside_root = f.tree.home().join("AppData");
            let job = f.job(&[
                ok.clone(),
                in_temp.clone(),
                in_roaming.clone(),
                documents.clone(),
                system.clone(),
                own_data.clone(),
                hidden.clone(),
                deep.clone(),
                link.clone(),
                gone.clone(),
                dotdot,
                relative,
                root_itself,
                outside_root,
                ok.clone(),
            ]);
            let vetted = vet(&job, &f.own(), &["Mine"]).unwrap();
            let approved: Vec<&PathBuf> = vetted.approved.iter().map(|r| &r.path).collect();
            assert_eq!(approved, vec![&ok, &in_temp, &in_roaming], "{:?}", vetted.failed);
            assert_eq!(vetted.gone, vec![gone]);
            let refused = |p: &PathBuf| vetted.failed.iter().any(|x| &x.path == p);
            for path in [&documents, &system, &own_data, &hidden, &deep, &link] {
                assert!(refused(path), "{path:?} must be refused");
            }
            assert_eq!(vetted.failed.len(), 10, "{:?}", vetted.failed);
            assert!(target.exists() && documents.exists());
        }

        #[test]
        fn permanent_deletes_are_refused_even_when_slipped_in() {
            let f = fixture("winelevate-delete");
            let item = f.tree.file("home/AppData/Local/Foo/x", b"x").parent().unwrap().to_path_buf();
            let mut job = f.job(std::slice::from_ref(&item));
            job.items[0].action = Action::Delete;
            let vetted = vet(&job, &f.own(), &[]).unwrap();
            assert!(vetted.approved.is_empty());
            assert!(matches!(vetted.failed[0].reason, Reason::Kept(_)));
        }

        #[test]
        fn a_request_for_somebody_elses_folders_is_not_run_at_all() {
            let f = fixture("winelevate-roots");
            let item = f.tree.file("home/AppData/Local/Foo/x", b"x").parent().unwrap().to_path_buf();
            let job = f.job(&[item]);
            assert!(vet(&job, &Own::default(), &[]).is_err());
        }

        #[test]
        fn the_disk_decides_what_was_removed() {
            let f = fixture("winelevate-merge");
            let kept = f.tree.file("home/AppData/Local/Kept/x", b"x").parent().unwrap().to_path_buf();
            let removed = f.local.join("Removed");
            let failure =
                |p: &PathBuf| Failure { path: p.clone(), reason: Reason::NeedsAdmin, size: 50, action: Action::Trash };
            let asked = vec![failure(&kept), failure(&removed)];

            // The step ran and says why one stayed.
            let said = Answer {
                failed: vec![Failure { reason: Reason::SystemProtected, ..failure(&kept) }],
                ..Answer::default()
            };
            let outcome = merge(Outcome::default(), asked.clone(), &Launch::Finished, Some(&said));
            assert_eq!(outcome.done.len(), 1);
            assert_eq!(outcome.done[0].path, removed);
            assert_eq!(outcome.failed[0].reason, Reason::SystemProtected);
            assert!(!outcome.declined);

            // It ran, but said nothing: not believed, and not hidden.
            let outcome = merge(Outcome::default(), asked.clone(), &Launch::Finished, None);
            assert!(matches!(outcome.failed[0].reason, Reason::Other(_)));

            // A step that claims everything was removed does not make it so.
            let lying = Answer {
                done: vec![Done { path: kept.clone(), size: 50, action: Action::Trash }],
                ..Answer::default()
            };
            let outcome = merge(Outcome::default(), asked.clone(), &Launch::Finished, Some(&lying));
            assert_eq!(outcome.failed.len(), 1);
            assert!(kept.exists());
        }

        #[test]
        fn declining_changes_nothing_and_is_remembered() {
            let f = fixture("winelevate-decline");
            let kept = f.tree.file("home/AppData/Local/Kept/x", b"x").parent().unwrap().to_path_buf();
            let asked =
                vec![Failure { path: kept.clone(), reason: Reason::NeedsAdmin, size: 50, action: Action::Trash }];
            let outcome = merge(Outcome::default(), asked.clone(), &Launch::Declined, None);
            assert!(outcome.declined && outcome.done.is_empty());
            assert_eq!(outcome.failed[0].reason, Reason::NeedsAdmin, "still waiting for permission");
            let outcome = merge(Outcome::default(), asked, &Launch::Unavailable("Blocked.".to_owned()), None);
            assert!(!outcome.declined);
            assert_eq!(outcome.failed[0].reason, Reason::Other("Blocked.".to_owned()));
        }
    }
}
