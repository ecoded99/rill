[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Tag,
    [Parameter(Mandatory)][string]$NotesFile
)

$ErrorActionPreference = 'Stop'
$repo = 'ecoded99/rill'
$project = Split-Path $PSScriptRoot -Parent
$notes = (Resolve-Path -LiteralPath $NotesFile).ProviderPath
if ($Tag -cnotmatch '^v\d+\.\d+\.\d+$') { throw 'Use a stable tag such as v0.2.1.' }
$version = $Tag.Substring(1)
$output = Join-Path $project 'dist'

function Invoke-GitHub {
    & gh @args
    if ($LASTEXITCODE -ne 0) { throw "GitHub CLI failed with exit code $LASTEXITCODE." }
}

function Find-Release {
    Invoke-GitHub api --paginate "repos/$repo/releases?per_page=100" --jq ".[] | select(.tag_name == `"$Tag`")" | ConvertFrom-Json
}

$head = git -C $project rev-parse HEAD
$tagCommit = git -C $project rev-parse --verify "${Tag}^{commit}"
if ($LASTEXITCODE -ne 0 -or $head -ne $tagCommit -or (git -C $project status --porcelain)) {
    throw 'Publish from a clean checkout of the tagged release commit.'
}

$installer = Get-Item -LiteralPath (Join-Path $output 'Rill-Windows-x64-Setup.exe')
$signature = Get-Item -LiteralPath "$($installer.FullName).sig"
$apk = Get-Item -LiteralPath (Join-Path $project 'android/app/build/outputs/apk/release/app-release.apk')
if ($installer.VersionInfo.ProductVersion -ne $version -or $signature.LastWriteTimeUtc -lt $installer.LastWriteTimeUtc.AddSeconds(-2)) {
    throw 'Build the versioned Windows installer and its updater signature before publishing.'
}
$sig = (Get-Content -LiteralPath $signature.FullName -Raw).Trim()
if (!$sig) { throw 'The updater signature is empty.' }

$sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { Join-Path $env:LOCALAPPDATA 'Android/Sdk' }
$apksigner = Get-Item "$sdk/build-tools/*/apksigner.bat" | Sort-Object { [version]$_.Directory.Name } -Descending | Select-Object -First 1
if (!$apksigner) { throw 'Install the Android SDK build tools.' }
$apkVerification = & $apksigner.FullName verify --print-certs $apk.FullName
if ($LASTEXITCODE -ne 0 -or !($apkVerification -match '^Signer #1 certificate SHA-256 digest: 5a87c39c6decc3ce62e449aaa9e747ea50e4a11053d72c144a0ce3d2fcc67b6a$')) {
    throw 'The release APK must be signed with the existing Rill Android key for in-place updates.'
}
$apkMetadata = & (Join-Path $apksigner.Directory.FullName 'aapt.exe') dump badging $apk.FullName
if ($LASTEXITCODE -ne 0 -or !($apkMetadata -match "^package: name='app\.rill\.viewer'.* versionName='$([regex]::Escape($version))'")) {
    throw 'The APK package or version does not match the release.'
}

$existing = Find-Release
if ($existing -and !$existing.draft) { throw 'This release is already published.' }
if (!$existing) {
    Invoke-GitHub release create $Tag --repo $repo --verify-tag --draft --title "Rill $Tag" --notes-file $notes
}

Copy-Item -LiteralPath $apk.FullName -Destination (Join-Path $output 'Rill-Android.apk')
$apk = Get-Item -LiteralPath (Join-Path $output 'Rill-Android.apk')
Invoke-GitHub release upload $Tag $installer.FullName $signature.FullName $apk.FullName --repo $repo --clobber

$release = Find-Release
$windowsAsset = $release.assets | Where-Object { $_.name -eq $installer.Name -and $_.state -eq 'uploaded' }
$androidAsset = $release.assets | Where-Object { $_.name -eq $apk.Name -and $_.state -eq 'uploaded' }
if (!$release.draft -or !$windowsAsset -or !$androidAsset) { throw 'The draft is missing a verified binary.' }

$manifestPath = Join-Path $output 'latest.json'
# v0.2.1 expects the API asset URL and supplies a GitHub token.
$manifest = @{
    version = $version
    platforms = @{
        'windows-x86_64' = @{
            signature = $sig
            url = "https://api.github.com/repos/$repo/releases/assets/$($windowsAsset.id)"
        }
    }
} | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText($manifestPath, $manifest)
$publicManifestPath = Join-Path $output 'latest-public.json'
$publicManifest = @{
    version = $version
    platforms = @{
        'windows-x86_64' = @{
            signature = $sig
            url = "https://github.com/$repo/releases/download/$Tag/$($installer.Name)"
        }
    }
} | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText($publicManifestPath, $publicManifest)
$checksums = Join-Path $output 'SHA256SUMS.txt'
$windowsHash = (Get-FileHash -LiteralPath $installer.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
$androidHash = (Get-FileHash -LiteralPath $apk.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
if ($windowsAsset.digest -ne "sha256:$windowsHash" -or $androidAsset.digest -ne "sha256:$androidHash") {
    throw 'The uploaded binaries do not match the local checksums.'
}
[IO.File]::WriteAllText($checksums, "$windowsHash  $($installer.Name)`n$androidHash  $($apk.Name)`n")
Invoke-GitHub release upload $Tag $manifestPath $publicManifestPath $checksums --repo $repo --clobber
Invoke-GitHub release edit $Tag --repo $repo --draft=false --latest
