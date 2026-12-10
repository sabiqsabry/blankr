//! Everything about blankr. that does not depend on an operating system: documents,
//! tabs and autosave, language detection, syntax highlighting, Markdown, list editing,
//! zoom and colors. Both the macOS and Windows editors are thin layers over this crate.

pub mod apps;
pub mod cleaner;
pub mod editing;
pub mod highlight;
pub mod kind;
pub mod list_state;
pub mod mark;
pub mod markdown;
pub mod memory;
pub mod naming;
pub mod permissions;
pub mod rtf;
pub mod session;
pub mod text;
pub mod theme;
pub mod tools;
pub mod workspace;
pub mod zoom;

pub use kind::DocumentKind;

/// The version shown in About panels and used to restart an outdated menu bar helper.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
