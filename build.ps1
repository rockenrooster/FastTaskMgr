# Builds FastTaskMgr Rust: FastTaskMgrRust.exe, FastTaskMgrRust-Setup.exe and the signed update
# manifest. It installs beside the .NET FastTaskMgr (src\), which is no longer released.
param(
    [string]$Version,
    [switch]$NoIncrement
)

$ErrorActionPreference = "Stop"

function RunCargo {
    & cargo @args
    if ($LASTEXITCODE -ne 0) {
        throw "cargo $($args -join ' ') failed"
    }
}

function Get-InnoCompiler {
    $command = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($command) {
        return $command.Source
    }

    $candidate = Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"
    if (Test-Path $candidate) {
        return $candidate
    }

    return $null
}

function Write-SignedUpdateManifest {
    param(
        [string]$Version,
        [string]$SetupPath,
        [string]$ManifestPath,
        [string]$SignaturePath
    )

    $setupItem = Get-Item $SetupPath
    $setupHash = (Get-FileHash $SetupPath -Algorithm SHA256).Hash.ToLowerInvariant()
    # Releases of this app are tagged rust-v<version>; the app accepts no other tag or asset name.
    $manifestJson = [ordered]@{
        schemaVersion = 1
        version = $Version
        tag = "rust-v$Version"
        assetName = "FastTaskMgrRust-Setup.exe"
        downloadUrl = "https://github.com/rockenrooster/FastTaskMgr/releases/download/rust-v$Version/FastTaskMgrRust-Setup.exe"
        sha256 = $setupHash
        sizeBytes = $setupItem.Length
        createdUtc = (Get-Date).ToUniversalTime().ToString("o")
    } | ConvertTo-Json -Compress

    [System.IO.File]::WriteAllText($ManifestPath, $manifestJson, [System.Text.UTF8Encoding]::new($false))

    $privateKey = $env:FASTTASKMGR_UPDATE_SIGNING_PRIVATE_KEY_PEM
    if ([string]::IsNullOrWhiteSpace($privateKey) -and $env:FASTTASKMGR_UPDATE_SIGNING_PRIVATE_KEY_PEM_FILE) {
        $privateKey = Get-Content $env:FASTTASKMGR_UPDATE_SIGNING_PRIVATE_KEY_PEM_FILE -Raw
    }

    if ([string]::IsNullOrWhiteSpace($privateKey)) {
        Remove-Item $ManifestPath, $SignaturePath -Force -ErrorAction SilentlyContinue
        if ($env:GITHUB_ACTIONS -eq "true") {
            throw "FASTTASKMGR_UPDATE_SIGNING_PRIVATE_KEY_PEM is required to sign update manifests."
        }

        Write-Warning "FASTTASKMGR_UPDATE_SIGNING_PRIVATE_KEY_PEM is not set; skipped signed update manifest."
        return
    }

    $rsa = [System.Security.Cryptography.RSA]::Create()
    try {
        $rsa.ImportFromPem($privateKey)
        $manifestBytes = [System.IO.File]::ReadAllBytes($ManifestPath)
        $signature = $rsa.SignData(
            $manifestBytes,
            [System.Security.Cryptography.HashAlgorithmName]::SHA256,
            [System.Security.Cryptography.RSASignaturePadding]::Pkcs1)
        [System.IO.File]::WriteAllBytes($SignaturePath, $signature)
    }
    finally {
        $rsa.Dispose()
    }
}

$rustDir = Join-Path $PSScriptRoot "rust"
$versionPath = Join-Path $rustDir "VERSION"
$innoScript = Join-Path $PSScriptRoot "installer\FastTaskMgrRust.iss"
$current = (Get-Content $versionPath -Raw).Trim()
if ($current -notmatch '^(\d+)\.(\d+)\.(\d+)\.(\d+)$') {
    throw "rust\VERSION must be x.y.z.w"
}

if ($Version) {
    if ($Version -notmatch '^\d+\.\d+\.\d+\.\d+$') {
        throw "Version must be x.y.z.w"
    }
    $newVersion = $Version
}
elseif ($NoIncrement) {
    $newVersion = $current
}
else {
    $newVersion = "$($matches[1]).$($matches[2]).$($matches[3]).$([int]$matches[4] + 1)"
}

# Cargo watches this file. Rewriting it on an unchanged build forces a release relink.
if ($newVersion -ne $current) {
    [System.IO.File]::WriteAllText($versionPath, "$newVersion`n")
}

# Cargo and rustup read rust\.cargo\config.toml (static C runtime) and rust\rust-toolchain.toml
# from the current folder, not from the manifest's.
Push-Location $rustDir
try {
    RunCargo build --release --locked -p ftm-app
    # Honor Cargo's configuration, including a relative CARGO_TARGET_DIR.
    $targetDir = (RunCargo metadata --format-version 1 --locked --no-deps | ConvertFrom-Json).target_directory
}
finally {
    Pop-Location
}
$builtExe = Join-Path $targetDir "release\FastTaskMgrRust.exe"
$builtVersion = (Get-Item -LiteralPath $builtExe).VersionInfo.FileVersion
if ($builtVersion -ne $newVersion) {
    throw "Expected FastTaskMgrRust.exe $newVersion, found $builtVersion at $builtExe."
}

# The exe must start on a clean Windows install, with no Visual C++ runtime DLLs.
$exeText = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($builtExe))
if ($exeText -match '(?i)vcruntime\d+\.dll|api-ms-win-crt-') {
    throw "FastTaskMgrRust.exe links the C runtime dynamically; rust\.cargo\config.toml was not applied."
}

# A GUI executable does not block the shell, so wait for the check explicitly.
$check = Start-Process $builtExe -ArgumentList "--self-check" -WindowStyle Hidden -Wait -PassThru
if ($check.ExitCode -ne 0) {
    throw "FastTaskMgrRust.exe --self-check failed with exit code $($check.ExitCode)"
}

$publishDir = Join-Path $rustDir "target\publish"
$artifactDir = Join-Path $PSScriptRoot "artifacts"
# The installer names the one file it needs. Leave other files in this directory alone.
New-Item -ItemType Directory -Path $publishDir -Force | Out-Null
Copy-Item -LiteralPath $builtExe -Destination $publishDir -Force

$publishExe = Join-Path $publishDir "FastTaskMgrRust.exe"
$artifactExe = Join-Path $artifactDir "FastTaskMgrRust.exe"
$artifactSha = Join-Path $artifactDir "FastTaskMgrRust.exe.sha256"
$setupArtifact = Join-Path $artifactDir "FastTaskMgrRust-Setup.exe"
$setupSha = Join-Path $artifactDir "FastTaskMgrRust-Setup.exe.sha256"
$setupManifest = Join-Path $artifactDir "FastTaskMgrRust-Setup.exe.manifest.json"
$setupManifestSig = Join-Path $artifactDir "FastTaskMgrRust-Setup.exe.manifest.sig"

New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null
Remove-Item $setupManifest, $setupManifestSig -Force -ErrorAction SilentlyContinue
try {
    Copy-Item $publishExe $artifactExe -Force -ErrorAction Stop
}
catch {
    throw "Could not replace $artifactExe. Close any running FastTaskMgrRust.exe from artifacts, then retry."
}

$hash = (Get-FileHash $artifactExe -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  FastTaskMgrRust.exe" | Set-Content $artifactSha

$iscc = Get-InnoCompiler
if ($iscc) {
    & $iscc "/DAppVersion=$newVersion" "/DSourceDir=$publishDir" "/DOutputDir=$artifactDir" $innoScript
    if ($LASTEXITCODE -ne 0) {
        throw "ISCC failed"
    }

    $setupHash = (Get-FileHash $setupArtifact -Algorithm SHA256).Hash.ToLowerInvariant()
    "$setupHash  FastTaskMgrRust-Setup.exe" | Set-Content $setupSha
    Write-SignedUpdateManifest -Version $newVersion -SetupPath $setupArtifact -ManifestPath $setupManifest -SignaturePath $setupManifestSig
}
elseif ($env:GITHUB_ACTIONS -eq "true") {
    throw "Inno Setup 6 is required to build FastTaskMgrRust-Setup.exe."
}
else {
    Write-Warning "Inno Setup 6 not found; skipped FastTaskMgrRust-Setup.exe."
    Remove-Item $setupArtifact, $setupSha, $setupManifest, $setupManifestSig -Force -ErrorAction SilentlyContinue
}

Write-Host "Published $artifactExe ($newVersion)" -ForegroundColor Green
