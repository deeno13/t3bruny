//! Which T3 server version a machine gets: T3 Code Desktop's, but never an older one unasked.

use semver::Version;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// The server stays as it is.
    Keep,
    /// The latest stable release.
    Latest,
    Exactly(String),
}

/// `switch` is the user asking for the desktop app's version even if it is older.
pub fn target(desktop: Option<&str>, installed: Option<&str>, switch: bool) -> Target {
    let Some(desktop) = desktop else {
        return if installed.is_some() {
            Target::Keep
        } else {
            Target::Latest
        };
    };
    let is_upgrade = match installed {
        None => true,
        Some(installed) if installed == desktop => false,
        Some(installed) => {
            switch
                || matches!(
                    (Version::parse(desktop), Version::parse(installed)),
                    (Ok(desktop), Ok(installed)) if desktop > installed
                )
        }
    };
    if is_upgrade {
        Target::Exactly(desktop.to_owned())
    } else {
        Target::Keep
    }
}

/// The version in what `t3 --version` prints, such as `t3 v0.1.18-nightly.20261223.6670`.
pub fn parse_cli(printed: &str) -> Option<String> {
    let version = printed
        .split_whitespace()
        .find_map(|w| w.strip_prefix('v'))?;
    Version::parse(version).ok()?;
    Some(version.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "0.1.18-nightly.20261223.6670";
    const NEW: &str = "0.1.18-nightly.20261223.10001";

    #[test]
    fn only_moves_up_unless_asked() {
        let exactly = |v: &str| Target::Exactly(v.to_owned());
        assert_eq!(target(Some(NEW), None, false), exactly(NEW));
        assert_eq!(target(None, None, false), Target::Latest);
        assert_eq!(target(None, Some(OLD), true), Target::Keep);
        assert_eq!(target(Some(OLD), Some(OLD), true), Target::Keep);
        assert_eq!(target(Some(NEW), Some(OLD), false), exactly(NEW));
        assert_eq!(target(Some(OLD), Some(NEW), false), Target::Keep);
        assert_eq!(target(Some(OLD), Some(NEW), true), exactly(OLD));
        // The release is newer than its nightlies.
        assert_eq!(target(Some(NEW), Some("0.1.18"), false), Target::Keep);
        assert_eq!(target(Some(NEW), Some("custom"), false), Target::Keep);
    }

    #[test]
    fn reads_what_the_cli_prints() {
        assert_eq!(parse_cli(&format!("t3 v{OLD}\n")).as_deref(), Some(OLD));
        assert_eq!(parse_cli("t3 version unknown"), None);
        assert_eq!(parse_cli("t3 v1;reboot"), None);
        assert_eq!(parse_cli(""), None);
    }
}
