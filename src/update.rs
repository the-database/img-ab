//! Self-update from GitHub releases, as in yosh: a check at startup, and when a
//! newer release exists the app offers to download its executable and replace
//! the running one in place. No admin rights are needed, and it works for the
//! installed copy and the portable one alike.

use std::time::Duration;

const REPO_URL: &str = "https://github.com/the-database/img-ab";

/// The release asset with this platform's bare executable.
#[cfg(windows)]
const ASSET: &str = "img-ab-windows-x64.exe";
#[cfg(not(windows))]
const ASSET: &str = "img-ab-linux-x64";

const UA: &str = concat!("img-ab/", env!("CARGO_PKG_VERSION"));

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug)]
pub struct Update {
    pub version: String,
    pub download_url: String,
}

/// Where releases are looked up. `IMG_AB_UPDATE_URL` points the check at
/// another server, for testing the update flow.
fn repo_url() -> String {
    std::env::var("IMG_AB_UPDATE_URL").unwrap_or_else(|_| REPO_URL.to_string())
}

fn agent(timeout: u64) -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(timeout))).build().into()
}

/// The latest release, if it is newer than this build. Blocking: call it on a
/// background thread. `Ok(None)` when already up to date.
///
/// Not through the REST API, which allows 60 unauthenticated requests an hour
/// per IP address: the tag comes from the `/releases/latest` redirect to
/// `.../releases/tag/<tag>`, and the asset from its download URL.
pub fn check() -> Result<Option<Update>, String> {
    let repo = repo_url();
    let agent = agent(10);
    let page = agent.head(&format!("{repo}/releases/latest")).header("User-Agent", UA).call().map_err(|e| e.to_string())?;
    let Some(tag) = tag_from_release_url(&ureq::ResponseExt::get_uri(&page).to_string()) else {
        return Ok(None); // no release yet
    };
    let latest = tag.trim_start_matches('v').to_string();
    if !newer(&latest, VERSION) {
        return Ok(None);
    }
    let download_url = format!("{repo}/releases/download/{tag}/{ASSET}");
    // A release without this platform's executable (the old Electron releases,
    // say) offers nothing.
    if agent.head(&download_url).header("User-Agent", UA).call().is_err() {
        return Ok(None);
    }
    Ok(Some(Update { version: latest, download_url }))
}

/// The tag in a release page's URL (`<repo>/releases/tag/<tag>`).
fn tag_from_release_url(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("/releases/tag/")?;
    let tag = rest.split(['?', '#', '/']).next()?;
    (!tag.is_empty()).then(|| tag.to_string())
}

/// Download the new executable and put it in place of the running one.
/// Blocking: call it on a background thread. Afterwards the caller restarts.
pub fn apply(update: &Update) -> Result<(), String> {
    let mut reader = agent(600)
        .get(&update.download_url)
        .header("User-Agent", UA)
        .call()
        .map_err(|e| e.to_string())?
        .into_body()
        .into_reader();
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // Next to the exe, so the final rename never crosses drives.
    let tmp = exe.with_file_name(".img-ab-update.tmp");
    let result = (|| {
        {
            let mut f = std::fs::File::create(&tmp).map_err(|e| format!("can't write next to img-ab: {e}"))?;
            std::io::copy(&mut reader, &mut f).map_err(|e| e.to_string())?;
        }
        // An error page served with 200 OK must never replace the program.
        if !is_executable(&tmp) {
            return Err("the download was not a program".to_string());
        }
        self_replace::self_replace(&tmp).map_err(|e| e.to_string())
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

/// `MZ` (PE) on Windows, the ELF magic elsewhere.
fn is_executable(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 4];
    let ok = std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok();
    if cfg!(windows) { ok && head[..2] == *b"MZ" } else { ok && head == [0x7F, b'E', b'L', b'F'] }
}

/// `a > b` for dotted numeric versions; each part is read up to its first
/// non-digit, so "0.2.0-rc1" counts as 0.2.0.
fn newer(a: &str, b: &str) -> bool {
    fn parts(s: &str) -> Vec<u64> {
        s.split('.').map(|p| p.chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0)).collect()
    }
    parts(a) > parts(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_from_the_latest_release_redirect() {
        let t = |u| tag_from_release_url(u);
        assert_eq!(t("https://github.com/the-database/img-ab/releases/tag/v0.1.0").as_deref(), Some("v0.1.0"));
        assert_eq!(t("https://github.com/the-database/img-ab/releases/tag/v0.1.0/").as_deref(), Some("v0.1.0"));
        assert_eq!(t("https://github.com/the-database/img-ab/releases/tag/v1.2.3?x=1").as_deref(), Some("v1.2.3"));
        assert_eq!(t("https://github.com/the-database/img-ab/releases"), None);
    }

    #[test]
    fn versions() {
        assert!(newer("0.1.0", "0.0.17"));
        assert!(newer("0.1.10", "0.1.9"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.0.17", "0.1.0"));
        assert!(newer("0.2.0-rc1", "0.1.9"));
    }
}
