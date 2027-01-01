#!/usr/bin/env pwsh
# scripts/install.ps1
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Deterministic installer for LocAIlity on Windows (PowerShell 5.1+ and pwsh 7+).
#
# Downloads the release zip and SHA256SUMS, verifies the digest (fail-closed),
# installs locaility-gateway.exe into BinDir, and creates the six multi-call
# entry points (locaility, locaility-node, llm-use, llm-ask, llm-find,
# locaility-mcp).
#
# Usage:
#   scripts\install.ps1 [-Version X.Y.Z] [-BinDir DIR] [-Repo OWNER/REPO]
#                       [-FromSource] [-DryRun] [-Yes] [-NoVerify]
#
# Environment:
#   LOCAILITY_RELEASE_VERSION  Version used when -Version is not passed.
#   LOCAILITY_RELEASE_BASE_URL Base URL for release assets (mirrors or CI).
#   LOCAILITY_ARCHIVE_DIR      Local directory containing the release zip and
#                              SHA256SUMS (offline install and CI testing).

[CmdletBinding()]
param(
    [string]$Version = "",
    [string]$BinDir = "",
    [string]$Repo = "TunedChaos/locaility",
    [switch]$FromSource,
    [switch]$DryRun,
    [switch]$Yes,
    [switch]$NoVerify
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {
}

if (-not $Version) {
    if ($env:LOCAILITY_RELEASE_VERSION) {
        $Version = $env:LOCAILITY_RELEASE_VERSION
    } else {
        $Version = "latest"
    }
}
if (-not $BinDir) {
    $baseLocal = if ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { $HOME }
    $BinDir = Join-Path $baseLocal "LocAIlity\bin"
}

$Program = "locaility-gateway"
$ArchiveBinary = "locaility-gateway.exe"
$CheckSumFile = "SHA256SUMS"
$TargetTriple = "x86_64-pc-windows-msvc"

# Multi-call link name -> gateway subcommand (matches gateway/src/cli_install_win.rs).
$MultiCallMap = @(
    @{ Name = "locaility";      Subcmd = "kit" },
    @{ Name = "locaility-node"; Subcmd = "node" },
    @{ Name = "llm-use";        Subcmd = "use" },
    @{ Name = "llm-ask";        Subcmd = "ask" },
    @{ Name = "llm-find";       Subcmd = "find" },
    @{ Name = "locaility-mcp";  Subcmd = "mcp" }
)

$script:TmpDir = $null

function Write-Info { param([string]$Message) Write-Host $Message }
function Write-Warn { param([string]$Message) Write-Warning $Message }

function Invoke-Cleanup {
    if ($script:TmpDir -and (Test-Path -LiteralPath $script:TmpDir)) {
        Remove-Item -LiteralPath $script:TmpDir -Recurse -Force -ErrorAction SilentlyContinue
        $script:TmpDir = $null
    }
}

function Stop-Install {
    param([Parameter(Mandatory)][string]$Message, [int]$Code = 1)
    Write-Error $Message
    Invoke-Cleanup
    exit $Code
}

function Invoke-Step {
    param([Parameter(Mandatory)][string]$Description, [scriptblock]$Action)
    if ($DryRun) {
        Write-Host "[dry-run] $Description"
        return
    }
    & $Action
}

function Get-RepoRoot {
    $candidates = @()
    if ($PSScriptRoot) {
        try { $candidates += (Resolve-Path (Join-Path $PSScriptRoot "..")).Path } catch { }
    }
    $candidates += (Get-Location).ProviderPath
    foreach ($candidate in $candidates) {
        $hasMarkers = (Test-Path (Join-Path $candidate "VERSION")) -and (Test-Path (Join-Path $candidate "rules\local-first.md"))
        $hasManifest = (Test-Path (Join-Path $candidate "Cargo.toml")) -or (Test-Path (Join-Path $candidate "gateway\Cargo.toml"))
        if ($hasMarkers -and $hasManifest) {
            return $candidate
        }
    }
    return $null
}

function Resolve-LatestVersion {
    param([string]$Repository)
    $uri = "https://api.github.com/repos/$Repository/releases/latest"
    try {
        $release = Invoke-RestMethod -Uri $uri -Headers @{ "User-Agent" = "locaility-installer"; "Accept" = "application/vnd.github+json" } -UseBasicParsing
        if ($release.tag_name) {
            return ($release.tag_name -replace '^v', '')
        }
    } catch {
        Write-Warn "Could not resolve latest release: $($_.Exception.Message)"
    }
    return $null
}

function Fetch-Asset {
    param([Parameter(Mandatory)][string]$FileName, [Parameter(Mandatory)][string]$Destination)
    if ($env:LOCAILITY_ARCHIVE_DIR) {
        $src = Join-Path $env:LOCAILITY_ARCHIVE_DIR $FileName
        if (-not (Test-Path -LiteralPath $src)) {
            Stop-Install "Local archive file missing: $src"
        }
        Copy-Item -LiteralPath $src -Destination $Destination -Force
        return
    }
    $baseUrl = if ($env:LOCAILITY_RELEASE_BASE_URL) {
        $env:LOCAILITY_RELEASE_BASE_URL.TrimEnd("/")
    } else {
        "https://github.com/$Repo/releases/download/v$Version"
    }
    $uri = "$baseUrl/$FileName"
    if ($uri -like "file://*") {
        $localPath = ($uri -replace "^file:///", "" -replace "^file://", "") -replace "/", "\"
        Copy-Item -LiteralPath $localPath -Destination $Destination -Force
        return
    }
    Invoke-WebRequest -Uri $uri -OutFile $Destination -UseBasicParsing
}

function Test-Checksum {
    param([Parameter(Mandatory)][string]$ArchivePath, [Parameter(Mandatory)][string]$CheckSumPath)
    $name = Split-Path -Leaf $ArchivePath
    $expected = $null
    foreach ($line in Get-Content -LiteralPath $CheckSumPath) {
        if (-not $line.Trim()) { continue }
        $parts = $line.Trim() -split "\s+", 2
        if ($parts.Count -lt 2) { continue }
        $entryName = ($parts[1].Trim() -replace "^\*", "") -replace "^\./", ""
        if ($entryName -eq $name) {
            $expected = $parts[0].Trim().ToLowerInvariant()
            break
        }
    }
    if (-not $expected) {
        Stop-Install "No $CheckSumFile entry for $name; refusing to install unverified binaries."
    }
    $actual = (Get-FileHash -LiteralPath $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($expected -ne $actual) {
        Stop-Install "SHA256 mismatch for $name (expected $expected, actual $actual). Nothing was installed."
    }
    Write-Info "SHA256 verified: $name"
}

function Install-Binary {
    param([Parameter(Mandatory)][string]$Source)
    Invoke-Step -Description "mkdir $BinDir" -Action {
        New-Item -ItemType Directory -Path $BinDir -Force | Out-Null
    }
    $target = Join-Path $BinDir $ArchiveBinary
    Invoke-Step -Description "install $Source -> $target" -Action {
        $staging = Join-Path $BinDir "$Program.$PID.tmp"
        Copy-Item -LiteralPath $Source -Destination $staging -Force
        Move-Item -LiteralPath $staging -Destination $target -Force
    }
}

function New-MultiCallEntry {
    param([Parameter(Mandatory)][string]$Name, [Parameter(Mandatory)][string]$Subcmd)
    $targetExe = Join-Path $BinDir $ArchiveBinary
    $linkExe = Join-Path $BinDir "$Name.exe"
    $shim = Join-Path $BinDir "$Name.cmd"

    Invoke-Step -Description "link $Name -> $ArchiveBinary ($Subcmd)" -Action {
        if (Test-Path -LiteralPath $linkExe) { Remove-Item -LiteralPath $linkExe -Force }
        if (Test-Path -LiteralPath $shim) { Remove-Item -LiteralPath $shim -Force }

        try {
            New-Item -ItemType SymbolicLink -Path $linkExe -Target $targetExe -ErrorAction Stop | Out-Null
            Write-Info "linked $Name.exe -> $ArchiveBinary"
            return
        } catch {
        }
        try {
            New-Item -ItemType HardLink -Path $linkExe -Value $targetExe -ErrorAction Stop | Out-Null
            Write-Info "hardlinked $Name.exe -> $ArchiveBinary"
            return
        } catch {
        }

        $content = "@echo off`r`n`"%~dp0$ArchiveBinary`" $Subcmd %*`r`n"
        [System.IO.File]::WriteAllText($shim, $content, [System.Text.Encoding]::ASCII)
        Write-Info "shimmed $Name.cmd -> $ArchiveBinary $Subcmd"
    }
}

function Build-FromSource {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        Stop-Install "cargo not found in PATH. Install Rust from https://rustup.rs and retry."
    }
    $root = Get-RepoRoot
    if (-not $root) {
        if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
            Stop-Install "No local checkout found and git is not available."
        }
        $script:TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) "locaility-src-$PID"
        $root = Join-Path $script:TmpDir "locaility"
        Invoke-Step -Description "git clone https://github.com/$Repo.git $root" -Action {
            New-Item -ItemType Directory -Path $script:TmpDir -Force | Out-Null
            & git clone --depth 1 "https://github.com/$Repo.git" $root
            if ($LASTEXITCODE -ne 0) { throw "git clone failed" }
            if ($Version -ne "latest") {
                $clean = $Version -replace '^v', ''
                & git -C $root fetch --depth 1 origin "refs/tags/v${clean}:refs/tags/v${clean}"
                if ($LASTEXITCODE -eq 0) { & git -C $root checkout "v${clean}" }
            }
        }
    } else {
        Write-Info "Building from local checkout at $root"
    }
    $crateDir = if (Test-Path (Join-Path $root "Cargo.toml")) { $root } else { Join-Path $root "gateway" }
    Invoke-Step -Description "cargo build --release --locked (in $crateDir)" -Action {
        Push-Location $crateDir
        try {
            & cargo build --release --locked
            if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
        } finally {
            Pop-Location
        }
    }
    return (Join-Path $crateDir "target\release\$ArchiveBinary")
}

try {
    if ($NoVerify) {
        Write-Warn "-NoVerify disables SHA256 verification of downloaded assets."
    }
    if (-not $FromSource) {
        if ($Version -eq "latest") {
            if ($env:LOCAILITY_ARCHIVE_DIR) {
                Stop-Install "Pass -Version X.Y.Z when installing from LOCAILITY_ARCHIVE_DIR."
            }
            $resolved = Resolve-LatestVersion -Repository $Repo
            if ($resolved) {
                $Version = $resolved
            } elseif ($DryRun) {
                Write-Warn "Could not resolve latest release; using literal 'latest' for dry-run."
            } else {
                Stop-Install "Could not resolve latest release. Pass -Version X.Y.Z or -FromSource."
            }
        }
        $Version = $Version -replace '^v', ''
    }

    $upgrade = Test-Path -LiteralPath (Join-Path $BinDir $ArchiveBinary)
    $archiveName = "locaility-v$Version-$TargetTriple.zip"

    Write-Info "LocAIlity installer"
    Write-Info "  repository: $Repo"
    Write-Info "  version:    v$Version"
    Write-Info "  bin dir:    $BinDir"
    Write-Info ("  action:     " + $(if ($upgrade) { "upgrade over existing install" } else { "fresh install" }))

    if ($FromSource) {
        $sourceBinary = Build-FromSource
    } elseif ($DryRun) {
        Write-Host "[dry-run] fetch $archiveName"
        Write-Host "[dry-run] fetch $CheckSumFile"
        if (-not $NoVerify) { Write-Host "[dry-run] verify SHA256 of $archiveName" }
        $sourceBinary = "<extracted>\$ArchiveBinary"
    } else {
        $script:TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("locaility-install-" + [Guid]::NewGuid().ToString("N"))
        New-Item -ItemType Directory -Path $script:TmpDir -Force | Out-Null
        $archivePath = Join-Path $script:TmpDir $archiveName
        $checksumPath = Join-Path $script:TmpDir $CheckSumFile

        Write-Info "Fetching $archiveName ..."
        Fetch-Asset -FileName $archiveName -Destination $archivePath
        if (-not $NoVerify) {
            Write-Info "Fetching $CheckSumFile ..."
            Fetch-Asset -FileName $CheckSumFile -Destination $checksumPath
            Test-Checksum -ArchivePath $archivePath -CheckSumPath $checksumPath
        }
        $extractDir = Join-Path $script:TmpDir "extract"
        Expand-Archive -LiteralPath $archivePath -DestinationPath $extractDir -Force
        $sourceBinary = Join-Path $extractDir $ArchiveBinary
        if (-not (Test-Path -LiteralPath $sourceBinary)) {
            Stop-Install "$ArchiveBinary not found at archive root."
        }
        if (-not $DryRun) {
            $stateBase = if ($env:LOCAILITY_STATE) { $env:LOCAILITY_STATE } elseif ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA "locaility" } else { Join-Path $HOME ".local\state\locaility" }
            $licDir = Join-Path $stateBase "licenses"
            foreach ($doc in @("LICENSE", "LICENSE-APACHE", "NOTICE", "ATTRIBUTIONS.md", "DISCLAIMER.md", "THIRD_PARTY_NOTICES.md")) {
                $docSrc = Join-Path $extractDir $doc
                if (Test-Path -LiteralPath $docSrc) {
                    New-Item -ItemType Directory -Path $licDir -Force | Out-Null
                    Copy-Item -LiteralPath $docSrc -Destination (Join-Path $licDir $doc) -Force
                }
            }
        }
    }

    Install-Binary -Source $sourceBinary
    foreach ($entry in $MultiCallMap) {
        New-MultiCallEntry -Name $entry.Name -Subcmd $entry.Subcmd
    }

    if (-not $DryRun) {
        $installedExe = Join-Path $BinDir $ArchiveBinary
        $verOut = & $installedExe --version 2>$null
        Write-Info "Installed: $verOut"
    }
    if ($upgrade) {
        Write-Info "Next step: run 'locaility update' to refresh config and rules."
    } else {
        Write-Info "Next step: run 'locaility install' (primary device) or 'locaility install --role worker' (dedicated worker node)."
    }
} finally {
    Invoke-Cleanup
}
