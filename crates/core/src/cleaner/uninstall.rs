//! Windows programs are removed by their own uninstaller: the command stored in the
//! registry. These helpers only read that text; nothing here starts anything.

/// Splits a registered uninstall command into the program and its arguments, as
/// `ShellExecute` wants them. Handles a quoted program, an unquoted path with spaces
/// that ends in `.exe`, and a bare name followed by arguments.
pub fn split_command(command: &str) -> Option<(String, String)> {
    let text = command.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(rest) = text.strip_prefix('"') {
        let end = rest.find('"')?;
        let program = rest[..end].trim();
        return (!program.is_empty()).then(|| (program.to_owned(), rest[end + 1..].trim().to_owned()));
    }
    let lower = text.to_lowercase();
    // The first ".exe" followed by a space or the end: the path may contain spaces.
    let mut from = 0;
    while let Some(at) = lower[from..].find(".exe") {
        let end = from + at + 4;
        if end == text.len() || text[end..].starts_with(' ') {
            return Some((text[..end].to_owned(), text[end..].trim().to_owned()));
        }
        from = end;
    }
    match text.split_once(' ') {
        Some((program, arguments)) => Some((program.to_owned(), arguments.trim().to_owned())),
        None => Some((text.to_owned(), String::new())),
    }
}

/// Windows Installer entries often hold `msiexec /I{id}`, which opens the installer's
/// "repair or remove" page. Windows' own Settings turns that into a removal: so do we.
pub fn removal_arguments(program: &str, arguments: &str) -> String {
    let name = program.rsplit(['\\', '/']).next().unwrap_or(program).to_lowercase();
    if name == "msiexec.exe" || name == "msiexec" {
        let trimmed = arguments.trim();
        let lower = trimmed.to_lowercase();
        if lower.starts_with("/i") {
            return format!("/X{}", &trimmed[2..]);
        }
    }
    arguments.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(s: &str) -> (String, String) {
        split_command(s).unwrap()
    }

    #[test]
    fn quoted_programs() {
        assert_eq!(
            split(r#""C:\Program Files\Foo\unins000.exe" /SILENT"#),
            (r"C:\Program Files\Foo\unins000.exe".into(), "/SILENT".into())
        );
        assert_eq!(split(r#""C:\Foo\u.exe""#), (r"C:\Foo\u.exe".into(), String::new()));
        assert_eq!(split(r#"  "C:\a b\u.exe"   --uninstall --x "#), (r"C:\a b\u.exe".into(), "--uninstall --x".into()));
    }

    #[test]
    fn unquoted_programs() {
        assert_eq!(
            split(r"C:\Program Files\Foo\uninstall.exe /S"),
            (r"C:\Program Files\Foo\uninstall.exe".into(), "/S".into())
        );
        assert_eq!(split(r"C:\Foo\u.EXE"), (r"C:\Foo\u.EXE".into(), String::new()));
        assert_eq!(split("MsiExec.exe /X{ABC-123}"), ("MsiExec.exe".into(), "/X{ABC-123}".into()));
        assert_eq!(
            split("rundll32 shell32.dll,Control_RunDLL"),
            ("rundll32".into(), "shell32.dll,Control_RunDLL".into())
        );
        assert_eq!(split("justone"), ("justone".into(), String::new()));
        // ".exe" inside a longer name is not the end of the program.
        assert_eq!(split(r"C:\Foo\a.exefoo\u.exe /S"), (r"C:\Foo\a.exefoo\u.exe".into(), "/S".into()));
    }

    #[test]
    fn nothing_to_run() {
        assert_eq!(split_command(""), None);
        assert_eq!(split_command("   "), None);
        assert_eq!(split_command(r#""unterminated"#), None);
        assert_eq!(split_command(r#""" /x"#), None);
    }

    #[test]
    fn windows_installer_modify_becomes_remove() {
        assert_eq!(removal_arguments("MsiExec.exe", "/I{ABC}"), "/X{ABC}");
        assert_eq!(removal_arguments(r"C:\Windows\System32\msiexec.exe", "/i{ABC} /qb"), "/X{ABC} /qb");
        assert_eq!(removal_arguments("MsiExec.exe", "/X{ABC}"), "/X{ABC}");
        assert_eq!(removal_arguments("other.exe", "/I{ABC}"), "/I{ABC}");
    }
}
