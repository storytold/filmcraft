[CmdletBinding()]
param(
    [string] $CommitTitle = '',

    [string] $CommitBody = '',

    [string] $CommitMessage,

    [string] $Branch = '',

    [string] $ExpectedPushDestination = 'https://github.com/TheMiningPickaxe/filmcraft'
)

$ErrorActionPreference = 'Stop'

function Invoke-GitCaptured {
    param(
        [Parameter(Mandatory = $true)][string[]] $Arguments,
        [string] $WorkingDirectory = $script:RepositoryRoot
    )

    $previousPreference = $ErrorActionPreference
    try {
        # Windows PowerShell 5.1 treats redirected native stderr as terminating when this is
        # Stop. Capture it under Continue and make the explicit Git exit-code check authoritative.
        $ErrorActionPreference = 'Continue'
        $output = & git -C $WorkingDirectory @Arguments 2>&1
        $exitCode = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previousPreference
    }
    return [pscustomobject]@{ ExitCode = $exitCode; Output = @($output) }
}

function Invoke-GitText {
    param([Parameter(Mandatory = $true)][string[]] $Arguments)
    $result = Invoke-GitCaptured -Arguments $Arguments
    if ($result.ExitCode -ne 0) {
        throw "git $($Arguments -join ' ') failed: $($result.Output -join [Environment]::NewLine)"
    }
    return ($result.Output -join [Environment]::NewLine)
}

function Get-GitHubRepository {
    param([Parameter(Mandatory = $true)][string] $Remote)

    $path = $null
    if ($Remote -match '^https://github\.com/([^/]+)/([^/]+)/?$') {
        $path = "$($Matches[1])/$($Matches[2])"
    } elseif ($Remote -match '^git@github\.com:([^/]+)/([^/]+)/?$') {
        $path = "$($Matches[1])/$($Matches[2])"
    } elseif ($Remote -match '^ssh://git@github\.com/([^/]+)/([^/]+)/?$') {
        $path = "$($Matches[1])/$($Matches[2])"
    } else {
        throw "Not a GitHub HTTPS or SSH remote URL: $Remote"
    }

    $path = $path -replace '\.git$', ''
    if ($path -notmatch '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') {
        throw "Invalid GitHub owner/repository remote: $Remote"
    }
    return $path.ToLowerInvariant()
}

function Assert-NoMergeInProgress {
    $mergeResult = Invoke-GitCaptured @('rev-parse', '--quiet', '--verify', 'MERGE_HEAD')
    if ($mergeResult.ExitCode -eq 0 -and -not [string]::IsNullOrEmpty(($mergeResult.Output -join ''))) {
        throw 'An unfinished merge is in progress. Complete or abort it before publishing.'
    }
    $conflicts = Invoke-GitText @('diff', '--name-only', '--diff-filter=U')
    if (-not [string]::IsNullOrWhiteSpace($conflicts)) {
        throw "Unresolved merge conflicts remain:`n$conflicts"
    }
}

$rootResult = Invoke-GitCaptured -WorkingDirectory $PSScriptRoot -Arguments @('rev-parse', '--show-toplevel')
$RepositoryRoot = $rootResult.Output | Select-Object -First 1
if ($rootResult.ExitCode -ne 0 -or [string]::IsNullOrWhiteSpace($RepositoryRoot)) {
    throw 'Could not locate the Git checkout containing this script.'
}
$script:RepositoryRoot = [System.IO.Path]::GetFullPath($RepositoryRoot)

$currentBranch = (Invoke-GitText @('branch', '--show-current'))
if ([string]::IsNullOrEmpty($Branch)) {
    $Branch = $currentBranch
}
if ([string]::IsNullOrEmpty($Branch)) {
    throw 'Publishing requires a named branch; detached HEAD is not allowed.'
}
if ($Branch -cne $currentBranch) {
    throw "The requested branch '$Branch' is not the checked-out branch '$currentBranch'."
}
if ($Branch -in @('main', 'master')) {
    throw "Refusing to publish protected branch '$Branch'."
}
$null = Invoke-GitText @('check-ref-format', '--branch', $Branch)
Assert-NoMergeInProgress

$expectedRepository = Get-GitHubRepository $ExpectedPushDestination
$pushUrlsText = Invoke-GitText @('remote', 'get-url', '--push', '--all', 'origin')
$pushUrls = @($pushUrlsText -split '\r?\n' | Where-Object { -not [string]::IsNullOrEmpty($_) })
if ($pushUrls.Count -eq 0) {
    throw 'The origin remote has no push URL.'
}
foreach ($pushUrl in $pushUrls) {
    $repository = Get-GitHubRepository $pushUrl
    if ($repository -cne $expectedRepository) {
        throw "origin push URL '$pushUrl' does not match expected destination '$ExpectedPushDestination'."
    }
}

$headBefore = Invoke-GitText @('rev-parse', 'HEAD')
$treeBefore = Invoke-GitText @('write-tree')
$stagedResult = Invoke-GitCaptured @('diff-tree', '-r', '--name-only', '--no-renames', '-z', $headBefore, $treeBefore, '--')
if ($stagedResult.ExitCode -ne 0) {
    throw "Could not inspect the captured staged tree: $($stagedResult.Output -join [Environment]::NewLine)"
}
$stagedPaths = @((($stagedResult.Output -join '') -split "`0") | Where-Object { $_.Length -gt 0 })
if ($stagedPaths.Count -eq 0) {
    throw 'There are no staged files to publish.'
}
foreach ($path in $stagedPaths) {
    $leaf = [System.IO.Path]::GetFileName($path)
    if ($leaf.Equals('AGENTS.md', [StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to publish staged contributor instructions: $path"
    }
}

if (-not $PSBoundParameters.ContainsKey('CommitMessage') -and [string]::IsNullOrWhiteSpace($CommitTitle)) {
    throw 'Commit title must not be empty.'
}
if ($PSBoundParameters.ContainsKey('CommitMessage')) {
    if ([string]::IsNullOrWhiteSpace($CommitMessage)) {
        throw 'A custom commit message must not be empty.'
    }
    $message = $CommitMessage
} elseif ([string]::IsNullOrEmpty($CommitBody)) {
    $message = $CommitTitle
} else {
    $message = "$CommitTitle`n`n$CommitBody"
}

$validatedRemote = "filmcraft-publish-$([guid]::NewGuid().ToString('N'))"
try {
    $null = Invoke-GitText @('config', '--local', "remote.$validatedRemote.url", $pushUrls[0])
    foreach ($pushUrl in $pushUrls) {
        $repository = Get-GitHubRepository $pushUrl
        if ($repository -cne $expectedRepository) {
            throw "Validated origin URL '$pushUrl' does not match '$expectedRepository'."
        }
        $null = Invoke-GitText @('config', '--local', '--add', "remote.$validatedRemote.pushurl", $pushUrl)
    }

    $pinnedPushUrlsText = Invoke-GitText @('remote', 'get-url', '--push', '--all', $validatedRemote)
    $pinnedPushUrls = @($pinnedPushUrlsText -split '\r?\n' | Where-Object { -not [string]::IsNullOrEmpty($_) })
    if ($pinnedPushUrls.Count -ne $pushUrls.Count) {
        throw 'The temporary remote does not preserve all validated origin push URLs.'
    }
    for ($index = 0; $index -lt $pushUrls.Count; $index++) {
        if ($pinnedPushUrls[$index] -cne $pushUrls[$index]) {
            throw 'The temporary remote changed a validated origin push URL.'
        }
    }

    Write-Host "Repository: $RepositoryRoot"
    Write-Host "Branch: $Branch"
    Write-Host 'Validated push URL(s):'
    $pinnedPushUrls | ForEach-Object { Write-Host "  $_" }
    Write-Host 'Staged paths:'
    $stagedPaths | ForEach-Object { Write-Host "  $_" }
    Write-Host 'Commit message:'
    Write-Host $message
    Write-Host 'Run the required quality gates before publishing.'
    $confirmation = Read-Host 'Type YES to commit and push this staged snapshot'
    if ($confirmation -cne 'YES') {
        throw 'Publishing cancelled; no commit or push was made.'
    }

    Assert-NoMergeInProgress
    $branchNow = Invoke-GitText @('branch', '--show-current')
    $headNow = Invoke-GitText @('rev-parse', 'HEAD')
    $treeNow = Invoke-GitText @('write-tree')
    $pinnedPushUrlsNowText = Invoke-GitText @('remote', 'get-url', '--push', '--all', $validatedRemote)
    $pinnedPushUrlsNow = @($pinnedPushUrlsNowText -split '\r?\n' | Where-Object { -not [string]::IsNullOrEmpty($_) })
    if ($branchNow -cne $Branch -or $headNow -cne $headBefore -or $treeNow -cne $treeBefore -or $pinnedPushUrlsNow.Count -ne $pinnedPushUrls.Count) {
        throw 'The branch, HEAD, staged snapshot, or validated push destination changed while confirmation was pending; review it again.'
    }
    for ($index = 0; $index -lt $pinnedPushUrls.Count; $index++) {
        if ($pinnedPushUrlsNow[$index] -cne $pinnedPushUrls[$index]) {
            throw 'The validated push destination changed while confirmation was pending; review it again.'
        }
    }

    if ($PSBoundParameters.ContainsKey('CommitMessage')) {
        $commitResult = Invoke-GitCaptured @('commit', '-m', $CommitMessage)
    } else {
        $commitArgs = @('commit', '-m', $CommitTitle)
        if (-not [string]::IsNullOrEmpty($CommitBody)) {
            $commitArgs += @('-m', $CommitBody)
        }
        $commitResult = Invoke-GitCaptured $commitArgs
    }
    if ($commitResult.ExitCode -ne 0) {
        throw "Commit failed before push: $($commitResult.Output -join [Environment]::NewLine)"
    }
    Write-Host ($commitResult.Output -join [Environment]::NewLine)

    $committedHead = Invoke-GitText @('rev-parse', 'HEAD')
    $committedTree = Invoke-GitText @('rev-parse', 'HEAD^{tree}')
    $commitLine = Invoke-GitText @('rev-list', '--parents', '-n', '1', 'HEAD')
    $commitParts = @($commitLine -split '\s+' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    if ($committedTree -cne $treeBefore -or $commitParts.Count -ne 2 -or $commitParts[0] -cne $committedHead -or $commitParts[1] -cne $headBefore) {
        throw 'The new commit does not contain exactly the reviewed tree as a single-parent commit on the reviewed HEAD; refusing to push.'
    }

    $pushResult = Invoke-GitCaptured @('push', '--no-follow-tags', $validatedRemote, "refs/heads/${Branch}:refs/heads/${Branch}")
    if ($pushResult.ExitCode -ne 0) {
        throw "Push failed after the commit was created locally. The remote may have accepted it despite the error; verify the destination before retrying. $($pushResult.Output -join [Environment]::NewLine)"
    }
    Write-Host ($pushResult.Output -join [Environment]::NewLine)
} finally {
    $cleanup = Invoke-GitCaptured @('config', '--local', '--remove-section', "remote.$validatedRemote")
    if ($cleanup.ExitCode -ne 0 -and ($cleanup.Output -join [Environment]::NewLine) -notmatch 'No such section') {
        Write-Warning "Could not remove temporary publishing remote '$validatedRemote': $($cleanup.Output -join [Environment]::NewLine)"
    }
}
Write-Host "Published $Branch to the validated push URL(s)."
