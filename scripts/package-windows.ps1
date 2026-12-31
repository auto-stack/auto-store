[CmdletBinding(DefaultParameterSetName = 'Pacs')]
param(
    [Parameter(Mandatory)][string]$OutputDir,
    [Parameter(Mandatory, ParameterSetName = 'Pacs')][string]$Commit,
    [Parameter(Mandatory, ParameterSetName = 'Pacs')][string]$Tag,
    [Parameter(Mandatory, ParameterSetName = 'Portable')][switch]$PortableOnly,
    [string]$Version,
    [string]$Arch = 'x86_64',
    [string]$Launcher,
    [Parameter(ParameterSetName = 'Pacs')][string]$PatchFromDir,
    [Parameter(ParameterSetName = 'Pacs')][string]$Packager = $env:PACS_PACKAGER,
    [Parameter(ParameterSetName = 'Pacs')][string]$Products,
    [Parameter(ParameterSetName = 'Pacs')][string]$Approvals,
    [Parameter(ParameterSetName = 'Pacs')][string]$ReleaseNotes
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$pacFile = Join-Path $repoRoot 'pac.at'

# A Windows GUI process must be waited on explicitly. Keep its output off the
# packaging command's stdout, which belongs to the AutoPacs JSON response.
function Assert-DesktopCommand([string]$Executable, [string]$Argument, [string]$Expected) {
    $info = [System.Diagnostics.ProcessStartInfo]::new($Executable, $Argument)
    $info.WorkingDirectory = Split-Path -Parent $Executable
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = [System.Diagnostics.Process]::Start($info)
    try {
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit(60000)) {
            $process.Kill($true)
            $process.WaitForExit()
            throw "auto-store.exe $Argument timed out"
        }
        $result = $stdout.GetAwaiter().GetResult().Trim()
        $diagnostic = $stderr.GetAwaiter().GetResult().Trim()
        if ($process.ExitCode -ne 0 -or $result -cne $Expected) {
            throw "auto-store.exe $Argument failed (exit $($process.ExitCode), expected '$Expected', got '$result'). $diagnostic"
        }
    } finally {
        $process.Dispose()
    }
}

if ($Arch -cne 'x86_64') { throw 'Only windows/x86_64 is supported' }
if (-not $PortableOnly) {
    if ($Commit -cnotmatch '\A[0-9a-f]{40}\z') { throw '-Commit must be 40 lowercase hex characters' }
    $pacsRoot = Join-Path (Split-Path -Parent $repoRoot) 'auto-pacs'
    if (-not $Products) { $Products = Join-Path $pacsRoot 'catalog/products.at' }
    if (-not $Approvals) { $Approvals = Join-Path $pacsRoot 'catalog/approved-repositories.json' }
    $jsRuntime = Get-Command bun.exe,node.exe,bun.cmd -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $jsRuntime) { throw 'bun or node is required for AutoPacs packaging' }
}

$pacRaw = Get-Content -LiteralPath $pacFile -Raw -Encoding UTF8
if ($pacRaw -cnotmatch '(?m)^version:\s*"([^"]+)"\s*$') { throw 'Missing version in pac.at' }
$pacVersion = $Matches[1]
if ($PSBoundParameters.ContainsKey('Version') -and $Version -cne $pacVersion) {
    throw "-Version must match pac.at ($pacVersion)"
}
if (-not $Launcher) { $Launcher = Join-Path $repoRoot 'desktop/target/release/auto-store.exe' }
if (-not (Test-Path -LiteralPath $Launcher -PathType Leaf)) { throw "Missing desktop binary: $Launcher" }

# Test just the staged executable with no checkout, bridge or pac.at alongside it.
$stage = Join-Path ([IO.Path]::GetTempPath()) ("auto-store-win-pkg-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $stage | Out-Null
try {
    $stagedExe = Join-Path $stage 'auto-store.exe'
    Copy-Item -LiteralPath $Launcher -Destination $stagedExe
    Assert-DesktopCommand $stagedExe '--version' $pacVersion
    Assert-DesktopCommand $stagedExe '--self-check' "ok $pacVersion"
    if ([IO.Directory]::GetFileSystemEntries($stage).Length -ne 1) {
        throw 'The desktop self-check left unexpected files in the package directory'
    }

    if ($PortableOnly) {
        $outPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDir)
        [IO.Directory]::CreateDirectory($outPath) | Out-Null
        $destination = Join-Path $outPath 'auto-store.exe'
        [IO.File]::Copy($stagedExe, $destination, $false)
        Write-Output $destination
        return
    }

    $argsList = @(
        (Join-Path $pacsRoot 'scripts/package-payload.mjs'),
        '--input-dir', $stage,
        '--pac', $pacFile,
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
    if ($LASTEXITCODE -ne 0) { throw "package-payload.mjs exited with code $LASTEXITCODE" }
} finally {
    $dir = Get-Item -LiteralPath $stage -Force
    if ($dir.FullName -cne $stage -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Refusing cleanup of unexpected staging path: $stage"
    }
    Remove-Item -LiteralPath $stage -Recurse -Force
}
