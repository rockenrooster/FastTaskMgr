//! Signed updates from GitHub Releases.
//!
//! This app has its own release channel: releases tagged `rust-v0.2.0.0`, built from master.
//! The updater finds them by that tag prefix, not through the repository's latest release,
//! although the newest of them is the latest release. The .NET FastTaskMgr, which can be
//! installed beside it, follows the latest release and accepts only its own `v…` releases
//! (the last is `v0.1.0.47`); those are never offered here.
//!
//! The trust boundary is the signed manifest, not the release host: a release offers an
//! installer, a small JSON manifest (version, URL, size, SHA-256) and a signature over the
//! exact manifest bytes. Nothing is enabled unless the signature verifies against the key
//! compiled into the app and the manifest agrees with the release, and the installer's size
//! and hash are checked while downloading and again before it runs. Both apps' manifests are
//! signed with the same key, so the manifest's tag and asset name keep one channel's signed
//! manifest from being accepted as the other's.

pub mod crypto;
pub mod http;

use std::fmt;
use std::fs;
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

use crate::settings::data_dir;
use crate::win::shell::shell_execute;
use crate::{Error, PRODUCT_ID, PRODUCT_NAME, Result};

const REPOSITORY_OWNER: &str = "rockenrooster";
const REPOSITORY_NAME: &str = "FastTaskMgr";
const RELEASE_TAG_PREFIX: &str = "rust-v";
/// Tags tried, newest first, when the newest has no published release yet (CI is still
/// building it, or it is a draft or prerelease).
const RELEASE_LOOKUPS: usize = 3;
const SETUP_ASSET_NAME: &str = "FastTaskMgrRust-Setup.exe";
const MANIFEST_ASSET_NAME: &str = "FastTaskMgrRust-Setup.exe.manifest.json";
const MANIFEST_SIGNATURE_ASSET_NAME: &str = "FastTaskMgrRust-Setup.exe.manifest.sig";
const INSTALLER_ARGUMENTS: &str = "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS";
const SMALL_RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(30 * 60);
/// A check that has not answered by now is given up, so another one can be started (a server
/// that sends its headers byte by byte is not caught by any WinHTTP timeout).
const CHECK_LIMIT: Duration = Duration::from_secs(5 * 60);
/// Updates are looked for once a day. In seconds.
const CHECK_INTERVAL: u64 = 24 * 3600;

/// The key release manifests are signed with. The private half exists only in CI.
pub const PUBLIC_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----
MIIBojANBgkqhkiG9w0BAQEFAAOCAY8AMIIBigKCAYEAuFaMtuK5tP7gkjwyX268
xdRnbQQqoz72C1Ku+AZFy6EJFgUL+wG5GNK94yxTYZHQQerv0vsFs4UewSWRZweK
xDszdBe0fqeaokFpILZydQu34S5mox1QIMvBoXlosB8Hjr5XDalOURIZR1Fc0KoG
MZkEYMGI3NRvyTYmmJlf5GHsBBGxGrYfKF5UhydcdbkKEkjjNaCl9h/z+bkN4J0B
yQPDw2DVQ/gQAN/UFWG76NXoqMnuCgX+mwLcqwsEWoucF73P/C3ljdwpYaDrt7aL
ryHmcLKBXTvrTJCSc7KH7A8ePQkj+FKQKcDew7GsNDq/370MKwJafxFffOCercCo
rhEnSvXTXXYRjlBO2m1BV15ZXYBQJfpyQ2l9ceAY1o2fMNUazV1SWcgQQNqqAYHr
uTsnUzIQyMMGElp2CcJeRjIlY8fKnnJ3lPFJuojEf+/X2evQBH1yjl3uoNU7RU9l
yIl3oxgDNpbguHm2PrXeJU1Lu8cGo2blEThZKPXiSrvxAgMBAAE=
-----END PUBLIC KEY-----";

/// A four-part version, as release tags use (`vX.Y.Z.W`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub struct Version(pub [u32; 4]);

impl Version {
    /// Parses "1.2", "1.2.3" or "1.2.3.4", with an optional leading "v". Missing parts are zero.
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.trim();
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let mut parts = [0u32; 4];
        let mut count = 0;
        for part in text.split('.') {
            if count == 4 {
                return None;
            }
            let part = part.trim();
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            parts[count] = part.parse::<u32>().ok().filter(|value| *value <= i32::MAX as u32)?;
            count += 1;
        }
        (count >= 2).then_some(Version(parts))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}.{}", self.0[0], self.0[1], self.0[2], self.0[3])
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpdateCheckResult {
    pub current_version: Version,
    pub latest_version: Option<Version>,
    pub latest_version_text: String,
    pub is_update_available: bool,
    /// A newer, trusted installer exists.
    pub can_download: bool,
    /// The latest installer is trusted and not older than this build. Lets a portable copy
    /// install itself when it is already current, but never offers a downgrade.
    pub can_install: bool,
    pub release_url: Option<String>,
    pub asset_name: Option<String>,
    pub download_url: Option<String>,
    pub asset_size_bytes: i64,
    pub asset_sha256: Option<String>,
    pub message: String,
}

impl UpdateCheckResult {
    fn without_release(current_version: Version, latest_version_text: &str, message: String) -> Self {
        Self {
            current_version,
            latest_version: None,
            latest_version_text: latest_version_text.to_string(),
            is_update_available: false,
            can_download: false,
            can_install: false,
            release_url: None,
            asset_name: None,
            download_url: None,
            asset_size_bytes: 0,
            asset_sha256: None,
            message,
        }
    }

    fn not_found(current_version: Version) -> Self {
        Self::without_release(current_version, "No release", format!("No {PRODUCT_NAME} release was found."))
    }

    fn error(current_version: Version, message: String) -> Self {
        Self::without_release(current_version, "Unknown", message)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateManifest {
    #[serde(default)]
    schema_version: i64,
    #[serde(default)]
    version: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    asset_name: String,
    #[serde(default)]
    download_url: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    size_bytes: i64,
    #[serde(default)]
    created_utc: String,
}

#[derive(Debug, Deserialize)]
struct GitRef {
    #[serde(rename = "ref", default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    #[serde(default)]
    tag_name: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Option<Vec<GitHubAsset>>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    browser_download_url: String,
    #[serde(default)]
    size: i64,
}

/// Where release metadata comes from. The real one is HTTPS; tests substitute fixtures.
pub trait Fetch {
    /// Status code and body of a GET.
    fn get(&self, url: &str) -> Result<(u32, Vec<u8>)>;
}

impl Fetch for http::Client {
    fn get(&self, url: &str) -> Result<(u32, Vec<u8>)> {
        self.get_bytes(url, Some("application/vnd.github+json"), SMALL_RESPONSE_LIMIT)
    }
}

/// The tags of this app's releases: names and commit ids only, a few hundred bytes, where the
/// release list would carry every release's notes and assets.
pub fn release_tags_api() -> String {
    format!("https://api.github.com/repos/{REPOSITORY_OWNER}/{REPOSITORY_NAME}/git/matching-refs/tags/{RELEASE_TAG_PREFIX}")
}

pub fn release_api(tag: &str) -> String {
    format!("https://api.github.com/repos/{REPOSITORY_OWNER}/{REPOSITORY_NAME}/releases/tags/{tag}")
}

/// The version a release tag of this app names: 0.2.0.0 for `rust-v0.2.0.0`. The .NET app's
/// tags (`v0.1.0.46`) name none.
pub fn tag_version(tag: &str) -> Option<Version> {
    tag.strip_prefix(RELEASE_TAG_PREFIX).filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit())).and_then(Version::parse)
}

/// Finds this app's newest published release and decides what, if anything, may be installed.
pub fn check_release(fetch: &dyn Fetch, current: Version, public_key_pem: &str) -> UpdateCheckResult {
    let fail = |message: String| UpdateCheckResult::error(current, format!("Update check failed: {message}"));
    // The body of a successful response; None for 404.
    let get = |url: &str| match fetch.get(url) {
        Ok((404, _)) => Ok(None),
        Ok((status, body)) if (200..300).contains(&status) => Ok(Some(body)),
        Ok((status, _)) => Err(format!("the release server answered with status {status}.")),
        Err(error) => Err(error.message),
    };

    let refs: Vec<GitRef> = match get(&release_tags_api()) {
        Ok(Some(body)) => match serde_json::from_slice(&body) {
            Ok(refs) => refs,
            Err(error) => return fail(error.to_string()),
        },
        Ok(None) => return UpdateCheckResult::not_found(current),
        Err(message) => return fail(message),
    };
    let mut tags: Vec<(Version, &str)> = refs
        .iter()
        .filter_map(|git_ref| {
            let tag = git_ref.name.strip_prefix("refs/tags/")?;
            Some((tag_version(tag)?, tag))
        })
        .collect();
    tags.sort_unstable_by(|left, right| right.0.cmp(&left.0));

    let mut found = None;
    for (version, tag) in tags.into_iter().take(RELEASE_LOOKUPS) {
        let release: GitHubRelease = match get(&release_api(tag)) {
            Ok(Some(body)) => match serde_json::from_slice(&body) {
                Ok(release) => release,
                Err(error) => return fail(error.to_string()),
            },
            // Tagged but not published yet.
            Ok(None) => continue,
            Err(message) => return fail(message),
        };
        if !release.draft && !release.prerelease && release.tag_name.as_deref() == Some(tag) {
            found = Some((version, tag.to_string(), release));
            break;
        }
    }
    let Some((latest, tag, release)) = found else {
        return UpdateCheckResult::not_found(current);
    };

    let assets = release.assets.unwrap_or_default();
    let select = |name: &str| assets.iter().find(|asset| asset.name.eq_ignore_ascii_case(name));
    let (setup, manifest_asset, signature_asset) = (select(SETUP_ASSET_NAME), select(MANIFEST_ASSET_NAME), select(MANIFEST_SIGNATURE_ASSET_NAME));

    let is_update_available = latest > current;
    let mut result = UpdateCheckResult {
        current_version: current,
        latest_version: Some(latest),
        latest_version_text: format!("v{latest}"),
        is_update_available,
        can_download: false,
        can_install: false,
        release_url: release.html_url,
        asset_name: setup.map(|asset| asset.name.clone()),
        download_url: None,
        asset_size_bytes: setup.map_or(0, |asset| asset.size),
        asset_sha256: None,
        message: format!("{PRODUCT_NAME} is up to date."),
    };

    match (setup, manifest_asset, signature_asset) {
        (Some(setup), Some(manifest_asset), Some(signature_asset)) => {
            match trusted_manifest(fetch, manifest_asset, signature_asset, &tag, latest, setup, public_key_pem) {
                Ok(manifest) => {
                    result.asset_sha256 = Some(manifest.sha256.trim().to_lowercase());
                    result.download_url = Some(manifest.download_url);
                    result.asset_size_bytes = manifest.size_bytes;
                    result.can_install = latest >= current;
                    result.can_download = is_update_available;
                    if is_update_available {
                        result.message = "Update available.".into();
                    }
                }
                // Fail closed: a newer release with untrusted metadata is reported, not offered.
                Err(reason) if is_update_available => result.message = format!("Update found, but manifest validation failed: {reason}."),
                Err(_) => {}
            }
        }
        _ if is_update_available => result.message = "Update found, but signed update assets are missing.".into(),
        _ => {}
    }
    result
}

fn trusted_manifest(
    fetch: &dyn Fetch,
    manifest_asset: &GitHubAsset,
    signature_asset: &GitHubAsset,
    release_tag: &str,
    release_version: Version,
    setup: &GitHubAsset,
    public_key_pem: &str,
) -> std::result::Result<UpdateManifest, String> {
    let download = |url: &str| match fetch.get(url) {
        Ok((status, body)) if (200..300).contains(&status) => Ok(body),
        Ok((status, _)) => Err(format!("the release server answered with status {status}")),
        Err(error) => Err(error.message),
    };
    let manifest_bytes = download(&manifest_asset.browser_download_url)?;
    let signature = download(&signature_asset.browser_download_url)?;
    // The signature is checked before a single manifest value is trusted.
    if !crypto::verify_manifest_signature(&manifest_bytes, &signature, public_key_pem) {
        return Err("manifest signature is invalid".into());
    }

    let manifest: UpdateManifest = serde_json::from_slice(&manifest_bytes).map_err(|_| "manifest is empty".to_string())?;
    validate_manifest(&manifest, release_tag, release_version, setup)?;
    Ok(manifest)
}

fn validate_manifest(manifest: &UpdateManifest, release_tag: &str, release_version: Version, setup: &GitHubAsset) -> std::result::Result<(), String> {
    if manifest.schema_version != 1 {
        return Err("manifest schema version is unsupported".into());
    }
    if manifest.tag != release_tag {
        return Err("manifest tag does not match release tag".into());
    }
    if Version::parse(&manifest.version) != Some(release_version) {
        return Err("manifest version does not match release version".into());
    }
    if manifest.asset_name != SETUP_ASSET_NAME {
        return Err("manifest asset name is invalid".into());
    }
    if manifest.size_bytes <= 0 || manifest.size_bytes != setup.size {
        return Err("manifest size does not match release asset".into());
    }
    if !is_sha256_hex(manifest.sha256.trim()) {
        return Err("manifest SHA-256 is invalid".into());
    }
    if !looks_like_timestamp(&manifest.created_utc) {
        return Err("manifest createdUtc is invalid".into());
    }
    if manifest.download_url != setup.browser_download_url || !is_expected_download_url(&manifest.download_url, release_tag) {
        return Err("manifest download URL is invalid".into());
    }
    Ok(())
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The installer must come from this project's own release, over HTTPS.
fn is_expected_download_url(url: &str, release_tag: &str) -> bool {
    let expected = format!("github.com/{REPOSITORY_OWNER}/{REPOSITORY_NAME}/releases/download/{release_tag}/{SETUP_ASSET_NAME}");
    let Some(rest) = url.get(..8).filter(|scheme| scheme.eq_ignore_ascii_case("https://")).map(|_| &url[8..]) else {
        return false;
    };
    match rest.split_once('/') {
        Some((host, path)) => host.eq_ignore_ascii_case("github.com") && expected.split_once('/').is_some_and(|(_, expected_path)| path == expected_path),
        None => false,
    }
}

/// Accepts ISO 8601 date-times such as `2026-06-29T00:00:00.0000000Z`.
fn looks_like_timestamp(text: &str) -> bool {
    let bytes = text.trim().as_bytes();
    let digits = |range: std::ops::Range<usize>| bytes.get(range).is_some_and(|part| part.iter().all(u8::is_ascii_digit));
    let is = |index: usize, expected: &[u8]| bytes.get(index).is_some_and(|byte| expected.contains(byte));
    if !(digits(0..4) && is(4, b"-") && digits(5..7) && is(7, b"-") && digits(8..10) && is(10, b"Tt ") && digits(11..13) && is(13, b":") && digits(14..16)) {
        return false;
    }

    let number = |range: std::ops::Range<usize>| std::str::from_utf8(&bytes[range]).ok().and_then(|part| part.parse::<u32>().ok()).unwrap_or(u32::MAX);
    if !(1..=12).contains(&number(5..7)) || !(1..=31).contains(&number(8..10)) || number(11..13) > 23 || number(14..16) > 59 {
        return false;
    }

    // Optional seconds, fraction and zone.
    let mut index = 16;
    if is(index, b":") {
        if !digits(index + 1..index + 3) || number(index + 1..index + 3) > 59 {
            return false;
        }
        index += 3;
        if is(index, b".") {
            index += 1;
            let start = index;
            while is(index, b"0123456789") {
                index += 1;
            }
            if index == start {
                return false;
            }
        }
    }
    match &bytes[index.min(bytes.len())..] {
        [] | [b'Z' | b'z'] => true,
        [b'+' | b'-', zone @ ..] => zone.len() == 5 && zone[2] == b':' && zone[..2].iter().chain(&zone[3..]).all(u8::is_ascii_digit),
        _ => false,
    }
}

impl State {
    fn is_checking(&self) -> bool {
        self.checking.is_some_and(|since| since.elapsed() < CHECK_LIMIT)
    }
}

#[derive(Default)]
struct State {
    checking: Option<Instant>,
    downloading: bool,
    download_progress: f64,
    /// With the Unix time it is from.
    last_check: Option<(u64, Arc<UpdateCheckResult>)>,
}

pub fn unix_time() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs())
}

/// Whether a check that finished at `last` (Unix time) is a day old. One in the future was made
/// before the clock was set back.
pub fn is_check_due(last: u64, now: u64) -> bool {
    now.checked_sub(last).is_none_or(|seconds| seconds >= CHECK_INTERVAL)
}

type StatusCallback = Box<dyn Fn() + Send + Sync>;

/// Owns the update state; the UI only renders it. Checks and downloads block, so callers
/// run them off the UI thread and listen for status changes.
pub struct UpdateService {
    current_version: Version,
    state: Mutex<State>,
    on_status_changed: Mutex<Option<StatusCallback>>,
}

impl UpdateService {
    pub fn new(current_version: Version) -> Self {
        Self { current_version, state: Mutex::new(State::default()), on_status_changed: Mutex::new(None) }
    }

    /// Called (on whichever thread made the change) when any state below changes.
    pub fn set_status_callback(&self, callback: impl Fn() + Send + Sync + 'static) {
        if let Ok(mut slot) = self.on_status_changed.lock() {
            *slot = Some(Box::new(callback));
        }
    }

    pub fn current_version(&self) -> Version {
        self.current_version
    }

    pub fn last_result(&self) -> Option<Arc<UpdateCheckResult>> {
        self.last_check().map(|(_, result)| result)
    }

    /// The last result, with the Unix time it is from.
    pub fn last_check(&self) -> Option<(u64, Arc<UpdateCheckResult>)> {
        self.state.lock().ok().and_then(|state| state.last_check.clone())
    }

    /// Whether what is known about updates is nothing, a failure, or a day old.
    pub fn is_outdated(&self) -> bool {
        self.last_check().is_none_or(|(at, result)| result.latest_version.is_none() || is_check_due(at, unix_time()))
    }

    pub fn is_checking(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.is_checking())
    }

    pub fn is_downloading(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.downloading)
    }

    pub fn download_progress(&self) -> f64 {
        self.state.lock().map_or(0.0, |state| state.download_progress)
    }

    pub fn is_update_available(&self) -> bool {
        self.last_result().is_some_and(|result| result.is_update_available)
    }

    fn user_agent(&self) -> String {
        format!("{PRODUCT_ID}/{}", self.current_version)
    }

    fn notify(&self) {
        if let Ok(callback) = self.on_status_changed.lock() {
            if let Some(callback) = callback.as_ref() {
                callback();
            }
        }
    }

    fn update_state(&self, change: impl FnOnce(&mut State)) {
        if let Ok(mut state) = self.state.lock() {
            change(&mut state);
        }
        self.notify();
    }

    /// Checks GitHub for the latest release. Only one check runs at a time: a second call
    /// while one is in flight returns `None` and the first one's result arrives as usual.
    pub fn check(&self) -> Option<Arc<UpdateCheckResult>> {
        let mine = Some(Instant::now());
        {
            let mut state = self.state.lock().ok()?;
            if state.is_checking() {
                return None;
            }
            state.checking = mine;
        }
        self.notify();

        let result = Arc::new(match http::Client::new(&self.user_agent()) {
            Ok(client) => check_release(&client, self.current_version, PUBLIC_KEY_PEM),
            Err(error) => UpdateCheckResult::error(self.current_version, format!("Update check failed: {}", error.message)),
        });
        self.update_state(|state| {
            // Not when this one was given up and another check has taken over.
            if state.checking == mine {
                state.checking = None;
                state.last_check = Some((unix_time(), Arc::clone(&result)));
            }
        });
        Some(result)
    }

    /// Downloads the newer installer found by the last check.
    pub fn download_latest(&self) -> Result<PathBuf> {
        let result = self.last_result().ok_or_else(|| Error::msg("Check for updates before downloading."))?;
        if !result.can_download || result.download_url.is_none() {
            return Err(Error::msg("No downloadable update is available."));
        }
        self.download_setup(&result)
    }

    /// Downloads the latest signed installer even when it is not newer (portable -> installed).
    pub fn download_installer(&self) -> Result<PathBuf> {
        let result = match self.last_result() {
            Some(result) => result,
            None => self.check().or_else(|| self.last_result()).ok_or_else(|| Error::msg("No signed installer is available."))?,
        };
        if !result.can_install || result.download_url.is_none() {
            return Err(Error::msg("No signed installer is available."));
        }
        self.download_setup(&result)
    }

    fn download_setup(&self, result: &UpdateCheckResult) -> Result<PathBuf> {
        let (Some(url), Some(expected_hash)) = (result.download_url.as_deref(), result.asset_sha256.as_deref()) else {
            return Err(Error::msg("Update metadata is incomplete."));
        };
        if expected_hash.trim().is_empty() || result.asset_size_bytes <= 0 {
            return Err(Error::msg("Update metadata is incomplete."));
        }

        self.update_state(|state| {
            state.downloading = true;
            state.download_progress = 0.0;
        });
        let outcome = self.download_verified(url, expected_hash, result.asset_size_bytes as u64);
        self.update_state(|state| {
            state.downloading = false;
            state.download_progress = if outcome.is_ok() { 100.0 } else { 0.0 };
        });
        outcome
    }

    fn download_verified(&self, url: &str, expected_hash: &str, expected_size: u64) -> Result<PathBuf> {
        let directory = data_dir().join("Updates");
        fs::create_dir_all(&directory)?;
        let target = directory.join(SETUP_ASSET_NAME);
        let temporary = directory.join(format!("{SETUP_ASSET_NAME}.download"));
        let size_mismatch = || Error::msg("Downloaded update size does not match the signed manifest.");

        let attempt = (|| {
            let client = http::Client::new(&self.user_agent())?;
            let mut file = fs::File::create(&temporary)?;
            let mut hasher = crypto::Sha256::new().ok_or_else(|| Error::msg("SHA-256 is unavailable."))?;
            let mut received = 0u64;
            let total = std::cell::Cell::new(None);
            let status = client.get(
                url,
                None,
                DOWNLOAD_LIMIT,
                &mut |head| {
                    if !(200..300).contains(&head.status) {
                        return Err(Error::msg(format!("The download server answered with status {}.", head.status)));
                    }
                    // A wrong length means a wrong file; stop before downloading it.
                    if head.content_length.is_some_and(|length| length > 0 && length != expected_size) {
                        return Err(size_mismatch());
                    }
                    total.set(head.content_length.filter(|length| *length > 0));
                    Ok(())
                },
                &mut |chunk| {
                    file.write_all(chunk)?;
                    hasher.update(chunk);
                    received += chunk.len() as u64;
                    if received > expected_size {
                        return Err(size_mismatch());
                    }
                    if let Some(total) = total.get() {
                        self.set_download_progress(received as f64 / total as f64 * 100.0);
                    }
                    Ok(())
                },
            )?;
            let _ = status;
            file.sync_all()?;
            drop(file);

            if received != expected_size {
                return Err(size_mismatch());
            }
            let hash = hasher.finish().map(|digest| crypto::hex(&digest)).unwrap_or_default();
            if !hash.eq_ignore_ascii_case(expected_hash.trim()) {
                return Err(Error::msg("Downloaded update hash does not match the signed manifest."));
            }
            // Only a fully verified file gets the real name.
            fs::rename(&temporary, &target)?;
            Ok(target.clone())
        })();

        if attempt.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        attempt
    }

    fn set_download_progress(&self, progress: f64) {
        let changed = self.state.lock().is_ok_and(|mut state| {
            if (state.download_progress - progress).abs() < 1.0 {
                return false;
            }
            state.download_progress = progress;
            true
        });
        if changed {
            self.notify();
        }
    }

    /// Verifies the downloaded installer once more and runs it unattended. The caller exits
    /// right after, and the installer relaunches the app when it is done.
    pub fn install_downloaded_update(&self, setup_path: &Path) -> Result<()> {
        if !setup_path.is_file() {
            return Err(Error::msg("Downloaded update file was not found."));
        }
        let result = self.last_result().ok_or_else(|| Error::msg("Check for updates before installing."))?;
        // The folder is writable without elevation. Held open like this, the file that was
        // checked cannot be replaced before it runs.
        let mut file = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(setup_path)?;
        validate_downloaded_file(&mut file, &result)?;
        // Elevated from here: the installer would otherwise ask after it has started, when the
        // app has already closed, and a refused prompt would leave neither app nor update.
        shell_execute(&setup_path.to_string_lossy(), Some(INSTALLER_ARGUMENTS), Some("runas"))
    }
}

fn validate_downloaded_file(file: &mut fs::File, result: &UpdateCheckResult) -> Result<()> {
    let Some(expected_hash) = result.asset_sha256.as_deref().filter(|hash| !hash.trim().is_empty() && result.asset_size_bytes > 0) else {
        return Err(Error::msg("Update metadata is incomplete."));
    };
    if file.metadata()?.len() != result.asset_size_bytes as u64 {
        return Err(Error::msg("Downloaded update size does not match the signed manifest."));
    }
    let hash = crypto::hex(&crypto::sha256_file(file)?);
    if !hash.eq_ignore_ascii_case(expected_hash.trim()) {
        return Err(Error::msg("Downloaded update hash does not match the signed manifest."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    const SETUP_URL: &str = "https://github.com/rockenrooster/FastTaskMgr/releases/download/rust-v9.9.9.9/FastTaskMgrRust-Setup.exe";
    const MANIFEST_URL: &str = "https://example.invalid/manifest.json";
    const SIGNATURE_URL: &str = "https://example.invalid/manifest.sig";
    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn updates_are_looked_for_once_a_day_and_after_a_failure() {
        let now = 1_800_000_000;
        assert!(is_check_due(0, now), "never");
        assert!(!is_check_due(now, now) && !is_check_due(now - CHECK_INTERVAL + 1, now));
        assert!(is_check_due(now - CHECK_INTERVAL, now));
        assert!(is_check_due(now + 60, now), "the clock was set back");

        let service = UpdateService::new(Version::default());
        assert!(service.is_outdated(), "nothing is known");
        let finish = |at: u64, result: UpdateCheckResult| service.update_state(|state| state.last_check = Some((at, Arc::new(result))));
        let found = || UpdateCheckResult { latest_version: Some(Version::default()), ..UpdateCheckResult::not_found(Version::default()) };
        finish(unix_time(), UpdateCheckResult::error(Version::default(), "offline".into()));
        assert!(service.is_outdated(), "a failure says nothing");
        finish(unix_time(), found());
        assert!(!service.is_outdated());
        finish(unix_time() - CHECK_INTERVAL, found());
        assert!(service.is_outdated(), "from yesterday");
    }

    type Response = (String, (u32, Vec<u8>));

    #[derive(Default)]
    struct FakeServer {
        responses: HashMap<String, (u32, Vec<u8>)>,
        requests: RefCell<Vec<String>>,
    }

    impl FakeServer {
        fn new(responses: impl IntoIterator<Item = Response>) -> Self {
            Self { responses: responses.into_iter().collect(), requests: RefCell::default() }
        }
    }

    impl Fetch for FakeServer {
        fn get(&self, url: &str) -> Result<(u32, Vec<u8>)> {
            self.requests.borrow_mut().push(url.to_string());
            self.responses.get(url).cloned().ok_or_else(|| Error::msg("offline"))
        }
    }

    /// What GitHub answers for `git/matching-refs/tags/rust-v`.
    fn tags_json(tags: &[&str]) -> String {
        let refs: Vec<String> = tags
            .iter()
            .map(|tag| {
                format!(
                    r#"{{"ref":"refs/tags/{tag}","node_id":"REF_x","url":"https://api.github.com/repos/o/r/git/refs/tags/{tag}","object":{{"sha":"0123","type":"commit","url":"https://api.github.com/x"}}}}"#
                )
            })
            .collect();
        format!("[{}]", refs.join(","))
    }

    fn release_json(tag: &str, prerelease: bool, assets: &[String]) -> String {
        format!(
            r#"{{"tag_name":"{tag}","html_url":"https://github.com/x/y/releases/tag/{tag}","draft":false,"prerelease":{prerelease},"assets":[{}],"extra":true}}"#,
            assets.join(",")
        )
    }

    struct Release {
        key: crypto::TestKey,
        tag: &'static str,
        manifest: String,
        setup_size: i64,
        include_signature: bool,
        signature_over: Option<Vec<u8>>,
    }

    impl Release {
        fn new() -> Self {
            Self {
                key: crypto::TestKey::generate(2048).expect("key"),
                tag: "rust-v9.9.9.9",
                manifest: Self::manifest_json("9.9.9.9", "rust-v9.9.9.9", SETUP_URL, SHA, 1000),
                setup_size: 1000,
                include_signature: true,
                signature_over: None,
            }
        }

        fn manifest_json(version: &str, tag: &str, url: &str, sha: &str, size: i64) -> String {
            format!(
                r#"{{"schemaVersion":1,"version":"{version}","tag":"{tag}","assetName":"FastTaskMgrRust-Setup.exe","downloadUrl":"{url}","sha256":"{sha}","sizeBytes":{size},"createdUtc":"2026-06-29T00:00:00.0000000Z"}}"#
            )
        }

        fn pem(&self) -> String {
            crypto::encode_public_key_pem(&self.key.public_key().expect("public key"))
        }

        fn responses(&self) -> Vec<Response> {
            let mut assets = vec![format!(r#"{{"name":"FastTaskMgrRust-Setup.exe","browser_download_url":"{SETUP_URL}","size":{}}}"#, self.setup_size)];
            assets.push(format!(r#"{{"name":"FastTaskMgrRust-Setup.exe.manifest.json","browser_download_url":"{MANIFEST_URL}","size":300}}"#));
            if self.include_signature {
                assets.push(format!(r#"{{"name":"FastTaskMgrRust-Setup.exe.manifest.sig","browser_download_url":"{SIGNATURE_URL}","size":256}}"#));
            }
            let signed = self.signature_over.clone().unwrap_or_else(|| self.manifest.clone().into_bytes());
            vec![
                (release_tags_api(), (200, tags_json(&[self.tag]).into_bytes())),
                (release_api(self.tag), (200, release_json(self.tag, false, &assets).into_bytes())),
                (MANIFEST_URL.to_string(), (200, self.manifest.clone().into_bytes())),
                (SIGNATURE_URL.to_string(), (200, self.key.sign(&signed).expect("signature"))),
            ]
        }

        fn server(&self) -> FakeServer {
            FakeServer::new(self.responses())
        }

        fn check(&self, current: &str) -> UpdateCheckResult {
            check_release(&self.server(), Version::parse(current).expect("version"), &self.pem())
        }
    }

    #[test]
    fn release_tags_name_versions_of_this_channel_only() {
        assert_eq!(tag_version("rust-v0.2.0.0"), Some(Version([0, 2, 0, 0])));
        assert_eq!(tag_version("rust-v0.10.1"), Some(Version([0, 10, 1, 0])));
        assert_eq!(tag_version("v0.1.0.46"), None);
        assert_eq!(tag_version("rust-vv0.2.0.0"), None);
        assert_eq!(tag_version("rust-v0.2.0.0-beta"), None);
        assert_eq!(tag_version("rust-vnext"), None);
        assert_eq!(tag_version("rust-0.2.0.0"), None);
    }

    #[test]
    fn the_newest_published_release_of_this_channel_is_used() {
        let release = Release::new();
        let mut responses = release.responses();
        // 11 is tagged but not published yet, 10 is a prerelease, 1.0 is older, "next" is no version.
        responses[0] = (release_tags_api(), (200, tags_json(&["rust-v1.0.0.0", "rust-v10.0.0.0", "rust-v9.9.9.9", "rust-vnext", "rust-v11.0.0.0"]).into_bytes()));
        responses.push((release_api("rust-v11.0.0.0"), (404, b"{}".to_vec())));
        responses.push((release_api("rust-v10.0.0.0"), (200, release_json("rust-v10.0.0.0", true, &[]).into_bytes())));
        let server = FakeServer::new(responses);

        let result = check_release(&server, Version([0, 2, 0, 0]), &release.pem());
        assert!(result.can_download, "{}", result.message);
        assert_eq!(result.latest_version, Some(Version([9, 9, 9, 9])));
        assert_eq!(result.latest_version_text, "v9.9.9.9");
        let requests = server.requests.borrow();
        assert_eq!(requests[..4].to_vec(), vec![release_tags_api(), release_api("rust-v11.0.0.0"), release_api("rust-v10.0.0.0"), release_api("rust-v9.9.9.9")]);
    }

    #[test]
    fn only_the_newest_few_tags_are_looked_up() {
        let tags = ["rust-v5.0.0.0", "rust-v4.0.0.0", "rust-v3.0.0.0", "rust-v2.0.0.0"];
        let mut responses = vec![(release_tags_api(), (200, tags_json(&tags).into_bytes()))];
        responses.extend(tags.iter().map(|tag| (release_api(tag), (404, Vec::new()))));
        let server = FakeServer::new(responses);

        let result = check_release(&server, Version([0, 2, 0, 0]), PUBLIC_KEY_PEM);
        assert_eq!(result.message, "No FastTaskMgr Rust release was found.");
        assert_eq!(server.requests.borrow().len(), 1 + RELEASE_LOOKUPS);
    }

    #[test]
    fn versions_parse_like_release_tags() {
        assert_eq!(Version::parse("v0.1.0.46"), Some(Version([0, 1, 0, 46])));
        assert_eq!(Version::parse("1.2"), Some(Version([1, 2, 0, 0])));
        assert_eq!(Version::parse(" V2.0.1 "), Some(Version([2, 0, 1, 0])));
        assert_eq!(Version::parse("1"), None);
        assert_eq!(Version::parse("1.2.3.4.5"), None);
        assert_eq!(Version::parse("1.x"), None);
        assert_eq!(Version::parse("1..2"), None);
        assert_eq!(Version::parse("1.-2"), None);
        assert!(Version::parse("0.2.0.0") > Version::parse("0.1.0.46"));
        assert!(Version::parse("0.1.0.100") > Version::parse("0.1.0.46"));
        assert_eq!(Version([0, 2, 0, 0]).to_string(), "0.2.0.0");
    }

    #[test]
    fn a_newer_signed_release_can_be_downloaded() {
        let result = Release::new().check("0.2.0.0");
        assert!(result.is_update_available && result.can_download && result.can_install);
        assert_eq!(result.message, "Update available.");
        assert_eq!(result.download_url.as_deref(), Some(SETUP_URL));
        assert_eq!(result.asset_sha256.as_deref(), Some(SHA));
        assert_eq!(result.asset_size_bytes, 1000);
        assert_eq!(result.latest_version_text, "v9.9.9.9");
    }

    #[test]
    fn the_current_release_is_installable_but_not_an_update() {
        let result = Release::new().check("9.9.9.9");
        assert!(!result.is_update_available && !result.can_download && result.can_install);
        assert_eq!(result.message, "FastTaskMgr Rust is up to date.");
        // A build newer than the latest release is never offered a downgrade.
        let newer = Release::new().check("10.0");
        assert!(!newer.is_update_available && !newer.can_download && !newer.can_install);
        assert_eq!(newer.message, "FastTaskMgr Rust is up to date.");
    }

    #[test]
    fn untrusted_metadata_is_reported_but_never_offered() {
        let rejected = |release: Release, reason: &str| {
            let result = release.check("0.2.0.0");
            assert!(result.is_update_available, "{reason}");
            assert!(!result.can_download && !result.can_install && result.download_url.is_none() && result.asset_sha256.is_none(), "{reason}");
            assert_eq!(result.message, format!("Update found, but manifest validation failed: {reason}."));
        };

        // Signed by someone else.
        let mut release = Release::new();
        let server = release.server();
        let other_key = crypto::encode_public_key_pem(&crypto::TestKey::generate(2048).expect("key").public_key().expect("public"));
        let result = check_release(&server, Version([0, 2, 0, 0]), &other_key);
        assert!(!result.can_install && result.message.contains("manifest signature is invalid"));

        // Manifest altered after signing.
        release.signature_over = Some(b"something else".to_vec());
        rejected(release, "manifest signature is invalid");

        let mut release = Release::new();
        release.manifest = Release::manifest_json("9.9.9.9", "rust-v9.9.9.8", SETUP_URL, SHA, 1000);
        rejected(release, "manifest tag does not match release tag");

        // The .NET app's manifests are signed with the same key; they never pass as this app's.
        let mut release = Release::new();
        release.manifest = Release::manifest_json("9.9.9.9", "v9.9.9.9", SETUP_URL, SHA, 1000);
        rejected(release, "manifest tag does not match release tag");
        let mut release = Release::new();
        release.manifest = release.manifest.replace(r#""assetName":"FastTaskMgrRust-Setup.exe""#, r#""assetName":"FastTaskMgr-Setup.exe""#);
        rejected(release, "manifest asset name is invalid");

        let mut release = Release::new();
        release.manifest = Release::manifest_json("9.9.9.8", "rust-v9.9.9.9", SETUP_URL, SHA, 1000);
        rejected(release, "manifest version does not match release version");

        let mut release = Release::new();
        release.manifest = Release::manifest_json("9.9.9.9", "rust-v9.9.9.9", SETUP_URL, SHA, 999);
        rejected(release, "manifest size does not match release asset");

        let mut release = Release::new();
        release.manifest = Release::manifest_json("9.9.9.9", "rust-v9.9.9.9", SETUP_URL, "abc", 1000);
        rejected(release, "manifest SHA-256 is invalid");

        let mut release = Release::new();
        release.manifest = Release::manifest_json("9.9.9.9", "rust-v9.9.9.9", "https://evil.example/FastTaskMgrRust-Setup.exe", SHA, 1000);
        rejected(release, "manifest download URL is invalid");

        let mut release = Release::new();
        release.manifest = release.manifest.replace("\"schemaVersion\":1", "\"schemaVersion\":2");
        rejected(release, "manifest schema version is unsupported");

        let mut release = Release::new();
        release.manifest = release.manifest.replace("2026-06-29T00:00:00.0000000Z", "yesterday");
        rejected(release, "manifest createdUtc is invalid");

        let mut release = Release::new();
        release.include_signature = false;
        let result = release.check("0.2.0.0");
        assert!(!result.can_download && !result.can_install);
        assert_eq!(result.message, "Update found, but signed update assets are missing.");
    }

    #[test]
    fn server_problems_become_readable_results() {
        let current = Version([0, 2, 0, 0]);
        let pem = PUBLIC_KEY_PEM;
        let offline = check_release(&FakeServer::default(), current, pem);
        assert_eq!(offline.message, "Update check failed: offline");
        assert_eq!(offline.latest_version_text, "Unknown");

        let with_tags = |status: u32, body: &str| check_release(&FakeServer::new([(release_tags_api(), (status, body.as_bytes().to_vec()))]), current, pem);
        assert_eq!(with_tags(404, "{}").message, "No FastTaskMgr Rust release was found.");
        assert!(with_tags(403, "{}").message.contains("status 403"));
        assert!(with_tags(200, "not json").message.starts_with("Update check failed:"));
        assert_eq!(with_tags(200, "[]").message, "No FastTaskMgr Rust release was found.");
        assert_eq!(with_tags(200, &tags_json(&["v9.0.0.0", "rust-vnext"])).message, "No FastTaskMgr Rust release was found.");

        let with_release = |status: u32, body: &str| {
            let tags = (release_tags_api(), (200, tags_json(&["rust-v9.0.0.0"]).into_bytes()));
            check_release(&FakeServer::new([tags, (release_api("rust-v9.0.0.0"), (status, body.as_bytes().to_vec()))]), current, pem)
        };
        assert!(with_release(500, "{}").message.contains("status 500"));
        assert!(with_release(200, "not json").message.starts_with("Update check failed:"));
        // A newer release with no assets at all.
        let bare = with_release(200, &release_json("rust-v9.0.0.0", false, &[]));
        assert!(bare.is_update_available && !bare.can_download);
        assert_eq!(bare.message, "Update found, but signed update assets are missing.");
    }

    #[test]
    fn download_urls_must_be_this_projects_release_assets() {
        assert!(is_expected_download_url(SETUP_URL, "rust-v9.9.9.9"));
        assert!(is_expected_download_url(&SETUP_URL.replace("https://github.com", "HTTPS://GitHub.com"), "rust-v9.9.9.9"));
        assert!(!is_expected_download_url(&SETUP_URL.replace("https", "http"), "rust-v9.9.9.9"));
        assert!(!is_expected_download_url(SETUP_URL, "rust-v9.9.9.8"));
        assert!(!is_expected_download_url("https://github.com/rockenrooster/FastTaskMgr/releases/download/v9.9.9.9/FastTaskMgr-Setup.exe", "v9.9.9.9"));
        assert!(!is_expected_download_url(&SETUP_URL.replace("github.com", "github.com.evil.example"), "rust-v9.9.9.9"));
        assert!(!is_expected_download_url(&SETUP_URL.replace("rockenrooster", "someone"), "rust-v9.9.9.9"));
        assert!(!is_expected_download_url(&format!("{SETUP_URL}?x=1"), "rust-v9.9.9.9"));
        assert!(!is_expected_download_url("https://github.com", "rust-v9.9.9.9"));
        assert!(!is_expected_download_url("", "rust-v9.9.9.9"));
    }

    #[test]
    fn timestamps() {
        for good in ["2026-06-29T00:00:00.0000000Z", "2026-06-29T12:34:56Z", "2026-06-29T12:34:56+02:00", "2026-06-29 12:34", "2026-11-24T06:54:12.123-08:00"] {
            assert!(looks_like_timestamp(good), "{good}");
        }
        for bad in ["", "yesterday", "2026-13-01T00:00:00Z", "2026-06-29", "2026-06-29T25:00:00Z", "2026-06-29T00:00:00.Z", "2026-06-29T00:00:00+0200", "2026-06-29T00:00:00Zjunk"] {
            assert!(!looks_like_timestamp(bad), "{bad}");
        }
    }

    #[test]
    fn a_downloaded_file_is_checked_against_the_manifest() {
        let directory = std::env::temp_dir().join(format!("ftm-update-test-{}", std::process::id()));
        fs::create_dir_all(&directory).expect("dir");
        let path = directory.join("setup.bin");
        fs::write(&path, b"installer bytes").expect("write");
        let hash = crypto::hex(&crypto::sha256(b"installer bytes").expect("hash"));

        let mut result = UpdateCheckResult::error(Version::default(), String::new());
        result.asset_size_bytes = 15;
        result.asset_sha256 = Some(hash.to_uppercase());
        assert!(validate_downloaded_file(&mut fs::File::open(&path).expect("open"), &result).is_ok());

        result.asset_size_bytes = 16;
        assert_eq!(validate_downloaded_file(&mut fs::File::open(&path).expect("open"), &result).expect_err("size").message, "Downloaded update size does not match the signed manifest.");
        result.asset_size_bytes = 15;
        result.asset_sha256 = Some(SHA.into());
        assert_eq!(validate_downloaded_file(&mut fs::File::open(&path).expect("open"), &result).expect_err("hash").message, "Downloaded update hash does not match the signed manifest.");
        result.asset_sha256 = None;
        assert_eq!(validate_downloaded_file(&mut fs::File::open(&path).expect("open"), &result).expect_err("metadata").message, "Update metadata is incomplete.");
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn the_service_refuses_to_download_or_install_without_a_trusted_check() {
        let service = UpdateService::new(Version([0, 2, 0, 0]));
        assert_eq!(service.download_latest().expect_err("no check").message, "Check for updates before downloading.");
        assert!(!service.is_checking() && !service.is_downloading() && !service.is_update_available());
        assert!(service.install_downloaded_update(Path::new("C:\\no\\such\\setup.exe")).is_err());
    }
}
