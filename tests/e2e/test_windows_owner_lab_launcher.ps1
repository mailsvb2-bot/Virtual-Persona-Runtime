# Execute the real launcher safety functions in isolation, with stubbed OS commands.
# A foreign listener must NEVER be terminated or cause other side effects.
$ErrorActionPreference = 'Stop'
$script:Port = 8787
$script:expectedExe = 'C:\vpr\target\debug\vpr-owner-lab.exe'
$launcher = Join-Path $PSScriptRoot '..\..\scripts\windows-owner-lab-restart.ps1'
$parseErrors = $null
$tokens = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile(
    (Resolve-Path $launcher).Path, [ref]$tokens, [ref]$parseErrors
)
if ($parseErrors.Count -gt 0) { throw "Windows launcher has PowerShell parse errors" }

foreach ($name in @('Assert-ExpectedListener', 'Stop-PortListener', 'Get-Rt0GitCandidate', 'Get-VerifiedExistingOwnerLabExe', 'Get-AvailablePrivateVoicePort', 'Get-AvailableCanaryPort', 'Resolve-ProviderEgress', 'Assert-CanaryReadiness', 'Wait-CanaryLabReady', 'Stop-CanaryLab')) {
    $matching = @($ast.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
        $node.Name -eq $name
    }, $true))
    if ($matching.Count -ne 1) { throw "Expected exactly one $name function" }
    . ([ScriptBlock]::Create($matching[0].Extent.Text))
}

$script:listenerPresent = $true
$script:runningExe = 'C:\Windows\System32\other-service.exe'
$script:stopped = @()
$script:waited = $false

function Get-NetTCPConnection {
    param($LocalPort, $State, $ErrorAction)
    if ($script:listenerPresent) { [pscustomobject]@{ OwningProcess = 51773 } }
}
$script:processLookups = 0
$script:closed = 0
function Get-Process {
    param($Id, $ErrorAction)
    $script:processLookups += 1
    $process = [pscustomobject]@{
        Id = $Id
        Path = $script:runningExe
        Handle = 12345
    }
    $process | Add-Member -MemberType ScriptMethod -Name Kill -Value {
        $script:stopped += $this.Id
        # After the verified process exits, Windows could recycle its numeric
        # PID. The production shutdown must not query that PID again.
        $script:runningExe = 'C:\Windows\System32\replacement.exe'
    }
    $process | Add-Member -MemberType ScriptMethod -Name Close -Value {
        $script:closed += 1
    }
    return $process
}
function Stop-Process { throw 'Unsafe PID-only Stop-Process must never be called' }
function Wait-LabDown { $script:waited = $true }

$rejected = $false
try { Stop-PortListener -ExpectedExe $script:expectedExe } catch {
    $rejected = $_.Exception.Message -match 'unexpected process'
}
if (-not $rejected -or $script:stopped.Count -ne 0 -or $script:waited) {
    throw 'Foreign port listener was not rejected before termination'
}

$script:runningExe = ''
$rejected = $false
try { Stop-PortListener -ExpectedExe $script:expectedExe } catch {
    $rejected = $_.Exception.Message -match 'Could not resolve executable'
}
if (-not $rejected -or $script:stopped.Count -ne 0) {
    throw 'Uninspectable port listener was not rejected before termination'
}

$script:listenerPresent = $false
Stop-PortListener -ExpectedExe $script:expectedExe
if ($script:stopped.Count -ne 0 -or $script:waited) {
    throw 'Empty port unexpectedly triggered termination'
}

$script:listenerPresent = $true
$script:runningExe = $script:expectedExe
Stop-PortListener -ExpectedExe $script:expectedExe
if ($script:stopped.Count -ne 1 -or $script:stopped[0] -ne 51773 -or -not $script:waited) {
    throw 'Verified stale Owner Lab listener was not stopped exactly once'
}
if ($script:runningExe -ne 'C:\Windows\System32\replacement.exe' -or $script:processLookups -ne 3) {
    throw 'Shutdown re-resolved a numeric PID instead of keeping the verified Process handle'
}
if ($script:closed -ne 3) {
    throw 'Verified and rejected process handles were not consistently closed'
}
Write-Host 'Windows launcher listener ownership regression: PASS'
# A downloaded GitHub ZIP is not an exact-candidate checkout. Fail before
# trying git or touching any live listener.
$zipRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("vpr-source-zip-" + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $zipRoot
try {
    $rejectedZip = $false
    try {
        $null = Get-Rt0GitCandidate -RepositoryRoot $zipRoot
    } catch {
        $rejectedZip = $_.Exception.Message -match 'Git clone, not a GitHub ZIP'
    }
    if (-not $rejectedZip) { throw 'GitHub ZIP checkout must fail with a useful Git clone instruction' }
} finally {
    Remove-Item -LiteralPath $zipRoot -Force -Recurse
}
Write-Host 'RT0 ZIP checkout diagnostic regression: PASS'



# Optional Piper first use must never disable the frozen candidate or loosen
# listener identity checks. Validate the real production entrypoint statically.
$source = Get-Content -LiteralPath $launcher -Raw
$prepareAt = $source.IndexOf('& py -3.11 $preparer --data-dir $piperRoot')
$stopAt = $source.IndexOf('Stop-PortListener -ExpectedExe $oldExe')
if ($prepareAt -lt 0 -or $stopAt -lt 0 -or $prepareAt -ge $stopAt) {
    throw 'Piper provisioning must complete before any Owner Lab process is stopped'
}
foreach ($required in @(
    '[switch]$Piper',
    'function New-PiperPrivateToken',
    '[System.Security.Cryptography.RandomNumberGenerator]::Create()',
    'function Wait-PiperReady',
    'function Test-VerifiedPiperListener',
    '$owner.ParentProcessId -ne $Process.Id',
    '$owner.CommandLine.IndexOf($BridgeScript, $compare)',
    'Test-VerifiedPiperListener -Process $piperProcess -OwnerPid $piperListenerPid',
    '$ownedChild.Handle',
    '$ownedChild.Path -eq $piperBasePython',
    '$ownedChild.Kill()',
    '$ownedChild.Close()',
    'VPR_OWNER_LAB_TTS_PROVIDER',
    'VPR_OWNER_LAB_TTS_MODEL',
    'VPR_OWNER_LAB_TTS_VOICE',
    'VPR_METROTRANCE_TTS_TOKEN',
    'Get-NetTCPConnection -LocalPort $candidate',
    'Get-NetTCPConnection -LocalPort $privateVoicePort',
    '$labProcess.WaitForExit()',
    'Owner Lab terminated unexpectedly with exit code',
    'Owner Lab exited: pid=',
    '$piperProcess.Kill()'
)) {
    if (-not $source.Contains($required)) {
        throw "Piper process ownership / security contract missing: $required"
    }
}
$click = Join-Path $PSScriptRoot '..\..\START_VPR_WITH_VOICE.cmd'
$cmd = Get-Content -LiteralPath $click -Raw
if (-not $cmd.Contains('-Piper -Rt0Evidence') -or
    -not $cmd.Contains('"%~1"=="--system-voice"') -or
    -not $cmd.Contains('-SystemVoice -Rt0Evidence')) {
    throw 'One-click entrypoint must default to strict Piper and make SAPI explicit only'
}
$sapiLauncher = Get-Content -LiteralPath (Join-Path $PSScriptRoot '..\..\scripts\start-rt0-sapi.cmd') -Raw
if (-not $sapiLauncher.Contains('-SystemVoice -Rt0Evidence')) {
    throw 'Native female system voice must preserve strict RT0 evidence checks'
}
if (-not $source.Contains('[switch]$SystemVoice') -or
    -not $source.Contains('scripts\windows_sapi_prepare.py') -or
    -not $source.Contains('scripts\windows_sapi_tts_bridge.py') -or
    -not $source.Contains("'windows-sapi'")) {
    throw 'Native Windows voice setup must use its own isolated, server-owned provider path'
}
$delegate = Get-Content -LiteralPath (Join-Path $PSScriptRoot '..\..\scripts\start-rt0-piper.cmd') -Raw
if (-not $delegate.Contains('-Piper -Rt0Evidence')) {
    throw 'First-use Piper must preserve exact-candidate RT0 evidence'
}
# Expressive credentials are validated only after canonical Piper/Echo is
# declared. A misplaced probe used to reject fully configured D-ID accounts.
$piperBinding = $source.IndexOf('$env:VPR_OWNER_LAB_TTS_PROVIDER = if ($SystemVoice)')
$credentialProbe = $source.IndexOf('& $credentialsExe probe-avatar')
$piperLaunch = $source.IndexOf('$piperProcess = Start-Process')
if ($piperBinding -lt 0 -or $credentialProbe -lt 0 -or $piperLaunch -lt 0 -or
    $piperBinding -ge $credentialProbe -or $credentialProbe -ge $piperLaunch) {
    throw 'Expressive Echo preflight must see selected Piper provider before spawning it'
}
Write-Host 'Windows Piper one-click provisioning and process ownership: PASS'

# Virtualenv Windows python.exe can create a direct child base interpreter.
# Never weaken identity validation to owning PID alone (or just localhost).
$guardStart = $source.IndexOf('function Test-VerifiedPiperListener')
$warmupStart = $source.IndexOf('function Wait-PiperReady')
if ($guardStart -lt 0 -or $warmupStart -le $guardStart) {
    throw 'The verified direct-child identity function must precede bearer warmup'
}
$guard = $source.Substring($guardStart, $warmupStart - $guardStart)
foreach ($proof in @(
    'ParentProcessId -ne $Process.Id',
    'ExecutablePath -ne $BasePython',
    'ExecutablePath -eq $VenvPython',
    'CommandLine.IndexOf($BridgeScript, $compare)'
)) {
    if (-not $guard.Contains($proof)) {
        throw "Refusing to accept a different Python process without identity proof: $proof"
    }
}
$venvResolution = $source.IndexOf('Get-Content -LiteralPath $venvConfig -Encoding UTF8')
if ($venvResolution -lt 0 -or -not $source.Contains("Substring('executable = '.Length)")) {
    throw 'The virtualenv base Python path must be read in UTF-8, not mangled via native stdout'
}
if ($source.Contains('Stop-Process -Id $piperListenerPid')) {
    throw 'Piper cleanup must use the verified child process handle, not a recyclable PID'
}
if ($source.IndexOf('if ($Piper -and $SystemVoice)') -lt 0) {
    throw 'Local voice modes must be exclusive to avoid accidental provider switching'
}
Write-Host 'Windows Piper and female system voice child binding and cleanup: PASS'

# Real launcher ordering: preparation and trust checks must all finish before
# terminating the verified previous process.
$build = $source.IndexOf('cargo build --locked -p vpr-owner-lab --bins')
$copy = $source.IndexOf('Copy-Item -LiteralPath $builtExe -Destination $exe -Force')
$probe = $source.IndexOf('& $credentialsExe probe-avatar')
$warm = $source.IndexOf('Wait-PiperReady -Process $piperProcess')
$canary = $source.IndexOf('Wait-CanaryLabReady -Process $canaryProcess')
$canaryStop = $source.IndexOf('Stop-CanaryLab -Process $canaryProcess')
$stop = $source.IndexOf('Stop-PortListener -ExpectedExe $oldExe')
$launch = $source.IndexOf('$labProcess = if ($launchArgs)')
if ($build -lt 0 -or $copy -le $build -or $probe -le $copy -or
    $warm -le $probe -or $canary -le $warm -or $canaryStop -le $canary -or
    $stop -le $canaryStop -or $launch -le $stop) {
    throw 'Old Owner Lab is terminated before new binary/credentials/private voice are ready'
}
if (-not $source.Contains('target\rt0-staging') -or -not $source.Contains('target\rt0-live')) {
    throw 'New binary must build in an isolated cache and start from alternating slots'
}
$script:listenerPresent = $true
$script:runningExe = 'C:\Windows\System32\foreign.exe'
$rejectedForeign = $false
try {
    $null = Get-VerifiedExistingOwnerLabExe -LegacyExe $script:expectedExe -SlotAExe 'C:\vpr\target\rt0-live\a\vpr-owner-lab.exe' -SlotBExe 'C:\vpr\target\rt0-live\b\vpr-owner-lab.exe'
} catch { $rejectedForeign = $_.Exception.Message -match 'Foreign listener' }
if (-not $rejectedForeign) { throw 'Foreign listener was accepted for termination' }
$script:runningExe = $script:expectedExe
$actual = Get-VerifiedExistingOwnerLabExe -LegacyExe $script:expectedExe -SlotAExe 'C:\vpr\target\rt0-live\a\vpr-owner-lab.exe' -SlotBExe 'C:\vpr\target\rt0-live\b\vpr-owner-lab.exe'
if ($actual -ne $script:expectedExe) { throw 'Known legacy Lab was rejected' }
function Get-NetTCPConnection {
    param($LocalPort, $State, $ErrorAction)
    if ($LocalPort -eq 8897) { [pscustomobject]@{ OwningProcess = 99999 } }
}
if ((Get-AvailablePrivateVoicePort) -ne 8898) { throw 'Port selection must preserve an existing voice listener' }
Write-Host 'Windows transactional candidate preparation and port isolation: PASS'

# A failed avatar probe may expose management UI, never live provider calls.
if (Resolve-ProviderEgress -ProbeExitCode 1 -StrictEvidence $false -ExistingListener $false) {
    throw 'Failed probe enabled external provider egress'
}
if (-not (Resolve-ProviderEgress -ProbeExitCode 0 -StrictEvidence $false -ExistingListener $false)) {
    throw 'Successful probe disabled normal launch'
}
foreach ($case in @(@{ StrictEvidence = $true; ExistingListener = $false }, @{ StrictEvidence = $false; ExistingListener = $true })) {
    $rejected = $false
    try { $null = Resolve-ProviderEgress -ProbeExitCode 1 @case } catch { $rejected = $true }
    if (-not $rejected) { throw 'Failed probe must preserve strict evidence or existing listener' }
}
$offlineBootstrap = [pscustomobject]@{ egress_enabled = $false; rt0_evidence_mode = $false }
$offlineStatus = [pscustomobject]@{ egress_enabled = $false; conversation_readiness = 'none'; session_state = 'none' }
Assert-CanaryReadiness -Bootstrap $offlineBootstrap -Status $offlineStatus -StrictEvidence $false -ExpectedEgress $false
$offlineStatus.egress_enabled = $true
$rejected = $false
try { Assert-CanaryReadiness -Bootstrap $offlineBootstrap -Status $offlineStatus -StrictEvidence $false -ExpectedEgress $false } catch { $rejected = $true }
if (-not $rejected) { throw 'Management-only readiness accepted active provider egress' }
Write-Host 'Provider outage management-only startup regression: PASS'
