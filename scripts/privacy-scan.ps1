[CmdletBinding()]
param(
    [string]$Root = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$scriptDirectory = Split-Path -Parent $MyInvocation.MyCommand.Path
if ([string]::IsNullOrWhiteSpace($Root)) {
    $Root = Split-Path -Parent $scriptDirectory
}
$resolvedRoot = (Resolve-Path -LiteralPath $Root).Path
$gitRoot = (& git -C $resolvedRoot rev-parse --show-toplevel 2>$null).Trim()
if ($LASTEXITCODE -ne 0 -or -not $gitRoot) {
    throw 'Privacy scan requires a Git working tree.'
}
if ([IO.Path]::GetFullPath($gitRoot).TrimEnd('\') -ne [IO.Path]::GetFullPath($resolvedRoot).TrimEnd('\')) {
    throw 'Run the privacy scan from the ThisCord-v2 repository root.'
}

$candidatePaths = @(& git -C $resolvedRoot ls-files --cached --others --exclude-standard)
if ($LASTEXITCODE -ne 0) {
    throw 'Could not enumerate source-controlled candidates.'
}

$allowedExact = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
@(
    '.gitignore', '.gitattributes',
    'Cargo.toml', 'Cargo.lock',
    'README.md', 'LICENSE', 'CHANGELOG.md', 'SECURITY.md'
) | ForEach-Object { [void]$allowedExact.Add($_) }

$allowedPrefixes = @('src/', 'tests/', 'docs/', 'scripts/', '.cargo/', '.github/')
$blockedPathPattern = '(?i)(^|/)(?:target|dist|\.tools|\.codex|\.claude|local-data)(/|$)|(?:^|/)\.env(?:\.|$)|(?:^|/)(?:identity|profile)(?:\.(?:bin|json|pem|key|der|pfx|p12|identity|profile))?$|\.(?:log|pdb|identity|profile)$'
$textExtensions = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
@('.rs', '.toml', '.md', '.yml', '.yaml', '.ps1', '.json', '.txt') |
    ForEach-Object { [void]$textExtensions.Add($_) }

$contentPatterns = @(
    '(?i)[A-Z]:[\\/](?:Users|CODEZ)[\\/][A-Za-z0-9._ -]+',
    '-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----',
    '(?i)\bAKIA[0-9A-Z]{16}\b',
    '\bgh[pousr]_[A-Za-z0-9]{30,}\b',
    '(?i)\b(?:api[_-]?key|client[_-]?secret|access[_-]?token|authorization)\s*[:=]\s*["'']?[A-Za-z0-9_./+\-=]{20,}'
)

$violations = [Collections.Generic.SortedSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($rawPath in $candidatePaths) {
    if ([string]::IsNullOrWhiteSpace($rawPath)) { continue }
    $relativePath = $rawPath.Replace('\', '/')
    $isAllowedExact = $allowedExact.Contains($relativePath)
    $allowed = $isAllowedExact
    if (-not $allowed) {
        $allowed = $allowedPrefixes.Where({ $relativePath.StartsWith($_, [StringComparison]::OrdinalIgnoreCase) }).Count -gt 0
    }

    if (-not $allowed -or $relativePath -match $blockedPathPattern) {
        [void]$violations.Add($relativePath)
        continue
    }

    $extension = [IO.Path]::GetExtension($relativePath)
    if (-not $textExtensions.Contains($extension)) {
        if (-not $isAllowedExact) { [void]$violations.Add($relativePath) }
        continue
    }

    $fullPath = Join-Path $resolvedRoot $relativePath
    if (-not (Test-Path -LiteralPath $fullPath -PathType Leaf)) { continue }
    $content = Get-Content -Raw -LiteralPath $fullPath
    foreach ($pattern in $contentPatterns) {
        if ($content -match $pattern) {
            [void]$violations.Add($relativePath)
            break
        }
    }
}

if ($violations.Count -gt 0) {
    Write-Host 'Privacy scan failed. Review these paths; matched content is intentionally hidden.' -ForegroundColor Red
    $violations | ForEach-Object { Write-Host "  $_" }
    exit 1
}

Write-Host "Privacy scan passed for $($candidatePaths.Count) source-control candidates."
