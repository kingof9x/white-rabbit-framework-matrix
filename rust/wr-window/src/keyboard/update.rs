//! Downloads the newest keyboard and macropad firmware from the keyboard repository
//! (kingof9x/framework-16-keyboard-customization), for the Firmware page's "Update firmware".
//!
//! The keyboard repository rebuilds its firmware after every merge and puts it in a pre-release
//! called `firmware-latest`, so this gets the firmware built from the newest code without anyone
//! making a numbered release. The newest numbered release is checked too, and whichever file has
//! the higher build number is used (see `latest_asset` for why).
//!
//! Who calls it and where it runs: `flash::run` (on the flashing thread) calls `latest_asset` to get
//! the file it will copy to the device, and the Firmware page's "Check for updates" button calls
//! `newest` for both devices on a short-lived background thread, then `compare` on the UI thread to
//! word the answer. Nothing here touches the devices or the disk; it only talks HTTPS to GitHub's
//! public REST API (no sign-in, so it is subject to GitHub's anonymous rate limit of about 60
//! requests an hour per address).
//!
//! The network code only exists in the Windows build (it uses the app's native-TLS HTTPS client from
//! `pages::updates::agent`). Elsewhere `latest_asset` returns an error, so tests and screenshots never
//! go online. `pick` and `compare` are plain functions so the tests below can run anywhere.

#[cfg(windows)]
use serde_json::Value;
use wr_keyboard::protocol::FirmwareBuild;

/// Where the keyboard and macropad firmware is built.
#[cfg_attr(not(windows), allow(dead_code))]
pub const REPO: &str = "kingof9x/framework-16-keyboard-customization";

/// The pre-release that always holds the firmware built from the newest code.
#[cfg_attr(not(windows), allow(dead_code))]
pub const NEWEST_TAG: &str = "firmware-latest";

/// From a GitHub release: what to call it ("version 2.0", or the newest build's title) and the
/// download link of its file called `file`.
///
/// `release` is one release object as GitHub's REST API returns it (`tag_name`, `name`, `assets` with
/// `name` and `browser_download_url`). Missing fields are treated as empty text rather than errors.
/// The error case is only "this release has no file with exactly that name", worded for the page.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn pick(release: &serde_json::Value, file: &str) -> Result<(String, String), String> {
    let tag = release.get("tag_name").and_then(|v| v.as_str()).unwrap_or("");
    let name = release.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
    // The rolling pre-release is titled like "Newest firmware (2026-11-23, abc1234)" (date and commit),
    // which reads well mid-sentence once lowered and given "the". Numbered releases are tagged "v2.0".
    let label = if tag == NEWEST_TAG {
        if name.is_empty() {
            "the newest firmware".to_string()
        } else {
            name.to_lowercase().replacen("newest", "the newest", 1)
        }
    } else {
        format!("version {}", tag.trim_start_matches('v'))
    };
    // Find the asset whose file name matches exactly (keyboard and macropad files sit side by side in
    // the same release, so a loose match could pick the wrong device's firmware).
    let url = release
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|a| a.iter().find(|x| x.get("name").and_then(|n| n.as_str()) == Some(file)))
        .and_then(|a| a.get("browser_download_url").and_then(|u| u.as_str()))
        .map(String::from)
        .ok_or_else(|| format!("GitHub has no {file} in {label}."))?;
    Ok((label, url))
}

/// The release at `releases/<which>` on GitHub, or None when there isn't one.
///
/// `which` is "latest" (GitHub's newest non-pre-release) or "tags/<tag>". A 404 means "no such
/// release" and is not an error; any other failure (no network, timeout after 15 s, bad JSON) is
/// returned as a sentence the page can show. Blocks the calling thread, so never call it on the UI
/// thread.
#[cfg(windows)]
fn release(which: &str) -> Result<Option<Value>, String> {
    use std::time::Duration;
    let url = format!("https://api.github.com/repos/{REPO}/releases/{which}");
    match crate::pages::updates::agent(Duration::from_secs(15))
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        // GitHub's API refuses requests without a User-Agent; a fixed product name is enough.
        .header("User-Agent", "WhiteRabbit")
        .call()
    {
        Ok(mut reply) => {
            reply.body_mut().read_json().map(Some).map_err(|e| format!("Couldn't read GitHub's answer: {e}"))
        }
        Err(ureq::Error::StatusCode(404)) => Ok(None),
        Err(e) => Err(format!("Couldn't reach GitHub: {e}")),
    }
}

/// What the newest firmware is called ("the newest firmware build 54 (2026-11-23, abc1234)" or
/// "version 2.1") and its file called `file` (a device's firmware).
///
/// Looks in both places firmware is published: the rolling `firmware-latest` pre-release and the
/// newest numbered release. Both files are downloaded and the one with the higher build number
/// (read from inside the file) wins; on a tie the pre-release wins. Both are checked because the
/// pre-release can hold firmware older than the numbered release (on 2026-11-24 a re-run of an old
/// build put firmware from before build numbers there, while version 2.1 had build 53), and then
/// installing it made the Firmware page say "an older build from before build numbers" for good.
/// A place that has no release or no such file is skipped; if neither has one, that is the error.
#[cfg(windows)]
pub fn latest_asset(file: &str) -> Result<(String, Vec<u8>), String> {
    let mut found = Vec::new();
    let mut first_error = None;
    for which in [format!("tags/{NEWEST_TAG}"), "latest".to_string()] {
        // A network error on one place is kept and the other place is still tried.
        match release(&which).and_then(|r| r.map(|r| download(&r, file)).transpose()) {
            Ok(Some(got)) => found.push(got),
            Ok(None) => {}
            Err(e) => {
                wr_core::info!("Keyboard firmware: {which}: {e}");
                first_error.get_or_insert(e);
            }
        }
    }
    best(found)
        .ok_or_else(|| first_error.unwrap_or_else(|| "No keyboard firmware has been built on GitHub yet.".into()))
}

/// Downloads `release`'s file called `file`: its label (from `pick`) and its bytes.
#[cfg(windows)]
fn download(release: &Value, file: &str) -> Result<(String, Vec<u8>), String> {
    use std::time::Duration;
    // Find the file's link, then download it. GitHub answers that link with a redirect to its file
    // store, which the client follows. 60 s allows for a slow connection; a .uf2 is a few hundred KB.
    let (label, url) = pick(release, file)?;
    let mut reply = crate::pages::updates::agent(Duration::from_secs(60))
        .get(&url)
        .header("User-Agent", "WhiteRabbit")
        .call()
        .map_err(|e| format!("Download failed: {e}"))?;
    let data = reply
        .body_mut()
        .with_config()
        // Refuse anything over 16 MiB: the RP2040 can address at most 16 MiB of flash, so a bigger reply
        // cannot be firmware and would only waste memory.
        .limit(16 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| format!("Download failed: {e}"))?;
    Ok((label, data))
}

/// How a firmware file ranks when choosing what to install: a numbered build by its number, above a
/// test build, above a file without a number (firmware from before build numbers).
fn rank(build: Option<FirmwareBuild>) -> u32 {
    match build {
        Some(FirmwareBuild::Build(n)) => n as u32 + 2,
        Some(FirmwareBuild::Test) => 1,
        Some(FirmwareBuild::Older) | None => 0,
    }
}

/// The downloaded file with the highest build number (the first one on a tie), or None if empty.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn best(found: Vec<(String, Vec<u8>)>) -> Option<(String, Vec<u8>)> {
    let mut best: Option<(u32, (String, Vec<u8>))> = None;
    for f in found {
        let r = rank(super::flash::uf2_build(&f.1));
        if best.as_ref().is_none_or(|(b, _)| r > *b) {
            best = Some((r, f));
        }
    }
    best.map(|(_, f)| f)
}

/// The newest firmware for a device on GitHub: what it is called, and its build number when the
/// file has one.
///
/// Cloned and passed from the checking thread to the UI thread through the keyboard state's inbox.
#[derive(Debug, Clone, PartialEq)]
pub struct Newest {
    /// The name for sentences, from `pick` (e.g. "the newest firmware (2026-11-23, abc1234)").
    pub label: String,
    /// The build number read out of the downloaded file; None if the file carries no number.
    pub build: Option<FirmwareBuild>,
}

/// Looks up the newest firmware for `kind` (downloads its small .uf2 file to read the build).
///
/// This downloads the whole file (there is no separate "version" endpoint): the build number is a
/// marker (`F16FW-BUILD` plus two bytes) inside the firmware image, found by `flash::uf2_build`.
/// Blocking; called on a background thread. Errors are the network messages from `latest_asset`.
pub fn newest(kind: wr_keyboard::protocol::DeviceKind) -> Result<Newest, String> {
    let (label, data) = latest_asset(super::flash::release_file(kind))?;
    Ok(Newest { label, build: super::flash::uf2_build(&data) })
}

/// What the Firmware page says about a device after a check, and whether the newest firmware is
/// newer than what it has. `installed` is None for a device without this app's firmware.
///
/// The bool is "offer the update". The rules, in the order the arms below are tried: a numbered
/// build at least as new as GitHub's is up to date; an older numbered build is offered the update;
/// a test build (made from a pull request, number 0) is left alone, since "newer" can't be judged;
/// firmware without a number, or Framework's own firmware (`installed` None), is offered the newest
/// numbered build; and if GitHub's file has no number either, nothing is claimed either way.
pub fn compare(installed: Option<FirmwareBuild>, newest: &Newest) -> (String, bool) {
    use FirmwareBuild::*;
    match (installed, newest.build) {
        (Some(Build(n)), Some(Build(m))) if n >= m => (format!("Up to date: build {n} is the newest."), false),
        (Some(Build(n)), Some(Build(m))) => (format!("Build {m} is available (you have build {n})."), true),
        (Some(Test), Some(Build(m))) => {
            (format!("You have a test build. The newest is build {m}: update to go back to it."), false)
        }
        (_, Some(Build(m))) => (format!("Build {m} is available."), true),
        _ => (format!("The newest firmware on GitHub is {}.", newest.label), false),
    }
}

/// Away from Windows there is no HTTPS client in this build, so the download always fails politely.
#[cfg(not(windows))]
pub fn latest_asset(_file: &str) -> Result<(String, Vec<u8>), String> {
    Err("Firmware is downloaded in the Windows app.".into())
}

/// Tests for naming releases and comparing build numbers; they use hand-made JSON, not the network.
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The rolling pre-release takes its label from its title ("the newest …") and the exact asset's link.
    #[test]
    fn newest_build_is_named_by_its_title() {
        let r = json!({"tag_name": "firmware-latest", "name": "Newest firmware (2026-11-23, abc1234)",
            "assets": [{"name": "framework_ansi_f16custom.uf2", "browser_download_url": "https://e/a.uf2"}]});
        let (label, url) = pick(&r, "framework_ansi_f16custom.uf2").unwrap();
        assert_eq!(label, "the newest firmware (2026-11-23, abc1234)");
        assert_eq!(url, "https://e/a.uf2");
    }

    /// Every row of `compare`'s rules: older, equal and newer numbered builds, unnumbered and Framework
    /// firmware, a test build, and a GitHub file without a number; plus the exact sentence for one case.
    #[test]
    fn compares_builds() {
        let newest = |b| Newest { label: "x".into(), build: b };
        let b14 = newest(Some(FirmwareBuild::Build(14)));
        assert!(compare(Some(FirmwareBuild::Build(12)), &b14).1);
        assert!(!compare(Some(FirmwareBuild::Build(14)), &b14).1);
        assert!(!compare(Some(FirmwareBuild::Build(15)), &b14).1);
        assert!(compare(Some(FirmwareBuild::Older), &b14).1);
        assert!(compare(None, &b14).1, "Framework's own firmware: offer ours");
        assert!(!compare(Some(FirmwareBuild::Test), &b14).1, "a test build is left alone");
        assert!(!compare(Some(FirmwareBuild::Older), &newest(None)).1, "no number: can't tell");
        assert_eq!(compare(Some(FirmwareBuild::Build(12)), &b14).0, "Build 14 is available (you have build 12).");
    }

    /// The newer file wins wherever it is published: a numbered release beats a pre-release without a
    /// build number (what happened on 2026-11-24), a higher build beats a lower one, a tie keeps the first.
    #[test]
    fn picks_the_highest_build() {
        let uf2 = |build: Option<u16>| {
            let mut p = vec![0u8; 40];
            if let Some(n) = build {
                p.extend(b"F16FW-BUILD");
                p.extend(n.to_le_bytes());
            }
            super::super::flash::test_uf2(&p, super::super::flash::RP2040_FAMILY)
        };
        let f = |label: &str, b| (label.to_string(), uf2(b));
        assert_eq!(best(vec![f("latest", None), f("v2.1", Some(53))]).unwrap().0, "v2.1");
        assert_eq!(best(vec![f("latest", Some(54)), f("v2.1", Some(53))]).unwrap().0, "latest");
        assert_eq!(best(vec![f("latest", Some(53)), f("v2.1", Some(53))]).unwrap().0, "latest");
        assert_eq!(best(vec![f("latest", None), f("v2.0", None)]).unwrap().0, "latest");
        assert_eq!(best(vec![f("latest", Some(0)), f("v2.0", None)]).unwrap().0, "latest", "test build over none");
        assert!(best(vec![]).is_none());
    }

    /// A numbered release is called "version X" (the "v" is dropped), and only an exactly named file counts.
    #[test]
    fn numbered_release_is_named_by_its_version() {
        let r = json!({"tag_name": "v2.0", "assets": [
            {"name": "framework_macropad_f16custom.uf2", "browser_download_url": "https://e/m.uf2"}]});
        assert_eq!(pick(&r, "framework_macropad_f16custom.uf2").unwrap().0, "version 2.0");
        assert!(pick(&r, "framework_ansi_f16custom.uf2").is_err(), "only the exact file counts");
    }
}
