$ErrorActionPreference = "Stop"

$Repo = if ($env:AMADEUS_REPO) { $env:AMADEUS_REPO } else { "AeternaGate/AMADEUS" }
$Version = if ($env:AMADEUS_VERSION) { $env:AMADEUS_VERSION } else { "latest" }
$HomeDir = if ($env:AMADEUS_HOME) { $env:AMADEUS_HOME } else { Join-Path $env:LOCALAPPDATA "amadeus-home" }
$BinDir = Join-Path $HomeDir "bin"
$PointerDir = Join-Path $env:APPDATA "amadeus"
$PointerFile = Join-Path $PointerDir "home.path"

$Target = "x86_64-pc-windows-msvc"
$Archive = "amadeus-$Target.zip"
$BaseUrl = if ($Version -eq "latest") {
    "https://github.com/$Repo/releases/latest/download"
} else {
    "https://github.com/$Repo/releases/download/$Version"
}

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("amadeus-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

try {
    $ArchivePath = Join-Path $TmpDir $Archive
    $ChecksumPath = Join-Path $TmpDir "$Archive.sha256"

    Write-Host "Downloading AMADEUS ($Target) from $BaseUrl..."
    Invoke-WebRequest -UseBasicParsing -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath
    Invoke-WebRequest -UseBasicParsing -Uri "$BaseUrl/$Archive.sha256" -OutFile $ChecksumPath

    $ExpectedSha = ((Get-Content -Raw $ChecksumPath).Trim() -split "\s+")[0].ToLowerInvariant()
    $ActualSha = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ExpectedSha -ne $ActualSha) {
        throw "SHA-256 verification failed (expected $ExpectedSha, got $ActualSha)"
    }
    Write-Host "Verified SHA-256: $ActualSha"

    New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
    New-Item -ItemType Directory -Force -Path $PointerDir | Out-Null

    $ExtractDir = Join-Path $TmpDir "extract"
    Expand-Archive -Path $ArchivePath -DestinationPath $ExtractDir -Force

    foreach ($exe in @("amadeus.exe", "amadeus-daemon.exe")) {
        $Found = Get-ChildItem -Path $ExtractDir -Filter $exe -Recurse | Select-Object -First 1
        if (-not $Found) {
            throw "Missing $exe in release archive"
        }
        Copy-Item -Force $Found.FullName (Join-Path $BinDir $exe)
    }

    if (-not (Test-Path $PointerFile)) {
        [System.IO.File]::WriteAllText($PointerFile, "$HomeDir`n", [System.Text.UTF8Encoding]::new($false))
    }

    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $PathParts = if ($UserPath) { $UserPath -split ";" | Where-Object { $_ -ne "" } } else { @() }
    if ($PathParts -notcontains $BinDir) {
        $NewPath = ($PathParts + $BinDir) -join ";"
        [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
        $env:Path = "$BinDir;$env:Path"
        Write-Host "Added $BinDir to User PATH."
    }

    Write-Host "AMADEUS installed to $BinDir. Run 'amadeus' to start."
}
finally {
    if (Test-Path $TmpDir) {
        Remove-Item -Recurse -Force $TmpDir
    }
}
