param([Parameter(Mandatory)][string] $AppDir)

$ErrorActionPreference = 'Stop'
$tools = Join-Path $AppDir '_internal/tools'
$adb = Join-Path $tools 'adb.exe'
$scrcpy = Join-Path $tools 'scrcpy.exe'
foreach ($asset in @(
    'DroidHub.exe',
    '_internal/certifi/cacert.pem',
    '_internal/desktop-build.json',
    '_internal/tools/scrcpy-server',
    '_internal/tools/AdbWinApi.dll',
    '_internal/tools/AdbWinUsbApi.dll',
    '_internal/tools/SDL3.dll',
    '_internal/tools/LICENSE.txt'
)) {
    if (-not (Test-Path -LiteralPath (Join-Path $AppDir $asset) -PathType Leaf)) {
        throw "Missing packaged file $asset"
    }
}

$manifest = Get-Content -LiteralPath (Join-Path $AppDir '_internal/desktop-build.json') -Raw | ConvertFrom-Json
if ($manifest.schema -ne 1 -or
    $manifest.commit -notmatch '^[0-9a-f]{40}$' -or
    $manifest.tracked_source_modified -ne $false -or
    -not $manifest.version -or -not $manifest.tools.adb -or -not $manifest.tools.scrcpy) {
    throw 'Invalid build metadata'
}

& $adb version
if ($LASTEXITCODE -ne 0) { throw "Bundled ADB exited with $LASTEXITCODE" }
& $scrcpy --version
if ($LASTEXITCODE -ne 0) { throw "Bundled scrcpy exited with $LASTEXITCODE" }

$control = Join-Path $env:RUNNER_TEMP ("scenario worker " + [guid]::NewGuid().ToString())
New-Item -ItemType Directory -Path $control | Out-Null
try {
    @{
        journal = Join-Path $control 'worker.sqlite3'
        adb_path = Join-Path $control 'missing-adb.exe'
        scenario = 'package_check'
        scenario_version = '1.0.0'
        request_id = 'packaged-worker-smoke'
        parent_run_id = $null
        targets = @('SMOKE-FIXTURE')
        params = @{ package = 'com.android.settings' }
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $control 'request.json') -Encoding utf8NoBOM
    $worker = Start-Process -FilePath (Join-Path $AppDir 'DroidHub.exe') -ArgumentList @('--scenario-worker', ('"' + $control + '"')) -PassThru
    if (-not $worker.WaitForExit(20000)) {
        Stop-Process -Id $worker.Id -Force
        throw 'Packaged USB scenario worker did not exit'
    }
    $response = Get-Content -LiteralPath (Join-Path $control 'response.json') -Raw | ConvertFrom-Json
    if ($worker.ExitCode -ne 1 -or $response.error -notlike '*missing-adb.exe*') {
        throw 'Packaged USB scenario worker did not report the missing ADB fixture'
    }
    Write-Host 'DroidHub USB scenario worker opened its journal and reported a missing ADB executable.'
} finally {
    Remove-Item -LiteralPath $control -Recurse -Force
}

$process = Start-Process -FilePath (Join-Path $AppDir 'DroidHub.exe') -WorkingDirectory $env:RUNNER_TEMP -PassThru
try {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        Start-Sleep -Milliseconds 250
        $process.Refresh()
    } until ($process.HasExited -or $process.MainWindowHandle -ne 0 -or $timer.Elapsed.TotalSeconds -ge 25)
    if ($process.HasExited) { throw "DroidHub exited early with $($process.ExitCode)" }
    if ($process.MainWindowTitle -notlike 'DroidHub') { throw "DroidHub main window did not appear" }
    if (-not $process.CloseMainWindow() -or -not $process.WaitForExit(15000)) {
        throw "DroidHub did not close cleanly"
    }
    if ($process.ExitCode -ne 0) { throw "DroidHub closed with $($process.ExitCode)" }
    Write-Host 'DroidHub GUI opened and closed successfully.'
} finally {
    if (-not $process.HasExited) { Stop-Process -Id $process.Id -Force }
    & $adb kill-server
}
