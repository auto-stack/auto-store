[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$OutputDir,
    [Parameter(Mandatory = $true)][string]$Commit,
    [Parameter(Mandatory = $true)][string]$Tag,
    [string]$Version,
    [string]$Arch = "x86_64",
    [string]$Bridge,
    [string]$Launcher,
    [string]$PatchFromDir,
    [string]$Packager = $env:PACS_PACKAGER,
    [string]$Products,
    [string]$Approvals,
    [string]$ReleaseNotes
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$pacsRoot = Join-Path (Split-Path -Parent $repoRoot) 'auto-pacs'

if ($Commit -notmatch '^[0-9a-f]{40}$') {
    throw "-Commit must be 40 lowercase hex characters"
}

if (-not $Products) { $Products = Join-Path $pacsRoot 'catalog/products.at' }
if (-not $Approvals) { $Approvals = Join-Path $pacsRoot 'catalog/approved-repositories.json' }
if (-not $Bridge) {
    $releaseBridge = Join-Path $repoRoot 'bridge/target/release/auto-store-bridge.exe'
    $debugBridge = Join-Path $repoRoot 'bridge/target/debug/auto-store-bridge.exe'
    $Bridge = if (Test-Path -LiteralPath $releaseBridge) { $releaseBridge } else { $debugBridge }
}
if (-not $Launcher) {
    $Launcher = Join-Path (Split-Path -Parent $Bridge) 'auto-store.exe'
}

if (-not (Test-Path -LiteralPath $Bridge)) { throw "missing auto-store-bridge binary: $Bridge" }
if (-not (Test-Path -LiteralPath $Launcher)) { throw "missing auto-store launcher binary: $Launcher" }

$jsRuntime = Get-Command bun -ErrorAction SilentlyContinue
if (-not $jsRuntime) { $jsRuntime = Get-Command node -ErrorAction SilentlyContinue }
if (-not $jsRuntime) { throw "bun or node is required to invoke auto-pacs/scripts/package-payload.mjs" }

$stage = Join-Path ([System.IO.Path]::GetTempPath()) ("auto-store-win-pkg-" + [System.Guid]::NewGuid().ToString("N"))
try {
    $inputDir = Join-Path $stage 'input'
    New-Item -ItemType Directory -Force -Path (Join-Path $inputDir 'src/front') | Out-Null
    New-Item -ItemType Directory -Force -Path (Join-Path $inputDir 'src/back') | Out-Null
    New-Item -ItemType Directory -Force -Path (Join-Path $inputDir 'vendor/themes') | Out-Null

    $pacRaw = [System.IO.File]::ReadAllText((Join-Path $repoRoot 'pac.at'), [System.Text.Encoding]::UTF8)
    $effectiveVersion = $Version
    if (-not $effectiveVersion) {
        if ($pacRaw -match 'version:\s*"([^"]+)"') {
            $effectiveVersion = $Matches[1]
        } else {
            $effectiveVersion = '0.1.0'
        }
    }
    $effectivePac = Join-Path $stage 'pac.at'
    $pacUpdated = [System.Text.RegularExpressions.Regex]::Replace(
        $pacRaw,
        'version:\s*"[^"]+"',
        "version: `"$effectiveVersion`"",
        1
    )
    [System.IO.File]::WriteAllText($effectivePac, $pacUpdated, [System.Text.UTF8Encoding]::new($false))

    Copy-Item -LiteralPath $Bridge -Destination (Join-Path $inputDir 'auto-store-bridge.exe')
    Copy-Item -LiteralPath $Launcher -Destination (Join-Path $inputDir 'auto-store.exe')
    Copy-Item -LiteralPath (Join-Path $repoRoot 'src/front/app.at') -Destination (Join-Path $inputDir 'src/front/app.at')
    Copy-Item -LiteralPath (Join-Path $repoRoot 'src/back/api.at') -Destination (Join-Path $inputDir 'src/back/api.at')
    Copy-Item -LiteralPath $effectivePac -Destination (Join-Path $inputDir 'pac.at')

    $themesSrc = Join-Path $repoRoot 'vendor/themes'
    Get-ChildItem -LiteralPath $themesSrc -File | ForEach-Object {
        if ($_.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
            throw "symlink is not allowed in vendor/themes: $($_.FullName)"
        }
        Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $inputDir "vendor/themes/$($_.Name)")
    }

    foreach ($mode in @('light', 'dark')) {
        $iconSrc = Join-Path $repoRoot "assets/icons/$mode"
        $iconDst = Join-Path $inputDir "assets/icons/$mode"
        New-Item -ItemType Directory -Force -Path $iconDst | Out-Null
        Get-ChildItem -LiteralPath $iconSrc -File | ForEach-Object {
            if ($_.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
                throw "symlink is not allowed in assets/icons/$mode: $($_.FullName)"
            }
            Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $iconDst $_.Name)
        }
    }

    $pkgScript = Join-Path $pacsRoot 'scripts/package-payload.mjs'
    $argsList = @(
        $pkgScript,
        '--input-dir', $inputDir,
        '--pac', $effectivePac,
        '--output-dir', $OutputDir,
        '--os', 'windows',
        '--arch', $Arch,
        '--commit', $Commit,
        '--tag', $Tag,
        '--entrypoint', 'auto-store.exe',
        '--emit-filemap',
        '--products', $Products,
        '--approvals', $Approvals
    )
    if ($Packager) { $argsList += @('--packager', $Packager) }
    if ($PatchFromDir) { $argsList += @('--patch-from-dir', $PatchFromDir) }
    if ($ReleaseNotes) { $argsList += @('--release-notes', $ReleaseNotes) }

    & $jsRuntime.Source @argsList
    if ($LASTEXITCODE -ne 0) {
        throw "package-payload.mjs exited with code $LASTEXITCODE"
    }
} finally {
    if (Test-Path -LiteralPath $stage) {
        Remove-Item -LiteralPath $stage -Recurse -Force
    }
}
