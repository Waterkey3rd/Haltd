# Builds the Windows package into release/. Needs Rust (MSVC) and Node on this
# machine only; the result needs neither.
# Usage: powershell -ExecutionPolicy Bypass -File scripts\release-windows.ps1 [-PreRelease] [-Preview]

param(
    [switch]$PreRelease,
    [switch]$Preview
)

$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
if ($env:CI -ne "true") {
    $env:npm_config_cache = Join-Path $root ".cache\npm"
}

function Invoke-Step([string]$Directory, [string]$Program, [string[]]$Arguments) {
    Push-Location $Directory
    try {
        & $Program @Arguments
        $code = $LASTEXITCODE
        if ($code -ne 0) { Write-Host "FAILED: $Program $Arguments"; exit 1 }
    } finally {
        Pop-Location
    }
}

foreach ($project in "webui", "vscode-ext") {
    if (-not (Test-Path "$project\node_modules")) {
        Invoke-Step $project "npm.cmd" @("ci", "--no-audit", "--no-fund")
    }
}
# The web UI is embedded in the executable, so it has to be built first.
Invoke-Step "webui" "npm.cmd" @("run", "build")
Invoke-Step "vscode-ext" "npm.cmd" @("run", "typecheck")
Invoke-Step "vscode-ext" "npm.cmd" @("run", "build")

$version = (Get-Content "vscode-ext\package.json" -Raw -Encoding UTF8 | ConvertFrom-Json).version
$gitSha = ""
try {
    $gitSha = (& git -C $root rev-parse --short=8 HEAD 2>$null).Trim()
} catch {
    $gitSha = ""
}
if ($env:HALTD_BUILD_ID) {
    $buildId = $env:HALTD_BUILD_ID.Trim()
} elseif ($gitSha) {
    $buildId = "$version+$gitSha"
} else {
    $buildId = "haltd-$version"
}

# A static C runtime, so the target machine needs no Visual C++ redistributable.
$env:RUSTFLAGS = "-C target-feature=+crt-static"
$env:HALTD_BUILD_ID = $buildId
try {
    Invoke-Step "." "cargo" @("build", "--profile", "dist", "-p", "haltd", "--locked")
} finally {
    Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
}

$actualVer = (& ".\target\dist\haltd.exe" --version).Trim()
if ($actualVer -ne "haltd $version") {
    Write-Host "Expected 'haltd $version', got '$actualVer'"
    exit 1
}

if ($Preview) {
    $previewOut = Join-Path $root "release\preview"
    New-Item -ItemType Directory -Force $previewOut | Out-Null
    $vsix = "$previewOut\haltd-$version-preview-win32-x64.vsix"
    $stage = Join-Path $root "target\preview-vsix-stage"
    $utf8NoBom = [System.Text.UTF8Encoding]::new($false)
    try {
        if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
        New-Item -ItemType Directory -Force "$stage\bin" | Out-Null
        foreach ($item in @("package.json", "package.nls.json", "package.nls.zh-cn.json", "icon.png", "LICENSE", "NOTICE", "README.md", ".vscodeignore", "dist", "l10n", "media", "resources")) {
            if (Test-Path "vscode-ext\$item") { Copy-Item "vscode-ext\$item" "$stage\$item" -Recurse -Force }
        }
        Copy-Item "target\dist\haltd.exe" "$stage\bin\haltd.exe"
        $pkg = Get-Content "$stage\package.json" -Raw -Encoding UTF8 | ConvertFrom-Json
        $pkg.name = "haltd-preview"
        $pkg.displayName = "Haltd Embedded Preview"
        $pkg | Add-Member -NotePropertyName haltdChannel -NotePropertyValue "preview" -Force
        $pkg | Add-Member -NotePropertyName haltdHttpPort -NotePropertyValue 47210 -Force
        $pkg | Add-Member -NotePropertyName haltdDapPort -NotePropertyValue 47211 -Force
        $pkg | Add-Member -NotePropertyName haltdProtocolVersion -NotePropertyValue 2 -Force
        $pkg | Add-Member -NotePropertyName haltdBuildId -NotePropertyValue $buildId -Force
        [System.IO.File]::WriteAllText("$stage\package.json", (($pkg | ConvertTo-Json -Depth 32) + "`n"), $utf8NoBom)
        foreach ($nlsName in @("package.nls.json", "package.nls.zh-cn.json")) {
            $nlsPath = Join-Path $stage $nlsName
            if (Test-Path $nlsPath) {
                $nlsText = [System.IO.File]::ReadAllText($nlsPath, $utf8NoBom)
                $nlsText = $nlsText.Replace("WaterKeyqwq.haltd-embedded%23haltd.getStarted", "WaterKeyqwq.haltd-preview%23haltd.getStarted")
                [System.IO.File]::WriteAllText($nlsPath, $nlsText, $utf8NoBom)
            }
        }
        $vsceArgs = @(
            "--yes", "@vscode/vsce@4", "package", "--target", "win32-x64",
            "--baseImagesUrl", "https://raw.githubusercontent.com/Waterkey3rd/Haltd/main/vscode-ext",
            "--no-dependencies", "--out", $vsix
        )
        if ($PreRelease) { $vsceArgs += "--pre-release" }
        Invoke-Step $stage "npx.cmd" $vsceArgs
    } finally {
        if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
    }
    Get-ChildItem $vsix | Select-Object FullName, Length | Format-Table -AutoSize
    Get-FileHash $vsix -Algorithm SHA256 | Format-Table Algorithm, Hash, Path -AutoSize
    exit 0
}

$name = "haltd-$version-windows-x64"
$output = Join-Path $root "release\$name"
$cliZip = Join-Path $root "release\haltd-$version-cli-windows-x64.zip"
$bundleZip = Join-Path $root "release\$name.zip"
foreach ($stale in @($output, $cliZip, $bundleZip)) {
    if (Test-Path $stale) { Remove-Item $stale -Recurse -Force -Confirm:$false }
}
New-Item -ItemType Directory -Force $output | Out-Null
Copy-Item "target\dist\haltd.exe" "$output\haltd.exe"
Copy-Item "docs\usage.md" "$output\README.md"
Copy-Item "docs\usage.en.md" "$output\README.en.md"
Copy-Item "LICENSE" "$output\LICENSE"
Copy-Item "NOTICE" "$output\NOTICE"

$vsix = "$output\haltd-$version-win32-x64.vsix"
try {
    if (Test-Path "vscode-ext\bin") { Remove-Item "vscode-ext\bin" -Recurse -Force }
    New-Item -ItemType Directory -Force "vscode-ext\bin" | Out-Null
    Copy-Item "target\dist\haltd.exe" "vscode-ext\bin\haltd.exe"
    $vsceArgs = @(
        "--yes", "@vscode/vsce@4", "package", "--target", "win32-x64",
        "--baseImagesUrl", "https://raw.githubusercontent.com/Waterkey3rd/Haltd/main/vscode-ext",
        "--no-dependencies", "--out", $vsix
    )
    if ($PreRelease) {
        $vsceArgs += "--pre-release"
    }
    Invoke-Step "vscode-ext" "npx.cmd" $vsceArgs
} finally {
    if (Test-Path "vscode-ext\bin") { Remove-Item "vscode-ext\bin" -Recurse -Force }
}

Compress-Archive -Path "$output\haltd.exe", "$output\README.md", "$output\README.en.md", "$output\LICENSE", "$output\NOTICE" -DestinationPath $cliZip -Force
Compress-Archive -Path $output -DestinationPath "release\$name.zip" -Force
Get-ChildItem "release", $output -File | Select-Object FullName, Length | Format-Table -AutoSize
Get-FileHash "release\$name.zip", $cliZip, $vsix -Algorithm SHA256 | Format-Table Algorithm, Hash, Path -AutoSize
