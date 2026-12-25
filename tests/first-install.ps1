param(
    [Parameter(Mandatory = $true)]
    [ValidateSet("Fixture", "Integration")]
    [string]$Mode,
    [string]$BridgeBin = "",
    [string]$HostBin = "",
    [string]$AutoBin = "",
    [string]$AutoUiToolBin = "",
    [string]$TrustFile = "",
    [string]$OutputJson = ""
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$PyScript = Join-Path $PSScriptRoot "first_install.py"

if (-not (Test-Path -LiteralPath $PyScript -PathType Leaf)) {
    throw "preparation failure: missing $PyScript"
}

$DefaultBridge = Join-Path $RepoRoot "bridge\target\debug\auto-store-bridge.exe"
$ResolvedBridge = if ($BridgeBin -ne "") { $BridgeBin } else { $DefaultBridge }
if (-not (Test-Path -LiteralPath $ResolvedBridge -PathType Leaf)) {
    throw "preparation failure: auto-store-bridge not prepared at $ResolvedBridge (run: cargo build --offline --manifest-path bridge/Cargo.toml)"
}

$Python = Get-Command python -ErrorAction SilentlyContinue
if (-not $Python) {
    $Python = Get-Command python3 -ErrorAction SilentlyContinue
}
if (-not $Python) {
    throw "preparation failure: python interpreter not found on PATH"
}

$PyArgs = @($PyScript, "--mode", $Mode.ToLowerInvariant(), "--bridge", $ResolvedBridge)
if ($HostBin -ne "") { $PyArgs += @("--host", $HostBin) }
if ($AutoBin -ne "") { $PyArgs += @("--auto", $AutoBin) }
if ($AutoUiToolBin -ne "") { $PyArgs += @("--auto-ui-tool", $AutoUiToolBin) }
if ($TrustFile -ne "") { $PyArgs += @("--trust", $TrustFile) }
if ($OutputJson -ne "") { $PyArgs += @("--output", $OutputJson) }

& $Python.Source @PyArgs
exit $LASTEXITCODE
