mod download;
mod install;

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use crate::version::Channel;

pub(crate) use download::{download, parse_integrity};
pub(crate) use install::apply;

const RELEASES_URL: &str =
    "https://api.github.com/repos/RealWhyKnot/heartwire/releases?per_page=20";
const LATEST_URL: &str = "https://api.github.com/repos/RealWhyKnot/heartwire/releases/latest";

const UNINSTALLER: &str = "Uninstall.exe";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct AppVersion {
    year: u32,
    month: u32,
    day: u32,
    revision: u32,
    stable: bool,
}

impl AppVersion {
    pub(crate) fn parse(text: &str) -> Option<AppVersion> {
        let text = text.trim();
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let (numbers, suffix) = text.split_once('-').unwrap_or((text, ""));
        let mut parts = numbers.split('.').map(|part| part.parse::<u32>().ok());
        let version = AppVersion {
            year: parts.next()??,
            month: parts.next()??,
            day: parts.next()??,
            revision: parts.next()??,
            stable: suffix.is_empty(),
        };
        parts.next().is_none().then_some(version)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Asset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

pub(crate) fn select(
    releases: &[Release],
    current: AppVersion,
    channel: Channel,
) -> Option<&Release> {
    if channel == Channel::Dev {
        return None;
    }
    let mut best: Option<(&Release, AppVersion)> = None;
    for release in releases {
        if release.draft || (channel == Channel::Release && release.prerelease) {
            continue;
        }
        let Some(version) = AppVersion::parse(&release.tag_name) else {
            continue;
        };
        if version > best.map_or(current, |entry| entry.1) {
            best = Some((release, version));
        }
    }
    best.map(|entry| entry.0)
}

pub(crate) fn rid() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "aarch64") => "win-arm64",
        ("windows", _) => "win-x64",
        ("macos", "aarch64") => "osx-arm64",
        ("macos", _) => "osx-x64",
        (_, "aarch64") => "linux-arm64",
        _ => "linux-x64",
    }
}

fn base_name(tag: &str) -> String {
    let version = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
    format!("heartwire-{version}-{}", rid())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Package {
    Archive,
    Setup,
}

impl Package {
    pub(crate) fn current() -> Package {
        let exe = std::env::current_exe().ok();
        Package::for_folder(exe.as_deref().and_then(Path::parent))
    }

    fn for_folder(dir: Option<&Path>) -> Package {
        match dir {
            Some(dir) if cfg!(windows) && dir.join(UNINSTALLER).is_file() => Package::Setup,
            _ => Package::Archive,
        }
    }

    pub(crate) fn asset(self, tag: &str) -> String {
        match self {
            Package::Archive if cfg!(windows) => format!("{}.zip", base_name(tag)),
            Package::Archive => format!("{}.tar.gz", base_name(tag)),
            Package::Setup => format!("{}-setup.exe", base_name(tag)),
        }
    }

    pub(crate) fn integrity(self, tag: &str) -> String {
        match self {
            Package::Archive => format!("{}.integrity.tsv", base_name(tag)),
            Package::Setup => format!("{}-setup.integrity.tsv", base_name(tag)),
        }
    }
}

fn agent() -> ureq::Agent {
    crate::net::agent(Duration::from_secs(60))
}

pub(crate) fn check(current: &str, channel: Channel) -> Result<Option<Release>, String> {
    let Some(current) = AppVersion::parse(current) else {
        return Ok(None);
    };
    if channel == Channel::Dev {
        return Ok(None);
    }
    let url = match channel {
        Channel::Release => LATEST_URL,
        Channel::Beta | Channel::Dev => RELEASES_URL,
    };
    let text = agent()
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| {
            format!(
                "check Heartwire releases on GitHub: {err}. Check your connection and try again."
            )
        })?
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_string()
        .map_err(|err| {
            format!(
                "read the Heartwire release list from GitHub: {err}. Try checking for updates again."
            )
        })?;
    let releases = parse_releases(&text)?;
    let Some(release) = select(&releases, current, channel) else {
        return Ok(None);
    };
    let package = Package::current();
    let has = |asset_name: String| release.assets.iter().any(|asset| asset.name == asset_name);
    Ok(
        (has(package.asset(&release.tag_name)) && has(package.integrity(&release.tag_name)))
            .then(|| release.clone()),
    )
}

fn parse_releases(text: &str) -> Result<Vec<Release>, String> {
    let parsed = if text.trim_start().starts_with('[') {
        serde_json::from_str(text)
    } else {
        serde_json::from_str(text).map(|release| vec![release])
    };
    parsed.map_err(|err| {
        format!(
            "parse the Heartwire release list from GitHub: {err}. Try checking for updates again."
        )
    })
}

fn asset_url<'rel>(release: &'rel Release, name: &str) -> Result<&'rel str, String> {
    release
        .assets
        .iter()
        .find(|asset| asset.name == name)
        .map(|asset| asset.browser_download_url.as_str())
        .ok_or_else(|| format!("release {} has no {name}", release.tag_name))
}

#[cfg(test)]
pub(crate) mod testing {
    use std::path::PathBuf;

    pub(crate) fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("heartwire-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease,
            assets: Vec::new(),
        }
    }

    #[test]
    fn versions_order_by_date_then_revision_then_stability() {
        let parse = |text| AppVersion::parse(text).unwrap();
        assert!(parse("v2026.10.9.1") > parse("v2026.10.9.0"));
        assert!(parse("2026.10.10.0") > parse("v2026.10.9.5"));
        assert!(parse("v2026.10.9.0") > parse("v2026.10.9.0-beta"));
        assert!(parse("v2026.11.1.0-beta") > parse("v2026.10.31.3"));
        assert_eq!(AppVersion::parse("dev"), None);
        assert_eq!(AppVersion::parse("v2026.10.9"), None);
        assert_eq!(AppVersion::parse("v2026.10.9.0.1"), None);
    }

    #[test]
    fn release_channel_skips_betas() {
        let list = vec![
            release("v2026.10.12.0-beta", true),
            release("v2026.10.11.0", false),
            release("v2026.10.8.0", false),
        ];
        let current = AppVersion::parse("v2026.10.9.0").unwrap();
        assert_eq!(
            select(&list, current, Channel::Release).unwrap().tag_name,
            "v2026.10.11.0"
        );
        assert_eq!(
            select(&list, current, Channel::Beta).unwrap().tag_name,
            "v2026.10.12.0-beta"
        );
        assert!(select(&list, current, Channel::Dev).is_none());
        let newest = AppVersion::parse("v2026.10.12.0").unwrap();
        assert!(select(&list, newest, Channel::Beta).is_none());
    }

    #[test]
    fn a_list_and_the_latest_release_both_parse() {
        let many = parse_releases(
            r#"[{"tag_name":"v2026.10.12.0-beta","prerelease":true},{"tag_name":"v2026.10.11.0"}]"#,
        )
        .unwrap();
        assert_eq!(many.len(), 2);
        assert!(many[0].prerelease);
        let one = parse_releases(r#"{"tag_name":"v2026.10.11.0","draft":false,"prerelease":false,"assets":[{"name":"a.zip","browser_download_url":"https://x/a.zip"}]}"#).unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].tag_name, "v2026.10.11.0");
        assert_eq!(one[0].assets[0].name, "a.zip");
        assert!(parse_releases(r#"{"message":"Not Found"}"#).is_err());
    }

    #[test]
    fn drafts_are_ignored() {
        let mut draft = release("v2027.1.1.0", false);
        draft.draft = true;
        let current = AppVersion::parse("v2026.1.1.0").unwrap();
        assert!(select(&[draft], current, Channel::Release).is_none());
    }

    #[test]
    fn asset_names_follow_the_rid() {
        let name = Package::Archive.asset("v2026.10.9.0");
        assert!(name.starts_with("heartwire-2026.10.9.0-"));
        assert!(name.ends_with(if cfg!(windows) { ".zip" } else { ".tar.gz" }));
        assert_eq!(
            Package::Archive.integrity("v2026.10.9.0-beta"),
            format!("heartwire-2026.10.9.0-beta-{}.integrity.tsv", rid())
        );
        assert_eq!(
            Package::Setup.asset("v2026.10.9.0"),
            format!("heartwire-2026.10.9.0-{}-setup.exe", rid())
        );
        assert_eq!(
            Package::Setup.integrity("v2026.10.9.0-beta"),
            format!("heartwire-2026.10.9.0-beta-{}-setup.integrity.tsv", rid())
        );
    }

    #[test]
    fn an_uninstaller_beside_the_exe_means_the_setup_updates_it() {
        let dir = testing::scratch("package");
        assert_eq!(Package::for_folder(Some(&dir)), Package::Archive);
        assert_eq!(Package::for_folder(None), Package::Archive);
        std::fs::write(dir.join(UNINSTALLER), b"").unwrap();
        let expected = if cfg!(windows) {
            Package::Setup
        } else {
            Package::Archive
        };
        assert_eq!(Package::for_folder(Some(&dir)), expected);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
