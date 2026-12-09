//! Where an app keeps its things, and the strict rules for deciding what is its own.
//!
//! Matching never guesses. An entry belongs to an app only when its name is the app's
//! bundle identifier, starts with it followed by a full stop, or (in the few folders that
//! are named after apps rather than identifiers) is exactly the app's name.

use std::path::{Path, PathBuf};

/// How careful to be with something found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Class {
    /// The application itself.
    App,
    /// Caches, logs, saved window state: made again by the app if needed.
    Safe,
    /// May hold documents, accounts or settings. Shown, never ticked for you.
    MayHoldData,
    /// Background services (launch agents and daemons, privileged helpers) shared by every
    /// user. Shown, never ticked for you.
    Background,
}

impl Class {
    pub fn selected_by_default(self) -> bool {
        !matches!(self, Class::MayHoldData | Class::Background)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Location {
    AppSupport,
    Caches,
    Preferences,
    PreferencesByHost,
    Logs,
    SavedState,
    Containers,
    GroupContainers,
    HttpStorages,
    WebKit,
    Cookies,
    LaunchAgents,
    AppScripts,
    /// Windows `%APPDATA%`.
    Roaming,
    /// Windows `%LOCALAPPDATA%`.
    Local,
    /// The same kinds of places, shared by every user (`/Library`). Exact matches only,
    /// and removing from them needs the administrator's password.
    SysAppSupport,
    SysCaches,
    SysLogs,
    SysPreferences,
    SysLaunchAgents,
    SysLaunchDaemons,
    SysHelperTools,
}

impl Location {
    pub fn class(self) -> Class {
        match self {
            Location::Caches
            | Location::Logs
            | Location::SavedState
            | Location::HttpStorages
            | Location::LaunchAgents
            | Location::SysCaches
            | Location::SysLogs => Class::Safe,
            Location::SysLaunchAgents | Location::SysLaunchDaemons | Location::SysHelperTools => Class::Background,
            _ => Class::MayHoldData,
        }
    }

    /// Shared by every user: needs the administrator's password to remove.
    pub fn locked(self) -> bool {
        matches!(
            self,
            Location::SysAppSupport
                | Location::SysCaches
                | Location::SysLogs
                | Location::SysPreferences
                | Location::SysLaunchAgents
                | Location::SysLaunchDaemons
                | Location::SysHelperTools
        )
    }

    /// A short plain name for the list.
    pub fn label(self) -> &'static str {
        match self {
            Location::AppSupport => "Application Support",
            Location::Caches => "Caches",
            Location::Preferences | Location::PreferencesByHost => "Preferences",
            Location::Logs => "Logs",
            Location::SavedState => "Saved window state",
            Location::Containers => "Container",
            Location::GroupContainers => "Shared container",
            Location::HttpStorages => "Web storage",
            Location::WebKit => "Web data",
            Location::Cookies => "Cookies",
            Location::LaunchAgents => "Background item",
            Location::AppScripts => "Scripts",
            Location::Roaming => "App data (Roaming)",
            Location::Local => "App data (Local)",
            Location::SysAppSupport => "Application Support (all users)",
            Location::SysCaches => "Caches (all users)",
            Location::SysLogs => "Logs (all users)",
            Location::SysPreferences => "Preferences (all users)",
            Location::SysLaunchAgents => "Background item (all users)",
            Location::SysLaunchDaemons => "Background service (all users)",
            Location::SysHelperTools => "Background helper (all users)",
        }
    }

    /// Whether the entry (a file or folder name) belongs to the app.
    pub fn matches(self, entry: &str, app: &AppIdentity) -> bool {
        let entry = entry.to_lowercase();
        let id = app.bundle_id.as_deref();
        let by_id = |name: &str| id.is_some_and(|id| id_match(name, id, &app.other_ids));
        let by_name = || app.names.iter().any(|n| name_match(&entry, n));
        match self {
            Location::AppSupport | Location::Caches | Location::Logs => by_id(&entry) || by_name(),
            Location::Roaming | Location::Local => by_name(),
            Location::Containers | Location::HttpStorages | Location::WebKit | Location::AppScripts => by_id(&entry),
            Location::GroupContainers => by_id(group_name(&entry)),
            Location::Preferences | Location::PreferencesByHost | Location::LaunchAgents => {
                entry.strip_suffix(".plist").is_some_and(by_id)
            }
            Location::SysAppSupport | Location::SysCaches | Location::SysLogs => exact(&entry, id) || by_name(),
            Location::SysPreferences | Location::SysLaunchAgents | Location::SysLaunchDaemons => {
                entry.strip_suffix(".plist").is_some_and(|e| exact(e, id))
            }
            Location::SysHelperTools => exact(&entry, id),
            Location::SavedState => entry.strip_suffix(".savedstate").is_some_and(by_id),
            Location::Cookies => entry.strip_suffix(".binarycookies").is_some_and(by_id),
        }
    }
}

/// The entry is exactly the bundle identifier (any case): nothing longer, nothing shorter.
fn exact(entry: &str, id: Option<&str>) -> bool {
    id.is_some_and(|id| id.len() >= 5 && id.contains('.') && entry.eq_ignore_ascii_case(id))
}

/// "group.com.foo.bar" and "ABCDE12345.com.foo.bar" are both the group container of
/// "com.foo.bar". Anything else is returned as it is (and then has to be the identifier).
fn group_name(entry: &str) -> &str {
    if let Some(rest) = entry.strip_prefix("group.") {
        return rest;
    }
    match entry.split_once('.') {
        Some((team, rest)) if team.len() == 10 && team.bytes().all(|b| b.is_ascii_alphanumeric()) => rest,
        _ => entry,
    }
}

/// `name` is `prefix`, or `prefix`, a full stop and more.
pub(crate) fn under(name: &str, prefix: &str) -> bool {
    name == prefix || name.strip_prefix(prefix).is_some_and(|r| r.starts_with('.'))
}

/// `entry` is the identifier, or the identifier and then a full stop and more (such as
/// `com.foo.bar.helper`), unless that longer name is another installed app's identifier.
fn id_match(entry: &str, id: &str, others: &[String]) -> bool {
    let id = id.to_lowercase();
    if id.len() < 5 || !id.contains('.') || !under(entry, &id) {
        return false;
    }
    !others.iter().any(|other| {
        let other = other.to_lowercase();
        other.len() > id.len() && under(&other, &id) && under(entry, &other)
    })
}

/// Names too general to claim a folder by.
const GENERIC: &[&str] = &[
    "data",
    "cache",
    "caches",
    "logs",
    "temp",
    "tmp",
    "config",
    "app",
    "apple",
    "library",
    "user",
    "shared",
    "common",
    "default",
    "support",
    "updates",
    "update",
    "installer",
    "helper",
    "agent",
    "tools",
    "service",
    "services",
];

fn name_match(entry: &str, name: &str) -> bool {
    let name = name.trim().to_lowercase();
    name.chars().count() >= 3 && !GENERIC.contains(&name.as_str()) && entry == name
}

/// What is known about an app: enough to recognise what it left behind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppIdentity {
    pub bundle_id: Option<String>,
    /// The names its folders may carry: its display name and its file name without `.app`.
    pub names: Vec<String>,
    /// Identifiers of the other installed apps, so that `com.foo.Bar.Pro`'s data is not
    /// taken for `com.foo.Bar`'s.
    pub other_ids: Vec<String>,
}

/// The folders to look in, with what each holds, for one home folder on macOS.
pub fn mac_places(home: &Path) -> Vec<(Location, PathBuf)> {
    let lib = home.join("Library");
    [
        (Location::AppSupport, "Application Support"),
        (Location::Caches, "Caches"),
        (Location::Preferences, "Preferences"),
        (Location::PreferencesByHost, "Preferences/ByHost"),
        (Location::Logs, "Logs"),
        (Location::SavedState, "Saved Application State"),
        (Location::Containers, "Containers"),
        (Location::GroupContainers, "Group Containers"),
        (Location::HttpStorages, "HTTPStorages"),
        (Location::WebKit, "WebKit"),
        (Location::Cookies, "Cookies"),
        (Location::LaunchAgents, "LaunchAgents"),
        (Location::AppScripts, "Application Scripts"),
    ]
    .into_iter()
    .map(|(location, folder)| (location, lib.join(folder)))
    .collect()
}

/// The system-wide folders, shared by every user. Used only with exact matches.
pub fn mac_system_places() -> Vec<(Location, PathBuf)> {
    [
        (Location::SysAppSupport, "Application Support"),
        (Location::SysCaches, "Caches"),
        (Location::SysLogs, "Logs"),
        (Location::SysPreferences, "Preferences"),
        (Location::SysLaunchAgents, "LaunchAgents"),
        (Location::SysLaunchDaemons, "LaunchDaemons"),
        (Location::SysHelperTools, "PrivilegedHelperTools"),
    ]
    .into_iter()
    .map(|(location, folder)| (location, Path::new("/Library").join(folder)))
    .collect()
}

pub fn windows_places(roaming: &Path, local: &Path) -> Vec<(Location, PathBuf)> {
    vec![(Location::Roaming, roaming.to_path_buf()), (Location::Local, local.to_path_buf())]
}

/// The bundle identifier an entry in Caches, Saved Application State or HTTPStorages is
/// named after, if it looks like one (`com.company.App`, at least three parts).
pub fn bundle_id_of_entry(name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    let base = [".plist", ".savedstate", ".binarycookies"].iter().find_map(|s| lower.strip_suffix(s)).unwrap_or(&lower);
    let parts: Vec<&str> = base.split('.').collect();
    let tld = parts.first()?;
    let looks_right = parts.len() >= 3
        && (2..=6).contains(&tld.len())
        && tld.bytes().all(|b| b.is_ascii_lowercase())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    looks_right.then(|| base.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, names: &[&str], others: &[&str]) -> AppIdentity {
        AppIdentity {
            bundle_id: Some(id.to_owned()),
            names: names.iter().map(|s| (*s).to_owned()).collect(),
            other_ids: others.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn matches_exact_ids_and_dotted_prefixes() {
        let a = app("com.foo.Bar", &["Bar"], &[]);
        assert!(Location::Caches.matches("com.foo.Bar", &a));
        assert!(Location::Caches.matches("com.foo.bar", &a));
        assert!(Location::Caches.matches("com.foo.Bar.helper", &a));
        assert!(Location::Containers.matches("com.foo.Bar", &a));
        assert!(Location::Preferences.matches("com.foo.Bar.plist", &a));
        assert!(Location::Preferences.matches("com.foo.Bar.helper.plist", &a));
        assert!(Location::PreferencesByHost.matches("com.foo.Bar.0A1B2C3D-0000.plist", &a));
        assert!(Location::SavedState.matches("com.foo.Bar.savedState", &a));
        assert!(Location::Cookies.matches("com.foo.Bar.binarycookies", &a));
        assert!(Location::LaunchAgents.matches("com.foo.Bar.agent.plist", &a));
        assert!(Location::HttpStorages.matches("com.foo.Bar", &a));
    }

    #[test]
    fn does_not_match_lookalikes() {
        let a = app("com.foo.Bar", &["Bar"], &[]);
        for entry in ["com.foo.Barn", "com.foo.BarPro", "com.foo", "com.foo.Ba", "xcom.foo.Bar", "com.foo.Bar2", "foo"]
        {
            assert!(!Location::Caches.matches(entry, &a), "{entry}");
            assert!(!Location::Containers.matches(entry, &a), "{entry}");
        }
        assert!(!Location::Preferences.matches("com.foo.Bar", &a), "a preference must be a .plist");
        assert!(!Location::Preferences.matches("com.foo.BarPro.plist", &a));
        assert!(!Location::SavedState.matches("com.foo.Bar", &a));
        assert!(!Location::Containers.matches("Bar", &a), "containers are named by identifier only");
    }

    #[test]
    fn a_sibling_apps_data_is_not_taken() {
        let a = app("com.foo.Bar", &["Bar"], &["com.foo.Bar.Pro", "com.foo.Bar"]);
        assert!(Location::Caches.matches("com.foo.Bar.helper", &a));
        assert!(!Location::Caches.matches("com.foo.Bar.Pro", &a));
        assert!(!Location::Caches.matches("com.foo.Bar.Pro.helper", &a));
        assert!(!Location::Preferences.matches("com.foo.Bar.Pro.plist", &a));
    }

    #[test]
    fn names_match_exactly_and_only_where_apps_use_names() {
        let a = app("com.foo.Bar", &["Bar Studio", "Bar"], &[]);
        assert!(Location::AppSupport.matches("Bar Studio", &a));
        assert!(Location::AppSupport.matches("bar studio", &a));
        assert!(Location::Caches.matches("Bar", &a));
        assert!(Location::Logs.matches("Bar", &a));
        assert!(!Location::AppSupport.matches("Bar Studio Extras", &a));
        assert!(!Location::AppSupport.matches("Bar Stud", &a));
        assert!(!Location::AppSupport.matches("Barbecue", &a));
        assert!(!Location::Containers.matches("Bar", &a));
        assert!(!Location::Preferences.matches("Bar.plist", &a));
        assert!(!Location::SavedState.matches("Bar.savedState", &a));
    }

    #[test]
    fn short_or_generic_names_are_never_claimed() {
        let a = app("com.foo.Go", &["Go", "Cache", "Data", "ab"], &[]);
        for entry in ["Go", "Cache", "Data", "ab", "go"] {
            assert!(!Location::AppSupport.matches(entry, &a), "{entry}");
        }
        let no_id = AppIdentity { bundle_id: None, names: vec!["Plain".into()], other_ids: vec![] };
        assert!(Location::AppSupport.matches("Plain", &no_id));
        assert!(!Location::Containers.matches("Plain", &no_id));
    }

    #[test]
    fn a_weak_identifier_matches_nothing() {
        let a = app("foo", &[], &[]);
        assert!(!Location::Caches.matches("foo", &a));
        let b = app("a.b", &[], &[]);
        assert!(!Location::Caches.matches("a.b", &b));
    }

    #[test]
    fn group_containers_need_the_exact_shape() {
        let a = app("com.foo.Bar", &["Bar"], &[]);
        assert!(Location::GroupContainers.matches("group.com.foo.Bar", &a));
        assert!(Location::GroupContainers.matches("ABCDE12345.com.foo.Bar", &a));
        assert!(Location::GroupContainers.matches("group.com.foo.Bar.shared", &a));
        assert!(!Location::GroupContainers.matches("ABCDE1234.com.foo.Bar", &a));
        assert!(!Location::GroupContainers.matches("group.com.foo.Baz", &a));
        assert!(!Location::GroupContainers.matches("group.com.apple.notes", &a));
        assert!(!Location::GroupContainers.matches("Bar", &a));
    }

    #[test]
    fn windows_folders_match_by_exact_name() {
        let a = AppIdentity { bundle_id: None, names: vec!["Slack".into(), "slack-desktop".into()], other_ids: vec![] };
        assert!(Location::Roaming.matches("Slack", &a));
        assert!(Location::Local.matches("slack", &a));
        assert!(Location::Local.matches("slack-desktop", &a));
        assert!(!Location::Local.matches("SlackHelper", &a));
        assert!(!Location::Roaming.matches("Microsoft", &a));
    }

    #[test]
    fn classes() {
        assert_eq!(Location::Caches.class(), Class::Safe);
        assert_eq!(Location::Logs.class(), Class::Safe);
        assert_eq!(Location::SavedState.class(), Class::Safe);
        assert_eq!(Location::HttpStorages.class(), Class::Safe);
        for l in [
            Location::AppSupport,
            Location::Containers,
            Location::GroupContainers,
            Location::Preferences,
            Location::PreferencesByHost,
            Location::Cookies,
            Location::WebKit,
            Location::AppScripts,
            Location::Roaming,
            Location::Local,
        ] {
            assert_eq!(l.class(), Class::MayHoldData, "{l:?}");
        }
        assert!(Class::App.selected_by_default());
        assert!(Class::Safe.selected_by_default());
        assert!(!Class::MayHoldData.selected_by_default());
    }

    #[test]
    fn bundle_ids_of_entries() {
        assert_eq!(bundle_id_of_entry("com.foo.Bar").as_deref(), Some("com.foo.bar"));
        assert_eq!(bundle_id_of_entry("com.foo.Bar.savedState").as_deref(), Some("com.foo.bar"));
        assert_eq!(bundle_id_of_entry("org.swift.swiftpm").as_deref(), Some("org.swift.swiftpm"));
        assert_eq!(bundle_id_of_entry("Homebrew"), None);
        assert_eq!(bundle_id_of_entry("Google"), None);
        assert_eq!(bundle_id_of_entry("typescript.5"), None);
        assert_eq!(bundle_id_of_entry("my file.txt"), None);
        assert_eq!(bundle_id_of_entry("node-gyp"), None);
        assert_eq!(bundle_id_of_entry("a.b.c"), None);
        assert_eq!(bundle_id_of_entry("com..x"), None);
    }

    #[test]
    fn places_are_under_the_library() {
        let places = mac_places(Path::new("/Users/x"));
        assert_eq!(places.len(), 13);
        assert!(places.iter().all(|(_, p)| p.starts_with("/Users/x/Library")));
    }

    #[test]
    fn system_folders_match_exact_identifiers_and_names_only() {
        let a = app("com.foo.Bar", &["Bar Studio"], &[]);
        for (location, entry) in [
            (Location::SysAppSupport, "com.foo.Bar"),
            (Location::SysAppSupport, "Bar Studio"),
            (Location::SysCaches, "COM.FOO.BAR"),
            (Location::SysLogs, "Bar Studio"),
            (Location::SysPreferences, "com.foo.Bar.plist"),
            (Location::SysLaunchAgents, "com.foo.Bar.plist"),
            (Location::SysLaunchDaemons, "com.foo.bar.plist"),
            (Location::SysHelperTools, "com.foo.Bar"),
        ] {
            assert!(location.matches(entry, &a), "{location:?} {entry}");
        }
        for (location, entry) in [
            (Location::SysAppSupport, "com.foo.Bar.helper"),
            (Location::SysAppSupport, "com.foo.Barn"),
            (Location::SysAppSupport, "Bar Studio Extras"),
            (Location::SysCaches, "com.foo.Bar.plist"),
            (Location::SysPreferences, "com.foo.Bar.helper.plist"),
            (Location::SysPreferences, "com.foo.Bar"),
            (Location::SysLaunchDaemons, "com.foo.Bar.helper.plist"),
            (Location::SysLaunchDaemons, "com.foo.Barn.plist"),
            (Location::SysHelperTools, "com.foo.Bar.helper"),
            (Location::SysHelperTools, "com.foo.Bar.plist"),
        ] {
            assert!(!location.matches(entry, &a), "{location:?} {entry}");
        }
        // A weak or missing identifier matches nothing there.
        let weak = app("foo", &[], &[]);
        assert!(!Location::SysHelperTools.matches("foo", &weak));
        let none = AppIdentity { bundle_id: None, names: vec![], other_ids: vec![] };
        assert!(!Location::SysLaunchDaemons.matches("com.foo.Bar.plist", &none));
    }

    #[test]
    fn system_items_are_locked_and_background_services_are_never_ticked() {
        let system = mac_system_places();
        assert_eq!(system.len(), 7);
        assert!(system.iter().all(|(l, d)| l.locked() && d.starts_with("/Library")));
        assert!(mac_places(Path::new("/Users/t")).iter().all(|(l, _)| !l.locked()));
        for (location, _) in &system {
            let ticked = location.class().selected_by_default();
            match location {
                Location::SysLaunchDaemons | Location::SysHelperTools | Location::SysLaunchAgents => {
                    assert_eq!(location.class(), Class::Background);
                    assert!(!ticked, "{location:?}");
                }
                Location::SysCaches | Location::SysLogs => assert!(ticked),
                _ => assert!(!ticked, "{location:?} may hold data"),
            }
        }
        assert!(!Class::Background.selected_by_default());
    }
}
