param(
    [ValidatePattern('^\d+\.\d+\.\d+\.\d+$')]
    [string]$Version,

    [string]$Message
)

$ErrorActionPreference = "Stop"

# The version lives in rust/VERSION for FastTaskMgr Rust, and in the C# project file for the
# .NET FastTaskMgr (commits without the rust folder). This script handles both. FastTaskMgr
# Rust is released from master, tagged rust-v<version>, and its newest release becomes the
# repository's latest release. The .NET app, tagged v<version>, is no longer released; its
# last release is v0.1.0.47.
$rustVersionPath = Join-Path $PSScriptRoot "rust\VERSION"
$csprojPath = Join-Path $PSScriptRoot "src\FastTaskMgr\FastTaskMgr.csproj"
$useRust = Test-Path $rustVersionPath

function RunGit {
    & git @args
    if ($LASTEXITCODE -ne 0) {
        throw "git $($args -join ' ') failed"
    }
}

function Get-VersionFromContent {
    param([string]$Content, [string]$Source)

    if ($useRust) {
        if ($Content.Trim() -notmatch '^(\d+)\.(\d+)\.(\d+)\.(\d+)$') {
            throw "No x.y.z.w version in $Source"
        }
    }
    elseif ($Content -notmatch '<AssemblyVersion>(\d+)\.(\d+)\.(\d+)\.(\d+)</AssemblyVersion>') {
        throw "AssemblyVersion not found in $Source"
    }

    [version]"$($matches[1]).$($matches[2]).$($matches[3]).$($matches[4])"
}

function Get-CurrentVersion {
    $path = if ($useRust) { $rustVersionPath } else { $csprojPath }
    Get-VersionFromContent (Get-Content $path -Raw) $path
}

function Set-ProjectVersion {
    if ($useRust) {
        [System.IO.File]::WriteAllText($rustVersionPath, "$Version`n")
        return
    }

    $content = Get-Content $csprojPath -Raw
    $content = $content -replace '<AssemblyVersion>.*?</AssemblyVersion>', "<AssemblyVersion>$Version</AssemblyVersion>"
    $content = $content -replace '<FileVersion>.*?</FileVersion>', "<FileVersion>$Version</FileVersion>"
    Set-Content $csprojPath -Value $content -NoNewline
}

function Get-DefaultReleaseVersion {
    $current = Get-CurrentVersion
    $headPath = if ($useRust) { "rust/VERSION" } else { "src/FastTaskMgr/FastTaskMgr.csproj" }
    $headContent = git show "HEAD:$headPath" 2>$null
    if ($LASTEXITCODE -eq 0 -and $headContent) {
        $headVersion = Get-VersionFromContent ($headContent -join "`n") "HEAD:$headPath"
        if ($current -gt $headVersion) {
            return $current.ToString()
        }
    }

    "$($current.Major).$($current.Minor).$($current.Build).$($current.Revision + 1)"
}

function Get-GeneratedCommitBody {
    $lines = git diff --cached --name-status
    if ($LASTEXITCODE -ne 0) {
        throw "Could not inspect staged changes."
    }

    if (!$lines) {
        return "Automated release."
    }

    $items = foreach ($line in $lines) {
        $parts = $line -split "`t"
        $status = $parts[0]
        $path = $parts[-1]
        $verb = switch -Regex ($status) {
            '^A' { "Added"; break }
            '^D' { "Removed"; break }
            '^R' { "Renamed"; break }
            default { "Updated" }
        }
        "- $verb $path"
    }

    "Changes:`n" + ($items -join "`n")
}

function Update-ChangelogForRelease {
    param([string]$ReleaseVersion)

    $changelogPath = Join-Path $PSScriptRoot "CHANGELOG.md"
    if (!(Test-Path $changelogPath)) {
        return $false
    }

    $content = Get-Content $changelogPath -Raw
    $match = [regex]::Match($content, '(?ms)^## Unreleased\s*?\r?\n(.*?)(?=^## |\z)')
    if (!$match.Success) {
        return $false
    }

    $placeholder = '- Add upcoming user-visible changes here before tagging a release.'
    $entries = @(($match.Groups[1].Value -split '\r?\n') | Where-Object { $_.TrimEnd() -and $_.Trim() -ne $placeholder })
    if (!($entries | Where-Object { $_ -match '^\s*[-*] ' })) {
        return $false
    }

    $date = Get-Date -Format 'yyyy-MM-dd'
    $newBlock = "## Unreleased`n`n$placeholder`n`n## $ReleaseVersion - $date`n`n" + ($entries -join "`n") + "`n`n"
    $content = $content.Substring(0, $match.Index) + $newBlock + $content.Substring($match.Index + $match.Length)
    Set-Content $changelogPath -Value $content -NoNewline
    return $true
}

if ([string]::IsNullOrWhiteSpace($Version)) {
    $Version = Get-DefaultReleaseVersion
}

$tag = if ($useRust) { "rust-v$Version" } else { "v$Version" }
$setupName = if ($useRust) { "FastTaskMgrRust-Setup.exe" } else { "FastTaskMgr-Setup.exe" }
Write-Host "Releasing $tag" -ForegroundColor Cyan

$branch = (git branch --show-current).Trim()
if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($branch)) {
    throw "Could not determine the current branch."
}

$origin = (git remote get-url origin).Trim()
if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($origin)) {
    throw "No git remote named origin is configured."
}

$null = git rev-parse -q --verify "refs/tags/$tag" 2>$null
if ($LASTEXITCODE -eq 0) {
    throw "Local tag $tag already exists."
}

$remoteTag = git ls-remote --tags origin "refs/tags/$tag"
if ($LASTEXITCODE -ne 0) {
    throw "Could not check remote tags."
}
if (![string]::IsNullOrWhiteSpace($remoteTag)) {
    throw "Remote tag $tag already exists."
}

Set-ProjectVersion

if (Update-ChangelogForRelease $Version) {
    Write-Host "Promoted CHANGELOG.md Unreleased notes to $Version" -ForegroundColor Cyan
}
else {
    Write-Host "CHANGELOG.md has no Unreleased notes; GitHub release notes will be auto-generated." -ForegroundColor Yellow
}

RunGit add -A

git diff --cached --quiet
if ($LASTEXITCODE -eq 1) {
    if ([string]::IsNullOrWhiteSpace($Message)) {
        RunGit commit -m "Release $tag" -m (Get-GeneratedCommitBody)
    }
    else {
        RunGit commit -m $Message
    }
}
elseif ($LASTEXITCODE -ne 0) {
    throw "Could not inspect staged changes."
}

RunGit push -u origin $branch
RunGit tag $tag
RunGit push origin $tag

Write-Host "Pushed $branch and $tag. GitHub Actions will run the tests, then build and upload $setupName." -ForegroundColor Green
