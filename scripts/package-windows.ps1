# Run under PowerShell after cargo build --locked --release --features gui --bins.
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $metadata = cargo metadata --locked --offline --no-deps --format-version 1 | ConvertFrom-Json
    $version = ($metadata.packages | Where-Object name -eq 'diskdelta').version
    if ($LASTEXITCODE -ne 0 -or $version -notmatch '^\d+\.\d+\.\d+$') {
        throw 'Expected a numeric DiskDelta release version in Cargo.toml'
    }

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
    Compress-Archive -LiteralPath $files -DestinationPath "$base.zip" -Force

    # Exercise the portable pair without running an installer, collector or scheduler.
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
