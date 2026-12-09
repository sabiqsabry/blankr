//! The short-lived copy of this program that Windows starts with administrator rights.
//!
//! It is started only by the Cleaner, with `--elevated-remove <folder> <token>`, after the
//! user approved Windows' own prompt. It has no window, no tray icon, no hotkeys, no Settings
//! and takes no single-copy lock: [`run_if_requested`] runs before any of that and the
//! program ends when it returns. It reads the request from the run's folder, checks every
//! path again with the Cleaner's own gate (`blankr_core::cleaner::winelevate`), moves what
//! passes to the Recycle Bin, writes its answer and leaves. The plan and the reasons are in
//! the core module's documentation.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use blankr_core::cleaner::run;
use blankr_core::cleaner::winelevate::{
    MAX_FILE_BYTES, Own, REQUEST_FILE, RESULT_FILE, answer, decode_request, encode_answer, parse_arguments,
    same_account, vet,
};

use super::native::{self, ComGuard, Recycler};

/// `Some(exit code)` if this start was the administrator step (it has been done, or refused);
/// `None` for an ordinary start. A start with the flag and wrong arguments is refused, never
/// turned into an ordinary start.
pub fn run_if_requested() -> Option<i32> {
    let arguments: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    Some(match parse_arguments(&arguments)? {
        Ok((folder, nonce)) => work(&folder, &nonce).err().unwrap_or(0),
        Err(_) => 2,
    })
}

/// The exit code says where it stopped; the panel needs only the answer file.
fn work(folder: &Path, nonce: &str) -> Result<(), i32> {
    let request = folder.join(REQUEST_FILE);
    let size = std::fs::metadata(&request).map_err(|_| 3)?.len();
    if size == 0 || size > MAX_FILE_BYTES {
        return Err(3);
    }
    let job = decode_request(&std::fs::read_to_string(&request).map_err(|_| 3)?).map_err(|_| 4)?;
    // The request belongs to this start, not to an older one.
    if job.nonce != nonce {
        return Err(5);
    }
    let (roaming, local, temp) = (native::roaming(), native::local(), native::temp());
    let own = Own { roaming: roaming.as_deref(), local: local.as_deref(), temp: temp.as_deref() };
    // Every path is looked at again, here, as if nobody had checked it before.
    let vetted = vet(&job, &own, &native::own_names()).map_err(|_| 6)?;
    let other_account = !same_account(&job.roots, &own);
    let outcome = {
        let _com = ComGuard::new();
        run(&vetted.policy, &vetted.approved, &Recycler, &AtomicBool::new(false))
    };
    let text = encode_answer(nonce, &answer(vetted, outcome, other_account));
    std::fs::write(folder.join(RESULT_FILE), text).map_err(|_| 7)
}
