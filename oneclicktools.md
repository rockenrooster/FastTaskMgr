# OneClickTools integration

The FastTaskMgr button in OneClickTools (`D:\Stuff\DevFolder\OneClickTools`, a separate project) downloads the **Rust** build of FastTaskMgr, launched non-elevated. This file records the contract it depends on, so a FastTaskMgr release change doesn't silently break that button.

## The contract

OneClickTools resolves the download by scanning `GET /repos/rockenrooster/FastTaskMgr/releases?per_page=100` (newest first) and taking the first release where:

- the tag starts with `rust-v`, and
- an asset matches `^FastTaskMgrRust\.exe$` (the portable exe — not `FastTaskMgrRust-Setup.exe`).

Its "Check Buttons" self-test ("FastTaskMgr Rust" row) verifies the same resolved URL.

## Latest release

Since 2026-12-12 FastTaskMgr Rust is released from `master`, and its newest release is the repository's Latest release (see `.github/workflows/release.yml`). The .NET app is no longer released; its last release is `v0.1.0.47`. So `releases/latest/download/FastTaskMgrRust.exe` works too, but OneClickTools doesn't depend on it: the tag scan finds the newest Rust release whichever release is marked Latest.

## If you change the channel

- **Renaming the portable asset or the `rust-v` tag prefix:** update OneClickTools in the same change — `fastTaskMgrButton_Click` in `Form1.cs` (`DownloadLatestGitHubReleaseAssetAsync(…, tagPrefix: "rust-v")`) and the "FastTaskMgr Rust" entry in `GetDownloadButtonChecks`. Searching OneClickTools for `rust-v` finds both. Installed copies of FastTaskMgr Rust also find their updates by the `rust-v` prefix and `FastTaskMgrRust-Setup.exe`, so renaming either strands them.
- **Moving the Latest flag** to another release, or off Rust releases: no OneClickTools change needed.
