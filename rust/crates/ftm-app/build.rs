//! Embeds the icon, version information and application manifest, and marks the DLLs that
//! are not needed to show the first frame as delay-loaded.

use std::env;
use std::fs;
use std::path::PathBuf;

/// Loaded on first use instead of at process start. Every DLL the loader has to map and
/// initialise before `main` runs adds to the time to the first frame, and most of these are
/// only needed for one page or one action.
const DELAY_LOADED: [&str; 15] = [
    "advapi32.dll",
    "bcrypt.dll",
    "comdlg32.dll",
    // Not for GDI itself, which the first frame needs, but for the graphics kernel calls behind
    // it: linked directly, those pull in dxcore.dll and crypt32.dll before main runs.
    "gdi32.dll",
    "iphlpapi.dll",
    "ole32.dll",
    "oleaut32.dll",
    "powrprof.dll",
    "shell32.dll",
    "shlwapi.dll",
    "version.dll",
    "winhttp.dll",
    "wtsapi32.dll",
    "pdh.dll",
    "psapi.dll",
];

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("out dir"));

    // The four-part version lives in one file; Cargo's own version field cannot hold it.
    let version_file = manifest_dir.join("../../VERSION");
    println!("cargo:rerun-if-changed={}", version_file.display());
    let version = fs::read_to_string(&version_file).expect("rust/VERSION").trim().to_string();
    let parts: Vec<u16> = version.split('.').map(|part| part.parse().expect("numeric version part")).collect();
    assert_eq!(parts.len(), 4, "rust/VERSION must be x.y.z.w");
    println!("cargo:rustc-env=FTM_VERSION={version}");

    let icon = manifest_dir.join("assets/FastTaskMgr.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let comma_version = format!("{},{},{},{}", parts[0], parts[1], parts[2], parts[3]);
    let script = format!(
        r#"#pragma code_page(65001)
1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {comma_version}
PRODUCTVERSION {comma_version}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "FastTaskMgr"
            VALUE "FileDescription", "FastTaskMgr Rust"
            VALUE "FileVersion", "{version}"
            VALUE "InternalName", "FastTaskMgrRust"
            VALUE "OriginalFilename", "FastTaskMgrRust.exe"
            VALUE "ProductName", "FastTaskMgr Rust"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#,
        icon = icon.display().to_string().replace('\\', "/"),
    );
    let script_path = out_dir.join("app.rc");
    fs::write(&script_path, script).expect("write app.rc");
    embed_resource::compile(&script_path, embed_resource::NONE).manifest_required().expect("compile resources");

    let manifest = manifest_dir.join("app.manifest");
    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");
    // Libraries linked directly come from System32 only (LOAD_LIBRARY_SEARCH_SYSTEM32).
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");

    for dll in DELAY_LOADED {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
    // A DLL in the list that ends up unused only draws a linker note; keep the build quiet.
    println!("cargo:rustc-link-arg-bins=/IGNORE:4199");
}
