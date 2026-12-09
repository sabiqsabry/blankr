//! The Cleaner's rules, with no platform code: what may be removed, how leftovers of an
//! app are recognised, what counts as clutter, and how the result is reported.
//!
//! Safety is the point of this module. Every path goes through [`Policy`] before it is
//! listed, and again, with the disk in view, immediately before anything is removed.
//! The panel's `mac/cleaner.rs` and `win/cleaner.rs` only draw what is decided here and
//! perform the one thing this crate cannot: moving a file to the Trash or Recycle Bin.

mod access;
mod clutter;
mod elevate;
mod pending;
mod places;
mod remove;
mod report;
mod safety;
mod scan;
mod uninstall;

#[cfg(test)]
mod testing;

pub use access::{Access, DirReader, DiskReader, Fix, Os, Reason, full_disk_access};
pub use clutter::{
    Category, CategoryResult, Context, Item, RunningApp, Scan, Totals, scan_mac, scan_mac_only, scan_windows,
    unique_ids,
};
pub use elevate::{ElevationError, Elevator, escalate, finder_arguments, parse_failure};
pub use pending::{FILE_NAME as PENDING_FILE, Pending, waiting_text};
pub use places::{AppIdentity, Class, Location, bundle_id_of_entry, mac_places, mac_system_places, windows_places};
pub use remove::{Done, Failure, Outcome, RemoveError, Remover, Request, run};
pub use report::{FixNote, Remaining, Summary, confirm_apps, confirm_clutter, format_size, summarize};
pub use safety::{Action, Policy, Refusal, Root, Shape, current_uid, plausible_mac_temp};
pub use scan::{Found, Size, Skipped, find_leftovers, measure, merge_found, review_requests, selected_bytes};
pub use uninstall::{removal_arguments, split_command};
