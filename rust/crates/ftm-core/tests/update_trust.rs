//! Golden tests for update signing, with the manifest and signature published with the .NET
//! app's release v0.1.0.46. Both apps' manifests are signed with the same CI key, so:
//!
//! - that signature must verify against the key compiled into this build, or this app could
//!   not trust releases signed with the current CI key;
//! - that manifest, validly signed as it is, must never be accepted as an update of this app,
//!   whose releases form a separate channel (`rust-v` tags, FastTaskMgrRust-Setup.exe).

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

/// The .NET release's signed manifest, republished under a tag of this app's channel with the
/// asset names this app looks for.
fn replayed_under(tag: &str) -> Published {
    let tags = format!(r#"[{{"ref":"refs/tags/{tag}","object":{{"sha":"0","type":"commit"}}}}]"#);
    let release = format!(
        r#"{{"tag_name":"{tag}","html_url":"https://github.com/rockenrooster/FastTaskMgr/releases/tag/{tag}","assets":[
            {{"name":"FastTaskMgrRust-Setup.exe","browser_download_url":"{SETUP_URL}","size":{SETUP_SIZE}}},
            {{"name":"FastTaskMgrRust-Setup.exe.manifest.json","browser_download_url":"https://fixture/manifest","size":345}},
            {{"name":"FastTaskMgrRust-Setup.exe.manifest.sig","browser_download_url":"https://fixture/signature","size":384}}]}}"#
    );
    Published(HashMap::from([
        (update::release_tags_api(), (200, tags.into_bytes())),
        (update::release_api(tag), (200, release.into_bytes())),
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
fn the_dotnet_release_is_never_offered_as_an_update() {
    for tag in ["rust-v0.1.0.46", "rust-v9.0.0.0"] {
        let result = update::check_release(&replayed_under(tag), Version([0, 1, 0, 45]), PUBLIC_KEY_PEM);
        assert!(result.is_update_available, "{tag}");
        assert!(!result.can_download && !result.can_install && result.download_url.is_none(), "{tag}");
        assert_eq!(result.message, "Update found, but manifest validation failed: manifest tag does not match release tag.");
    }
}

#[test]
fn the_dotnet_release_tags_are_not_this_apps_versions() {
    assert_eq!(update::tag_version("v0.1.0.46"), None);
    assert_eq!(update::tag_version("rust-v0.1.0.46"), Some(Version([0, 1, 0, 46])));
}
