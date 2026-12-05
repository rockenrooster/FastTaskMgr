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
    $manifestJson = [ordered]@{
        schemaVersion = 1
        version = $Version
        tag = "v$Version"
        assetName = "FastTaskMgr-Setup.exe"
        downloadUrl = "https://github.com/rockenrooster/FastTaskMgr/releases/download/v$Version/FastTaskMgr-Setup.exe"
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
$innoScript = Join-Path $PSScriptRoot "installer\FastTaskMgr.iss"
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

# The executable's version resource and update checks read this file at build time.
[System.IO.File]::WriteAllText($versionPath, "$newVersion`n")

# Cargo and rustup read rust\.cargo\config.toml (static C runtime) and rust\rust-toolchain.toml
# from the current folder, not from the manifest's.
Push-Location $rustDir
try {
    RunCargo build --release --locked -p ftm-app
}
finally {
    Pop-Location
}
$builtExe = Join-Path $rustDir "target\release\FastTaskMgr.exe"

# The exe must start on a clean Windows install, with no Visual C++ runtime DLLs.
$exeText = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($builtExe))
if ($exeText -match '(?i)vcruntime\d+\.dll|api-ms-win-crt-') {
    throw "FastTaskMgr.exe links the C runtime dynamically; rust\.cargo\config.toml was not applied."
}

# A GUI executable does not block the shell, so wait for the check explicitly.
$check = Start-Process $builtExe -ArgumentList "--self-check" -NoNewWindow -Wait -PassThru
if ($check.ExitCode -ne 0) {
    throw "FastTaskMgr.exe --self-check failed with exit code $($check.ExitCode)"
}

$publishDir = Join-Path $rustDir "target\publish"
$artifactDir = Join-Path $PSScriptRoot "artifacts"
Remove-Item $publishDir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Path $publishDir -Force | Out-Null
Copy-Item $builtExe $publishDir

$publishExe = Join-Path $publishDir "FastTaskMgr.exe"
$artifactExe = Join-Path $artifactDir "FastTaskMgr.exe"
$artifactSha = Join-Path $artifactDir "FastTaskMgr.exe.sha256"
$setupArtifact = Join-Path $artifactDir "FastTaskMgr-Setup.exe"
$setupSha = Join-Path $artifactDir "FastTaskMgr-Setup.exe.sha256"
$setupManifest = Join-Path $artifactDir "FastTaskMgr-Setup.exe.manifest.json"
$setupManifestSig = Join-Path $artifactDir "FastTaskMgr-Setup.exe.manifest.sig"

New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null
Remove-Item $setupManifest, $setupManifestSig -Force -ErrorAction SilentlyContinue
try {
    Copy-Item $publishExe $artifactExe -Force -ErrorAction Stop
}
catch {
    throw "Could not replace $artifactExe. Close any running FastTaskMgr.exe from artifacts, then retry."
}

$hash = (Get-FileHash $artifactExe -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  FastTaskMgr.exe" | Set-Content $artifactSha

$iscc = Get-InnoCompiler
if ($iscc) {
    & $iscc "/DAppVersion=$newVersion" "/DSourceDir=$publishDir" "/DOutputDir=$artifactDir" $innoScript
    if ($LASTEXITCODE -ne 0) {
        throw "ISCC failed"
    }

    $setupHash = (Get-FileHash $setupArtifact -Algorithm SHA256).Hash.ToLowerInvariant()
    "$setupHash  FastTaskMgr-Setup.exe" | Set-Content $setupSha
    Write-SignedUpdateManifest -Version $newVersion -SetupPath $setupArtifact -ManifestPath $setupManifest -SignaturePath $setupManifestSig
}
elseif ($env:GITHUB_ACTIONS -eq "true") {
    throw "Inno Setup 6 is required to build FastTaskMgr-Setup.exe."
}
else {
    Write-Warning "Inno Setup 6 not found; skipped FastTaskMgr-Setup.exe."
    Remove-Item $setupArtifact, $setupSha, $setupManifest, $setupManifestSig -Force -ErrorAction SilentlyContinue
}

Write-Host "Published $artifactExe ($newVersion)" -ForegroundColor Green
