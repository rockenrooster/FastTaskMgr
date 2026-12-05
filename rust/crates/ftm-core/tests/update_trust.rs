//! Golden test for the update channel: the manifest and signature published with the last
//! .NET release (v0.1.0.46) must verify against the key compiled into this build. If this
//! ever fails, installed copies could not trust releases signed with the current CI key,
//! or this build could not trust them, and the update path between the two is broken.

use std::collections::HashMap;

use ftm_core::update::{self, Fetch, PUBLIC_KEY_PEM, Version, crypto};
use ftm_core::{Error, Result};

const MANIFEST: &[u8] = include_bytes!("fixtures/FastTaskMgr-Setup.exe.manifest.json");
const SIGNATURE: &[u8] = include_bytes!("fixtures/FastTaskMgr-Setup.exe.manifest.sig");
const SETUP_URL: &str = "https://github.com/rockenrooster/FastTaskMgr/releases/download/v0.1.0.46/FastTaskMgr-Setup.exe";
const SETUP_SIZE: i64 = 2_762_490;

struct Published(HashMap<String, (u32, Vec<u8>)>);

impl Fetch for Published {
    fn get(&self, url: &str) -> Result<(u32, Vec<u8>)> {
        self.0.get(url).cloned().ok_or_else(|| Error::msg("not published"))
    }
}

fn published_release() -> Published {
    let release = format!(
        r#"{{"tag_name":"v0.1.0.46","html_url":"https://github.com/rockenrooster/FastTaskMgr/releases/tag/v0.1.0.46","assets":[
            {{"name":"FastTaskMgr-Setup.exe","browser_download_url":"{SETUP_URL}","size":{SETUP_SIZE}}},
            {{"name":"FastTaskMgr-Setup.exe.manifest.json","browser_download_url":"https://fixture/manifest","size":345}},
            {{"name":"FastTaskMgr-Setup.exe.manifest.sig","browser_download_url":"https://fixture/signature","size":384}},
            {{"name":"FastTaskMgr.exe","browser_download_url":"https://fixture/portable","size":1311416}}]}}"#
    );
    Published(HashMap::from([
        (update::latest_release_api(), (200, release.into_bytes())),
        ("https://fixture/manifest".to_string(), (200, MANIFEST.to_vec())),
        ("https://fixture/signature".to_string(), (200, SIGNATURE.to_vec())),
    ]))
}

#[test]
fn the_published_signature_verifies_with_the_embedded_key() {
    assert_eq!(SIGNATURE.len(), 384, "an RSA-3072 signature");
    assert!(crypto::verify_manifest_signature(MANIFEST, SIGNATURE, PUBLIC_KEY_PEM));
}

#[test]
fn any_change_to_the_manifest_or_signature_is_rejected() {
    let mut manifest = MANIFEST.to_vec();
    let last = manifest.len() - 2;
    manifest[last] ^= 1;
    assert!(!crypto::verify_manifest_signature(&manifest, SIGNATURE, PUBLIC_KEY_PEM));

    let mut signature = SIGNATURE.to_vec();
    signature[100] ^= 0x80;
    assert!(!crypto::verify_manifest_signature(MANIFEST, &signature, PUBLIC_KEY_PEM));
    assert!(!crypto::verify_manifest_signature(MANIFEST, &SIGNATURE[..383], PUBLIC_KEY_PEM));
}

#[test]
fn an_older_install_is_offered_the_published_release() {
    let result = update::check_release(&published_release(), Version([0, 1, 0, 45]), PUBLIC_KEY_PEM);
    assert!(result.is_update_available && result.can_download && result.can_install, "{}", result.message);
    assert_eq!(result.message, "Update available.");
    assert_eq!(result.download_url.as_deref(), Some(SETUP_URL));
    assert_eq!(result.asset_size_bytes, SETUP_SIZE);
    assert_eq!(result.asset_sha256.as_deref(), Some("7e2fda7b2594e609950f187dda30291cede102a7d893a2aebbbeddab23f46ede"));
    assert_eq!(result.latest_version, Some(Version([0, 1, 0, 46])));
}

#[test]
fn this_build_is_not_offered_the_older_release() {
    // 0.2.0.0 is newer than every .NET release: neither an update nor an install (which
    // would be a downgrade) is offered.
    let result = update::check_release(&published_release(), Version([0, 2, 0, 0]), PUBLIC_KEY_PEM);
    assert!(!result.is_update_available && !result.can_download && !result.can_install);
    assert_eq!(result.message, "FastTaskMgr is up to date.");
}

#[test]
fn the_same_version_may_install_itself() {
    // A portable copy of the latest release can install the signed installer of the same version.
    let result = update::check_release(&published_release(), Version([0, 1, 0, 46]), PUBLIC_KEY_PEM);
    assert!(!result.is_update_available && !result.can_download && result.can_install);
}
