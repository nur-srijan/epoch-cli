$ErrorActionPreference = "Stop"

$Repo = "nur-srijan/epoch-cli"
$BinName = "epoch.exe"
$Target = "x86_64-pc-windows-msvc"
$Archive = "epoch-$Target.zip"
$InstallDir = if ($env:EPOCH_INSTALL_DIR) { $env:EPOCH_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "epoch\bin" }
$Version = if ($env:EPOCH_VERSION) { $env:EPOCH_VERSION } else { "latest" }

if ($Version -eq "latest") {
    $BaseUrl = "https://github.com/$Repo/releases/latest/download"
} else {
    $Tag = if ($Version.StartsWith("v")) { $Version } else { "v$Version" }
    $BaseUrl = "https://github.com/$Repo/releases/download/$Tag"
}

$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("epoch-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TempDir | Out-Null

try {
    $ArchivePath = Join-Path $TempDir $Archive
    $SumsPath = Join-Path $TempDir "SHA256SUMS"

    Write-Host "Downloading $Archive ($Version)..."
    Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath -UseBasicParsing
    Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS" -OutFile $SumsPath -UseBasicParsing

    $Expected = $null
    foreach ($Line in Get-Content $SumsPath) {
        if ($Line -match "^([0-9a-fA-F]{64})\s+\*?$([regex]::Escape($Archive))$") {
            $Expected = $Matches[1].ToLowerInvariant()
            break
        }
    }

    if (-not $Expected) {
        throw "Checksum entry for '$Archive' not found in SHA256SUMS."
    }

    $Actual = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($Actual -ne $Expected) {
        throw "SHA-256 checksum mismatch for $Archive (expected $Expected, got $Actual)."
    }
    Write-Host "Checksum verified (SHA-256)."

    Expand-Archive -Path $ArchivePath -DestinationPath $TempDir -Force
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    $InstallPath = Join-Path $InstallDir $BinName
    Copy-Item -Path (Join-Path $TempDir $BinName) -Destination $InstallPath -Force

    Write-Host "Installed epoch to $InstallPath"

    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $PathParts = if ($UserPath) { $UserPath -split ";" } else { @() }
    if ($PathParts -notcontains $InstallDir) {
        $NewPath = if ($UserPath) { "$UserPath;$InstallDir" } else { $InstallDir }
        [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
        Write-Host ""
        Write-Host "Added $InstallDir to your user PATH. Restart your terminal to use 'epoch'."
    }
} finally {
    if (Test-Path $TempDir) {
        Remove-Item -Recurse -Force $TempDir
    }
}
