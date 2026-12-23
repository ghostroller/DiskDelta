# Requires the release binaries and output of sh scripts/build-smartctl.sh windows.
$ErrorActionPreference = 'Stop'

function Assert-SmartctlVersion([string]$path) {
    $reported = & $path -V
    if ($LASTEXITCODE -ne 0 -or (@($reported)[0] -notmatch '^smartctl 7\.5(\s|$)')) {
        throw "Expected smartctl 7.5 at $path"
    }
}

Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $metadata = cargo metadata --locked --offline --no-deps --format-version 1 | ConvertFrom-Json
    $version = ($metadata.packages | Where-Object name -eq 'diskdelta').version
    if ($LASTEXITCODE -ne 0 -or $version -notmatch '^\d+\.\d+\.\d+$') {
        throw 'Expected a numeric DiskDelta release version in Cargo.toml'
    }

    $tool = 'target\smartctl\windows'
    $payload = @('smartctl.exe', 'smartmontools\COPYING', 'smartmontools\AUTHORS',
                 'smartmontools\build-smartctl.sh', 'smartmontools\smartmontools-7.5.tar.gz')
    foreach ($entry in $payload) {
        $path = Join-Path $tool $entry
        if (!(Test-Path -LiteralPath $path -PathType Leaf) -or (Get-Item -LiteralPath $path).Length -eq 0) {
            throw "Missing smartctl package file: $path"
        }
    }
    Assert-SmartctlVersion "$tool\smartctl.exe"

    $compiler = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
    if (!(Test-Path -LiteralPath $compiler)) {
        $compiler = (Get-Command ISCC.exe -ErrorAction Stop).Source
    }
    New-Item -ItemType Directory -Force -Path dist | Out-Null
    $base = "dist\DiskDelta-$version-windows-x86_64"
    & $compiler /Qp "/DDiskDeltaVersion=$version" packaging\windows\DiskDelta.iss
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed ($LASTEXITCODE)" }
    $info = (Get-Item -LiteralPath "$base-setup.exe").VersionInfo
    $fileVersion = $info.FileMajorPart, $info.FileMinorPart, $info.FileBuildPart, $info.FilePrivatePart
    if (($fileVersion -join '.') -ne "$version.0") {
        throw 'The installer file version does not match Cargo.toml'
    }

    $files = @('target\release\diskdelta.exe', 'target\release\diskdelta-gui.exe',
               'config.example.toml', 'packaging\windows\INSTALL.txt')
    Compress-Archive -LiteralPath ($files + "$tool\smartctl.exe" + "$tool\smartmontools") -DestinationPath "$base.zip" -Force

    # Inspect the portable package without installing anything or scanning disks.
    $temp = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
    New-Item -ItemType Directory -Path $temp | Out-Null
    try {
        Expand-Archive -LiteralPath "$base.zip" -DestinationPath $temp
        foreach ($file in $files) {
            $copy = Join-Path $temp (Split-Path -Leaf $file)
            if ((Get-FileHash -LiteralPath $file).Hash -ne (Get-FileHash -LiteralPath $copy).Hash) {
                throw "ZIP verification failed for $file"
            }
        }
        foreach ($entry in $payload) {
            $source = Join-Path $tool $entry
            $copy = Join-Path $temp $entry
            if ((Get-FileHash -LiteralPath $source).Hash -ne (Get-FileHash -LiteralPath $copy).Hash) {
                throw "ZIP verification failed for $entry"
            }
        }
        Assert-SmartctlVersion (Join-Path $temp 'smartctl.exe')
        $reported = & (Join-Path $temp 'diskdelta.exe') --version
        if ($LASTEXITCODE -ne 0 -or $reported -ne "diskdelta $version") {
            throw "Unexpected CLI version: $reported"
        }
        # A Windows GUI executable may run without a console or stdout.
        $gui = Start-Process -FilePath (Join-Path $temp 'diskdelta-gui.exe') -ArgumentList '--version' -Wait -PassThru
        if ($gui.ExitCode -ne 0) {
            throw "GUI version probe failed ($($gui.ExitCode))"
        }
    } finally {
        Remove-Item -LiteralPath $temp -Force -Recurse
    }
    Write-Host "Verified $base-setup.exe and $base.zip"
} finally {
    Pop-Location
}
