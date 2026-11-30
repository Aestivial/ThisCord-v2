[CmdletBinding()]
param([switch]$TerminalOnly)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Invoke-Native {
    param(
        [Parameter(Mandatory)] [string]$Program,
        [Parameter(ValueFromRemainingArguments)] [string[]]$Arguments
    )
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Program failed with exit code $LASTEXITCODE."
    }
}

function Test-ByteSequence {
    param(
        [Parameter(Mandatory)] [string]$Haystack,
        [Parameter(Mandatory)] [byte[]]$Needle
    )
    if ($Needle.Length -eq 0) { return $false }
    $needleText = [Text.Encoding]::GetEncoding(28591).GetString($Needle)
    return $Haystack.IndexOf($needleText, [StringComparison]::Ordinal) -ge 0
}

function ConvertTo-ProcessArgument {
    param([Parameter(Mandatory)] [AllowEmptyString()] [string]$Value)
    if ($Value -notmatch '[\s"]') { return $Value }
    $quoted = [Text.StringBuilder]::new()
    [void]$quoted.Append('"')
    $backslashes = 0
    foreach ($character in $Value.ToCharArray()) {
        if ($character -eq '\') {
            $backslashes++
        }
        elseif ($character -eq '"') {
            [void]$quoted.Append(('\' * ($backslashes * 2 + 1)))
            [void]$quoted.Append('"')
            $backslashes = 0
        }
        else {
            if ($backslashes -gt 0) { [void]$quoted.Append(('\' * $backslashes)) }
            [void]$quoted.Append($character)
            $backslashes = 0
        }
    }
    if ($backslashes -gt 0) { [void]$quoted.Append(('\' * ($backslashes * 2))) }
    [void]$quoted.Append('"')
    return $quoted.ToString()
}

function Invoke-CapturedProcess {
    param(
        [Parameter(Mandatory)] [string]$Program,
        [Parameter(Mandatory)] [string[]]$Arguments,
        [int]$TimeoutSeconds = 15
    )
    $startInfo = [Diagnostics.ProcessStartInfo]::new()
    $startInfo.FileName = $Program
    $startInfo.Arguments = (($Arguments | ForEach-Object { ConvertTo-ProcessArgument $_ }) -join ' ')
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $startInfo
    if (-not $process.Start()) { throw "Could not start $Program." }
    # Start both reads before waiting. A native process can fill either redirected
    # pipe before it exits, so synchronous post-exit reads can deadlock packaging.
    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
        try { $process.Kill($true) } catch { try { $process.Kill() } catch {} }
        $process.WaitForExit()
        [Threading.Tasks.Task]::WaitAll(@($stdoutTask, $stderrTask))
        throw "$Program timed out after $TimeoutSeconds seconds."
    }
    [Threading.Tasks.Task]::WaitAll(@($stdoutTask, $stderrTask))
    $stdout = $stdoutTask.GetAwaiter().GetResult()
    $stderr = $stderrTask.GetAwaiter().GetResult()
    return [PSCustomObject]@{ ExitCode = $process.ExitCode; Stdout = $stdout; Stderr = $stderr }
}

function Test-ReleaseVersion {
    param([AllowEmptyString()] [string]$Value)
    return $Value -match '^2\.0\.0(?:\.0)?$'
}

function Assert-NoPrivateBuildPaths {
    param(
        [Parameter(Mandatory)] [string]$Artifact,
        [Parameter(Mandatory)] [hashtable]$PrivateValues
    )
    $bytes = [IO.File]::ReadAllBytes($Artifact)
    # ISO-8859-1 maps each byte to one character, allowing .NET's optimized
    # ordinal IndexOf implementation to scan the executable without a slow
    # PowerShell byte-by-byte loop.
    $searchableBytes = [Text.Encoding]::GetEncoding(28591).GetString($bytes)
    $matches = [Collections.Generic.List[string]]::new()
    foreach ($entry in $PrivateValues.GetEnumerator()) {
        if ([string]::IsNullOrWhiteSpace([string]$entry.Value)) { continue }
        $value = [string]$entry.Value
        $utf8 = [Text.Encoding]::UTF8.GetBytes($value)
        $utf16 = [Text.Encoding]::Unicode.GetBytes($value)
        if ((Test-ByteSequence -Haystack $searchableBytes -Needle $utf8) -or
            (Test-ByteSequence -Haystack $searchableBytes -Needle $utf16)) {
            $matches.Add([string]$entry.Key)
        }
    }
    if ($matches.Count -gt 0) {
        throw "Executable privacy scan failed for categories: $($matches -join ', '). Artifact: dist/ThisCord.exe"
    }
}

if ($env:OS -ne 'Windows_NT') {
    throw 'ThisCord packaging must run on Windows.'
}

$repoRoot = (Resolve-Path -LiteralPath (Split-Path -Parent $PSScriptRoot)).Path
$gitRoot = (& git -C $repoRoot rev-parse --show-toplevel 2>$null).Trim()
if ($LASTEXITCODE -ne 0 -or [IO.Path]::GetFullPath($gitRoot).TrimEnd('\') -ne $repoRoot.TrimEnd('\')) {
    throw 'The packaging script must be inside the ThisCord-v2 Git root.'
}

[void](Get-Command cargo -ErrorAction Stop)
[void](Get-Command cmake -ErrorAction Stop)

$targetTriple = 'x86_64-pc-windows-msvc'
$packageTarget = Join-Path $repoRoot 'target\package'
$binary = if ($TerminalOnly) { 'thiscord-tui' } else { 'thiscord' }
$artifactName = if ($TerminalOnly) { 'ThisCord-TUI.exe' } else { 'ThisCord.exe' }
$buildMode = @()
if ($TerminalOnly) { $buildMode = @('--no-default-features', '--features', 'terminal') }
$expectedVersion = if ($TerminalOnly) { 'ThisCord TUI 2.0.0' } else { 'ThisCord 2.0.0' }
$builtExe = Join-Path $packageTarget "$targetTriple\release\$binary.exe"
$distDir = Join-Path $repoRoot $(if ($TerminalOnly) { 'dist-tui' } else { 'dist' })
$distExe = Join-Path $distDir $artifactName
$checksumPath = Join-Path $distDir 'SHA256SUMS.txt'
$privacyScript = Join-Path $PSScriptRoot 'privacy-scan.ps1'
$cargoHome = if ($env:CARGO_HOME) { [IO.Path]::GetFullPath($env:CARGO_HOME) } else { Join-Path $env:USERPROFILE '.cargo' }

if ($env:RUSTFLAGS -or $env:CARGO_ENCODED_RUSTFLAGS) {
    throw 'Clear RUSTFLAGS and CARGO_ENCODED_RUSTFLAGS before deterministic packaging.'
}

if (-not (Test-Path -LiteralPath $distDir)) {
    [void](New-Item -ItemType Directory -Path $distDir)
}
$unexpectedDistFiles = @(Get-ChildItem -LiteralPath $distDir -File | Where-Object {
    $_.Name -notin @($artifactName, 'SHA256SUMS.txt')
})
if ($unexpectedDistFiles.Count -gt 0) {
    throw 'dist contains unexpected files. Move them before packaging.'
}

& $privacyScript -Root $repoRoot
if ($LASTEXITCODE -ne 0) { throw 'Source privacy scan failed.' }

$separator = [char]0x1f
$encodedFlags = @(
    '-C', 'target-feature=+crt-static',
    "--remap-path-prefix=$repoRoot=/src",
    "--remap-path-prefix=$cargoHome=/cargo"
) -join $separator

$oldTargetDir = $env:CARGO_TARGET_DIR
$oldCFlags = $env:CFLAGS
$oldTargetCFlags = $env:CFLAGS_x86_64_pc_windows_msvc
$smokeRoot = $null
$badSmokePath = $null
try {
    $env:CARGO_ENCODED_RUSTFLAGS = $encodedFlags
    $env:CARGO_TARGET_DIR = $packageTarget
    # MSVC accepts /pathmap only with deterministic compilation enabled. Map
    # Cargo's native dependency source tree, where the user profile otherwise
    # leaks into C/C++ debug records. Do not map the package target itself:
    # CMake's Debug compiler probe must be able to create its temporary PDB.
    $pathMapFlags = "/experimental:deterministic /pathmap:$cargoHome=/cargo"
    $env:CFLAGS = (($oldCFlags, $pathMapFlags) | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }) -join ' '
    $env:CFLAGS_x86_64_pc_windows_msvc = (($oldTargetCFlags, $pathMapFlags) | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }) -join ' '

    Push-Location $repoRoot
    try {
        Invoke-Native -Program cargo -Arguments @('fmt', '--check')
        Invoke-Native -Program cargo -Arguments (@('test', '--locked', '--all-targets', '--target', $targetTriple) + $buildMode)
        Invoke-Native -Program cargo -Arguments (@('clippy', '--locked', '--all-targets', '--target', $targetTriple) + $buildMode + @('--', '-D', 'warnings'))
        Invoke-Native -Program cargo -Arguments (@('build', '--locked', '--release', '--target', $targetTriple, '--bin', $binary) + $buildMode)
    }
    finally {
        Pop-Location
    }

    if (-not (Test-Path -LiteralPath $builtExe -PathType Leaf)) {
        throw 'The release build completed without producing thiscord.exe.'
    }

    Copy-Item -LiteralPath $builtExe -Destination $distExe -Force

    $version = Invoke-CapturedProcess -Program $distExe -Arguments @('--version') -TimeoutSeconds 10
    if ($version.ExitCode -ne 0) { throw "Version check failed with exit code $($version.ExitCode): $($version.Stderr.Trim())" }
    if ($version.Stdout.Trim() -ne $expectedVersion) {
        throw 'Version check returned unexpected output.'
    }
    $fileVersion = [Diagnostics.FileVersionInfo]::GetVersionInfo($distExe)
    if (-not (Test-ReleaseVersion $fileVersion.FileVersion) -or -not (Test-ReleaseVersion $fileVersion.ProductVersion)) {
        throw "Windows PE version metadata is not 2.0.0 (FileVersion='$($fileVersion.FileVersion)', ProductVersion='$($fileVersion.ProductVersion)')."
    }

    if (-not $TerminalOnly) {
        $tempBase = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
        $smokeRoot = Join-Path $tempBase ("thiscord-smoke-" + [IO.Path]::GetRandomFileName())
        [void](New-Item -ItemType Directory -Path $smokeRoot)
        $resolvedSmoke = (Resolve-Path -LiteralPath $smokeRoot).Path
        if (-not $resolvedSmoke.StartsWith($tempBase + '\', [StringComparison]::OrdinalIgnoreCase)) {
            throw 'Refusing to use a smoke directory outside the system temp directory.'
        }
        $smoke = Invoke-CapturedProcess -Program $distExe -Arguments @('--smoke-test', '--data-dir', $resolvedSmoke) -TimeoutSeconds 15
        if ($smoke.ExitCode -ne 0) { throw "UI smoke test failed with exit code $($smoke.ExitCode): $($smoke.Stderr.Trim())" }

        # A file cannot serve as a profile directory. This proves startup failures are
        # surfaced as a nonzero smoke diagnostic rather than a visually hidden success.
        $badSmokePath = Join-Path $tempBase ("thiscord-smoke-invalid-" + [IO.Path]::GetRandomFileName())
        [IO.File]::WriteAllText($badSmokePath, 'not a profile directory', [Text.Encoding]::ASCII)
        $badSmoke = Invoke-CapturedProcess -Program $distExe -Arguments @('--smoke-test', '--data-dir', $badSmokePath) -TimeoutSeconds 15
        if ($badSmoke.ExitCode -eq 0) { throw 'Invalid-profile UI smoke test unexpectedly succeeded.' }

        $audioCheck = Invoke-CapturedProcess -Program $distExe -Arguments @('--audio-check') -TimeoutSeconds 15
        if ($audioCheck.ExitCode -ne 0) { throw "Audio check failed with exit code $($audioCheck.ExitCode): $($audioCheck.Stderr.Trim())" }
    }

    $privateValues = @{
        workspace = $repoRoot
        cargo_home = $cargoHome
        user_profile = $env:USERPROFILE
        username_windows = "\$($env:USERNAME)\"
        username_unix = "/$($env:USERNAME)/"
    }
    Assert-NoPrivateBuildPaths -Artifact $distExe -PrivateValues $privateValues

    $hash = (Get-FileHash -LiteralPath $distExe -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText($checksumPath, "$hash *$artifactName`r`n", [Text.Encoding]::ASCII)
    $finalDistFiles = @(Get-ChildItem -LiteralPath $distDir -Force)
    if ($finalDistFiles.Count -ne 2 -or @($finalDistFiles.Name | Where-Object { $_ -notin @($artifactName, 'SHA256SUMS.txt') }).Count -gt 0) {
        throw "Output directory must contain only $artifactName and SHA256SUMS.txt."
    }
    Write-Host "Package complete: $distExe"
    Write-Host "Checksum file: $checksumPath"
}
finally {
    Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
    if ($null -eq $oldTargetDir) { Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue }
    else { $env:CARGO_TARGET_DIR = $oldTargetDir }
    if ($null -eq $oldCFlags) { Remove-Item Env:CFLAGS -ErrorAction SilentlyContinue }
    else { $env:CFLAGS = $oldCFlags }
    if ($null -eq $oldTargetCFlags) { Remove-Item Env:CFLAGS_x86_64_pc_windows_msvc -ErrorAction SilentlyContinue }
    else { $env:CFLAGS_x86_64_pc_windows_msvc = $oldTargetCFlags }

    if ($smokeRoot -and (Test-Path -LiteralPath $smokeRoot)) {
        $tempBase = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
        $resolvedSmoke = (Resolve-Path -LiteralPath $smokeRoot).Path
        if ($resolvedSmoke.StartsWith($tempBase + '\', [StringComparison]::OrdinalIgnoreCase)) {
            Remove-Item -LiteralPath $resolvedSmoke -Recurse -Force
        }
    }
    if ($badSmokePath -and (Test-Path -LiteralPath $badSmokePath -PathType Leaf)) {
        Remove-Item -LiteralPath $badSmokePath -Force
    }
}
