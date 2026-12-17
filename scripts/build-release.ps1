<#
.SYNOPSIS
Builds and packages the portable Windows x64 release (beer.exe and beer-launcher.exe).
.DESCRIPTION
Both programs are built from the current checkout with a fresh build ID (commit + time) that is
compiled into them (apps/beer/build.rs, launcher/src-tauri/build.rs). Before and after zipping,
the script checks that both executables carry that ID, so an executable left over from an
earlier build or another target folder can never be packaged (v0.4.14 shipped a stale
beer.exe that way). It also refuses a checkout with uncommitted changes and versions that
disagree between the launcher manifests and CHANGELOG.md.
.PARAMETER TargetDir
Cargo output directory. Defaults to CARGO_TARGET_DIR, then the checkout's target directory.
The launcher is built into <TargetDir>\launcher.
.PARAMETER SkipBuild
Packages existing builds. Both must carry a build ID of the current commit, from the same run
of this script.
.PARAMETER SkipInstaller
Builds only the portable package and removes any previous installer from dist.
.PARAMETER AllowDirty
Packages a checkout with uncommitted changes, including untracked files (test builds only).
.PARAMETER PrivateDir
The private folder whose trainer\ holds the optional trainer menu's files (scripts\trainer-files.psd1),
never kept in the repository. Defaults to BEER_PRIVATE_DIR, then beer-private beside the checkout.
Packaging stops when a file is missing or its SHA-256 is not the listed one.
.PARAMETER Pgo
Profile-guided optimisation, in two builds with one played session between them:
  generate  an instrumented beer.exe (slower) that writes its counts into <PgoDir>\raw when the
            game is closed the usual way;
  use       merges <PgoDir>\raw into <PgoDir>\beer.profdata (llvm-profdata from the toolchain's
            llvm-tools component) and builds beer.exe with it.
  off       the default: no profile.
The launcher is never built with a profile.
.PARAMETER PgoDir
The folder of the profile counts. Defaults to BEER_PGO_DIR, then <TargetDir>\pgo.
.PARAMETER TargetCpu
The processor level beer.exe is built for. Defaults to x86-64-v3 (AVX2), as published.
.PARAMETER Lto
Link-time optimisation of beer.exe: fat (published), thin or off, for A/B builds.
.EXAMPLE
.\scripts\build-release.ps1 -TargetDir F:\DevCaches\beer-fat
.EXAMPLE
.\scripts\build-release.ps1 -Pgo generate -SkipInstaller   # then play one session
.\scripts\build-release.ps1 -Pgo use -SkipInstaller
#>
[CmdletBinding()]
param(
    [string]$TargetDir = $env:CARGO_TARGET_DIR,
    [switch]$SkipBuild,
    [switch]$SkipInstaller,
    [switch]$AllowDirty,
    [string]$PrivateDir = $env:BEER_PRIVATE_DIR,
    [ValidateSet('off', 'generate', 'use')]
    [string]$Pgo = 'off',
    [string]$PgoDir = $env:BEER_PGO_DIR,
    [string]$TargetCpu = 'x86-64-v3',
    [ValidateSet('fat', 'thin', 'off')]
    [string]$Lto = 'fat',
    [switch]$Help
)

$ErrorActionPreference = 'Stop'
if ($Help) {
    Get-Help $PSCommandPath -Detailed
    return
}

# PowerShell 7 binds a $null argument to an empty string, so SetEnvironmentVariable
# would leave a variable set to "" instead of removing it. Cargo rejects an empty
# CARGO_PROFILE_RELEASE_CODEGEN_UNITS, so remove the variable explicitly.
function Set-ProcessEnvironmentVariable([string]$Name, $Value) {
    if ($null -eq $Value) {
        Remove-Item -LiteralPath "Env:$Name" -ErrorAction SilentlyContinue
    } else {
        [Environment]::SetEnvironmentVariable($Name, [string]$Value, 'Process')
    }
}

function Find-Dxc {
    if ($env:DXC) {
        $command = Get-Command -Name $env:DXC -CommandType Application -ErrorAction SilentlyContinue |
            Select-Object -First 1
        if (-not $command) { throw "DXC points to '$env:DXC', which could not be found." }
        return $command.Source
    }

    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    foreach ($root in @($kits, 'C:\VulkanSDK')) {
        $relativeDxc = if ($root -eq $kits) { 'x64\dxc.exe' } else { 'Bin\dxc.exe' }
        $versions = Get-ChildItem -LiteralPath $root -Directory -ErrorAction SilentlyContinue |
            Where-Object Name -Match '^\d+\.\d+(\.\d+){0,2}$' |
            Sort-Object { [version]$_.Name } -Descending
        foreach ($version in $versions) {
            $candidate = Join-Path $version.FullName $relativeDxc
            if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
        }
    }

    $command = Get-Command -Name dxc.exe -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($command) { return $command.Source }
    throw 'DXC could not be found. Install the Windows or Vulkan SDK, or set DXC to dxc.exe.'
}

function Find-Makensis {
    if ($env:MAKENSIS) {
        $command = Get-Command -Name $env:MAKENSIS -CommandType Application -ErrorAction SilentlyContinue |
            Select-Object -First 1
        if (-not $command) { throw "MAKENSIS points to '$env:MAKENSIS', which could not be found." }
        return $command.Source
    }
    $command = Get-Command -Name makensis.exe -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($command) { return $command.Source }
    foreach ($candidate in @(
        (Join-Path ${env:ProgramFiles(x86)} 'NSIS\makensis.exe'),
        (Join-Path $env:ProgramFiles 'NSIS\makensis.exe')
    )) {
        if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) { return $candidate }
    }
    throw 'NSIS makensis.exe could not be found. Install NSIS, set MAKENSIS, or pass -SkipInstaller.'
}

# The build IDs (`BEER-BUILD-ID:<commit12>-<yyyyMMddHHmmss>;`) found in an executable's bytes.
function Get-BuildIds([byte[]]$Bytes) {
    $text = [Text.Encoding]::GetEncoding(28591).GetString($Bytes)
    @([regex]::Matches($text, 'BEER-BUILD-ID:([0-9a-f]{12}-\d{14});') | ForEach-Object { $_.Groups[1].Value } |
        Select-Object -Unique)
}

# Throws unless the executable carries exactly the expected build ID.
function Assert-BuildId([string]$Name, [byte[]]$Bytes, [string]$Expected) {
    $ids = @(Get-BuildIds $Bytes)
    if ($ids.Count -ne 1 -or $ids[0] -ne $Expected) {
        $found = if ($ids.Count) { $ids -join ', ' } else { 'none (a build made outside this script)' }
        throw "$Name has build ID $found, expected $Expected. Refusing to package a stale or foreign build."
    }
}

# Read only the launcher's [package] or [[package]] table, never a dependency's version.
function Get-LauncherVersion([string]$Path) {
    $packages = @((Get-Content -LiteralPath $Path -Raw) -csplit '(?m)^(?=\[)' |
        Where-Object { $_ -cmatch '^(?:\[package\]|\[\[package\]\])\s' -and $_ -cmatch '(?m)^name\s*=\s*"beer-launcher"\s*$' })
    if ($packages.Count -ne 1 -or $packages[0] -cnotmatch '(?m)^version\s*=\s*"([^"]+)"\s*$') {
        throw "Expected one beer-launcher package with a version in '$Path'."
    }
    $Matches[1]
}

# Runs a native command in a folder with extra environment variables, restoring them after.
function Invoke-Build([string]$Dir, [hashtable]$Env, [scriptblock]$Command) {
    $previous = @{}
    Push-Location -LiteralPath $Dir
    try {
        # Inside the try, so a variable set before a failure is still restored.
        foreach ($name in $Env.Keys) {
            $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
            Set-ProcessEnvironmentVariable $name $Env[$name]
        }
        # cargo and pnpm report progress on stderr; with output redirected, Windows PowerShell
        # turns each line into an error record, so failure is judged by the exit code alone.
        $ErrorActionPreference = 'Continue'
        & $Command
        if ($LASTEXITCODE -ne 0) { throw "Build step in '$Dir' failed with exit code $LASTEXITCODE." }
    } finally {
        Pop-Location
        foreach ($name in $previous.Keys) {
            Set-ProcessEnvironmentVariable $name $previous[$name]
        }
    }
}

$repo = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '..')).FullName
if (-not $TargetDir) { $TargetDir = Join-Path $repo 'target' }
$TargetDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($TargetDir)
$launcherTargetDir = Join-Path $TargetDir 'launcher'
$targetTriple = 'x86_64-pc-windows-msvc'
$launcherDir = Join-Path $repo 'launcher'

# The commit being released, and a clean checkout so the build matches it.
$commit = (& git -C $repo rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0 -or $commit -notmatch '^[0-9a-f]{40}$') { throw 'Could not read the checkout commit.' }
if (-not $AllowDirty) {
    $status = & git -C $repo status --porcelain=v1 --untracked-files=all
    if ($LASTEXITCODE -ne 0) { throw 'Could not check the checkout for uncommitted changes.' }
    # Only the seven untracked local icon drafts are exempt. Tracked changes still count.
    $dirty = $status | Where-Object { $_ -cnotmatch '^\?\? launcher/src-tauri/icons/icon-[1-7]\.png$' }
    if ($dirty) {
        throw "The checkout has uncommitted changes:`n$($dirty -join "`n")`nCommit them or pass -AllowDirty."
    }
}

# One version everywhere: the launcher reads its own to offer updates.
$version = Get-LauncherVersion (Join-Path $launcherDir 'src-tauri\Cargo.toml')
$versions = [ordered]@{
    'launcher/src-tauri/Cargo.toml' = $version
    'launcher/src-tauri/Cargo.lock' = Get-LauncherVersion (Join-Path $launcherDir 'src-tauri\Cargo.lock')
    'launcher/src-tauri/tauri.conf.json' = (Get-Content -Raw (Join-Path $launcherDir 'src-tauri\tauri.conf.json') | ConvertFrom-Json).version
    'launcher/package.json' = (Get-Content -Raw (Join-Path $launcherDir 'package.json') | ConvertFrom-Json).version
    'CHANGELOG.md' = ([regex]::Match((Get-Content -Raw (Join-Path $repo 'CHANGELOG.md')), '(?m)^## (\d\S*)')).Groups[1].Value
}
$mismatches = @($versions.Values | Where-Object { $_ -isnot [string] -or $_ -cne $version })
if ($version -notmatch '^\d+\.\d+\.\d+$' -or $mismatches.Count) {
    throw "Versions disagree: $(($versions.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join ', ')."
}

# The trainer menu's files, from the private folder, checked before the long build.
if (-not $PrivateDir) { $PrivateDir = Join-Path (Split-Path -Parent $repo) 'beer-private' }
$trainerSource = Join-Path $PrivateDir 'trainer'
$trainerFiles = @((Import-PowerShellDataFile -LiteralPath (Join-Path $PSScriptRoot 'trainer-files.psd1')).Files)
foreach ($file in $trainerFiles) {
    $path = Join-Path $trainerSource $file.Name
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "The trainer files are missing: '$path' not found. Pass -PrivateDir (or set BEER_PRIVATE_DIR) to the private folder that holds trainer\."
    }
    if ($file.Sha256 -and (Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash -ne $file.Sha256) {
        throw "'$path' does not have the SHA-256 listed in scripts\trainer-files.psd1, so it was not packaged."
    }
}

# Resolve the installer tool before the long build: a missing NSIS should fail now,
# not after the fat-LTO link and shader pass (the pnpm check below does the same).
$makensis = if (-not $SkipInstaller) { Find-Makensis } else { $null }

$exe = Join-Path $TargetDir "$targetTriple\release\beer.exe"
$launcherExe = Join-Path $launcherTargetDir 'release\beer-launcher.exe'

if ($SkipBuild) {
    foreach ($path in @($exe, $launcherExe)) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "Release executable missing at '$path'. Run the script without -SkipBuild first."
        }
    }
    $ids = @(Get-BuildIds ([IO.File]::ReadAllBytes($exe)))
    if ($ids.Count -ne 1 -or -not $ids[0].StartsWith($commit.Substring(0, 12) + '-')) {
        throw "'$exe' was not built by this script from commit $($commit.Substring(0, 12)). Run without -SkipBuild."
    }
    $buildId = $ids[0]
} else {
    $buildId = $commit.Substring(0, 12) + '-' + (Get-Date).ToUniversalTime().ToString('yyyyMMddHHmmss')
    $dxc = Find-Dxc
    & $dxc -help | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "DXC failed to start at '$dxc'." }

    # pnpm builds the launcher's web UI: check for it (or corepack's) before the long fat-LTO
    # build rather than failing after it (#128).
    $pnpm = @(if (Get-Command pnpm -ErrorAction SilentlyContinue) {
        'pnpm'
    } elseif (Get-Command corepack -ErrorAction SilentlyContinue) {
        'corepack', 'pnpm'
    } else {
        throw "pnpm not found on PATH, and corepack is unavailable. Install pnpm or run 'corepack enable' before building a release."
    })
    $pnpmArgs = @($pnpm | Select-Object -Skip 1)
    # (judged by the exit code alone, as Invoke-Build does: corepack's pnpm writes a download
    # notice to stderr on first use)
    $preference = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $pnpm[0] @pnpmArgs --version | Out-Null
    } finally {
        $ErrorActionPreference = $preference
    }
    if ($LASTEXITCODE -ne 0) { throw "pnpm failed to start ('$($pnpm -join ' ') --version')." }

    # Fail on dependency or UI errors before spending minutes linking the runtime.
    Invoke-Build $launcherDir @{ COREPACK_ENABLE_AUTO_PIN = '0' } { & $pnpm[0] @pnpmArgs install --frozen-lockfile }
    Invoke-Build $launcherDir @{ COREPACK_ENABLE_AUTO_PIN = '0' } { & $pnpm[0] @pnpmArgs run build }

    # No local paths in the programs: source, registry and toolchain paths are
    # remapped (the last matching prefix wins, so the target folder, which can be
    # inside the checkout, comes after it), and the PDB is named without its folder.
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
    $privacyFlags = @(
        "--remap-path-prefix=$cargoHome=/cargo"
        "--remap-path-prefix=$rustupHome=/rustup"
        "--remap-path-prefix=$repo=/beer"
        "--remap-path-prefix=$TargetDir=/target"
        '-Clink-arg=/PDBALTPATH:%_PDB%'
    )
    $separator = [string][char]0x1f
    # The C and C++ libraries' __FILE__ (asserts) without the checkout's folder.
    $trim = "/d1trimfile:$repo\"

    # beer.exe: fat LTO and one codegen unit, as the published builds are.
    $beerFlags = @("-Ctarget-cpu=$TargetCpu") + $privacyFlags
    if (-not $PgoDir) { $PgoDir = Join-Path $TargetDir 'pgo' }
    $pgoRaw = Join-Path $PgoDir 'raw'
    if ($Pgo -eq 'generate') {
        New-Item -ItemType Directory -Force -Path $pgoRaw | Out-Null
        $beerFlags += @("-Cprofile-generate=$pgoRaw", '--cfg', 'beer_pgo')
    } elseif ($Pgo -eq 'use') {
        $raws = @(Get-ChildItem -LiteralPath $pgoRaw -Filter '*.profraw' -File -ErrorAction SilentlyContinue)
        if ($raws.Count -eq 0) { throw "No profile counts in '$pgoRaw': build with -Pgo generate and play one session first." }
        $sysroot = (& rustc --print sysroot).Trim()
        $profdata = Join-Path $sysroot "lib\rustlib\$targetTriple\bin\llvm-profdata.exe"
        if (-not (Test-Path -LiteralPath $profdata)) {
            throw "llvm-profdata not found at '$profdata'. Run 'rustup component add llvm-tools' in the checkout."
        }
        $merged = Join-Path $PgoDir 'beer.profdata'
        & $profdata merge -o $merged @($raws.FullName)
        if ($LASTEXITCODE -ne 0) { throw "llvm-profdata failed to merge '$pgoRaw'." }
        $beerFlags += @("-Cprofile-use=$merged", '-Cllvm-args=-pgo-warn-mismatch=false')
    }
    Invoke-Build $repo @{
        DXC = $dxc
        CFLAGS = $trim
        CXXFLAGS = $trim
        RUSTFLAGS = $null
        CARGO_ENCODED_RUSTFLAGS = $beerFlags -join $separator
        CARGO_TARGET_DIR = $TargetDir
        CARGO_PROFILE_RELEASE_LTO = $Lto
        CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '1'
        BEER_BUILD_ID = $buildId
    } { cargo build --release --locked -p beer --target $targetTriple }

    # Embed the web UI built above.
    Invoke-Build (Join-Path $launcherDir 'src-tauri') @{
        RUSTFLAGS = $null
        CARGO_ENCODED_RUSTFLAGS = $privacyFlags -join $separator
        CARGO_TARGET_DIR = $launcherTargetDir
        BEER_BUILD_ID = $buildId
    } { cargo build --release --locked }
}

Assert-BuildId 'beer.exe' ([IO.File]::ReadAllBytes($exe)) $buildId
Assert-BuildId 'beer-launcher.exe' ([IO.File]::ReadAllBytes($launcherExe)) $buildId

# build.rs writes shader output below the checkout, independent of CARGO_TARGET_DIR.
$shaderSource = Join-Path $repo 'shaders\replace'
$shaderOutput = Join-Path $repo 'target\shader-replace'
# Exclude shaders listed in RETIRED (crates/beer-gpu/src/shader_replace.rs) so clean installs
# do not ship unused graphics-stage replacements or log "is retired" lines on boot (#227).
$shaderReplaceRs = Get-Content -Raw (Join-Path $repo 'crates\beer-gpu\src\shader_replace.rs')
# Fail closed if the Rust format changes, even if some entries still look valid.
$retiredBlocks = [regex]::Matches(($shaderReplaceRs -replace '(?m)//.*$', ''),
    '(?ms)^[ \t]*const RETIRED:\s*&\[&str\]\s*=\s*&\[(.*?)\];')
if ($retiredBlocks.Count -ne 1) { throw 'Expected one RETIRED shader list in shader_replace.rs.' }
$retiredBlock = $retiredBlocks[0].Groups[1].Value.Trim() -replace ',$', ''
$retiredShaders = foreach ($entry in $retiredBlock.Split(',')) {
    if ($entry.Trim() -cnotmatch '^"([0-9a-f]{16}\.(?:compute|pixel|vertex|mesh))"$') {
        throw "Invalid or empty RETIRED shader entry in shader_replace.rs: '$entry'."
    }
    $Matches[1]
}
$latestInclude = Get-ChildItem -LiteralPath (Join-Path $repo 'shaders') -File -Recurse |
    Where-Object Extension -In '.hlsli', '.h' |
    Sort-Object LastWriteTimeUtc -Descending |
    Select-Object -First 1
$sources = @(Get-ChildItem -LiteralPath $shaderSource -File |
    Where-Object Extension -In '.hlsl', '.views', '.interface', '.cbvs', '.srvs', '.tsrvs', '.tuavs' |
    Where-Object {
        $stem = [IO.Path]::GetFileNameWithoutExtension($_.Name).ToLowerInvariant()
        $retiredShaders -notcontains $stem
    })
if (-not ($sources | Where-Object Extension -EQ '.hlsl')) { throw 'No replacement shader sources found.' }

$shaderFiles = foreach ($source in $sources) {
    $name = if ($source.Extension -eq '.hlsl') {
        [IO.Path]::ChangeExtension($source.Name, '.dxil')
    } else {
        $source.Name
    }
    $path = Join-Path $shaderOutput $name
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing shader output '$path'." }
    $output = Get-Item -LiteralPath $path
    if ($source.Extension -eq '.hlsl') {
        if ($output.Length -lt 32 -or $output.LastWriteTimeUtc -lt $source.LastWriteTimeUtc -or
            ($latestInclude -and $output.LastWriteTimeUtc -lt $latestInclude.LastWriteTimeUtc)) {
            throw "Shader output '$path' is incomplete or stale. Rebuild before packaging."
        }
    } elseif ((Get-FileHash -LiteralPath $path).Hash -ne (Get-FileHash -LiteralPath $source.FullName).Hash) {
        throw "Shader metadata '$path' differs from its source. Rebuild before packaging."
    }
    $output
}


$package = 'beer-win64'
$zipName = "$package.zip"
$setupName = 'BEER-Setup.exe'
$dist = Join-Path $repo 'dist'
$release = Join-Path $dist $package
$stage = Join-Path $dist ('.release-' + [guid]::NewGuid().ToString('N') + '.part')
$payload = Join-Path $stage $package
$backup = Join-Path $stage 'previous'

$rootFiles = @('beer.exe', 'beer-launcher.exe', 'LICENSE', 'README.txt', 'CHANGELOG.md')
$trainerNames = @{ 'licenses' = @(); 'trainer' = @() }
foreach ($file in $trainerFiles) {
    # An entry may name the file differently from the private folder (a neutral license name).
    $folder, $entryName = $file.Entry.Split('/', 2)
    if (-not $trainerNames.ContainsKey($folder) -or -not $entryName -or $entryName.Contains('/')) {
        throw "Unexpected entry in scripts\trainer-files.psd1: $($file.Entry)"
    }
    $trainerNames[$folder] += [regex]::Escape($entryName)
}
$subfolders = @{
    'licenses' = '^((memory-allocator-(LICENSE|NOTICES)|texture-decoder-LICENSES|hdr-library-LICENSE|trainer-loader-(NOTICE|LICENSE))\.txt' +
        (($trainerNames['licenses'] | ForEach-Object { "|$_" }) -join '') + ')$'
    'shader-replace' = '^([0-9a-f]{16}\.(compute|pixel|vertex|mesh)((\.direct)?(\.steady)?\.(dxil|views|interface|cbvs|srvs|tsrvs|tuavs)|\.hdr\.dxil)|SHA256SUMS\.txt)$'
    'trainer' = '^(' + ($trainerNames['trainer'] -join '|') + ')$'
    'linux' = '^((build-launcher|run|setup|common)\.sh|README\.md)$'
}
$copies = [ordered]@{
    'LICENSE' = 'LICENSE'
    'README.txt' = 'docs\README-release.txt'
    'CHANGELOG.md' = 'CHANGELOG.md'
    'licenses/memory-allocator-LICENSE.txt' = 'crates\beer-gpu\d3d12ma\LICENSE.txt'
    'licenses/memory-allocator-NOTICES.txt' = 'crates\beer-gpu\d3d12ma\NOTICES.txt'
    'licenses/texture-decoder-LICENSES.txt' = 'crates\beer-texfast\THIRD_PARTY_LICENSES.txt'
    'licenses/hdr-library-LICENSE.txt' = 'launcher\licenses\hdr-library-LICENSE.txt'
    'licenses/trainer-loader-NOTICE.txt' = 'launcher\licenses\trainer-loader-NOTICE.txt'
    'licenses/trainer-loader-LICENSE.txt' = 'launcher\licenses\trainer-loader-LICENSE.txt'
    # Linux (experimental): the run and setup scripts, and the script that builds the
    # launcher for Linux on the player's PC from this release's source zip.
    'linux/build-launcher.sh' = 'linux\build-launcher.sh'
    'linux/run.sh' = 'linux\run.sh'
    'linux/setup.sh' = 'linux\setup.sh'
    'linux/common.sh' = 'linux\common.sh'
    'linux/README.md' = 'linux\README.md'
}
# The trainer menu (off by default in the launcher), from the private folder.
foreach ($file in $trainerFiles) {
    $copies[$file.Entry] = Join-Path $trainerSource $file.Name
}

# A release folder where someone installed runtimes or copied personal data is in use.
if (Test-Path -LiteralPath $release) {
    $existing = Get-Item -LiteralPath $release -Force
    if (-not $existing.PSIsContainer -or $existing.FullName -ne $release -or
        ($existing.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected a normal release folder at '$release'."
    }
    foreach ($item in Get-ChildItem -LiteralPath $release -Force) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Move '$($item.FullName)' out of the release folder before rebuilding."
        }
        if ($item.PSIsContainer -and $subfolders.ContainsKey($item.Name)) {
            foreach ($file in Get-ChildItem -LiteralPath $item.FullName -Force) {
                if ($file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
                    $file.Name -notmatch $subfolders[$item.Name]) {
                    throw "Move '$($file.FullName)' out of the release folder before rebuilding."
                }
            }
        } elseif ($item.PSIsContainer -or $item.Name -notin $rootFiles) {
            throw "Move '$($item.FullName)' out of the release folder before rebuilding."
        }
    }
}

try {
    New-Item -ItemType Directory -Path $payload -Force | Out-Null
    foreach ($folder in $subfolders.Keys) {
        New-Item -ItemType Directory -Path (Join-Path $payload $folder) | Out-Null
    }
    Copy-Item -LiteralPath $exe -Destination (Join-Path $payload 'beer.exe')
    Copy-Item -LiteralPath $launcherExe -Destination (Join-Path $payload 'beer-launcher.exe')
    foreach ($name in $copies.Keys) {
        $from = if ([IO.Path]::IsPathRooted($copies[$name])) { $copies[$name] } else { Join-Path $repo $copies[$name] }
        Copy-Item -LiteralPath $from -Destination (Join-Path $payload $name)
    }
    foreach ($file in $trainerFiles | Where-Object { $_.Sha256 }) {
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $payload $file.Entry)).Hash -ne $file.Sha256) {
            throw "The copied $($file.Entry) does not have its listed SHA-256."
        }
    }
    foreach ($shader in $shaderFiles) {
        Copy-Item -LiteralPath $shader.FullName -Destination (Join-Path $payload 'shader-replace')
    }
    # The shaders' checksums: the launcher checks the installed folder against them at start
    # (pcsetup.rs, check_shader_replace), so a damaged or mixed extract is named, not played.
    $sums = foreach ($shader in $shaderFiles | Sort-Object Name) {
        $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $payload "shader-replace\$($shader.Name)")).Hash.ToLowerInvariant()
        "$hash  $($shader.Name)"
    }
    [IO.File]::WriteAllText((Join-Path $payload 'shader-replace\SHA256SUMS.txt'), (($sums -join "`n") + "`n"))

    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = Join-Path $stage $zipName
    $entryNames = @('beer.exe', 'beer-launcher.exe') + @($copies.Keys) +
        @($shaderFiles | ForEach-Object { "shader-replace/$($_.Name)" }) + @('shader-replace/SHA256SUMS.txt')
    $archive = [IO.Compression.ZipFile]::Open($zip, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($entryName in $entryNames) {
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $archive, (Join-Path $payload $entryName), $entryName, [IO.Compression.CompressionLevel]::Optimal)
        }
    } finally {
        $archive.Dispose()
    }

    # Check what was zipped, not only what was built: every file present, both programs this build.
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $entries = @{}
        foreach ($entry in $archive.Entries) { $entries[$entry.FullName] = $entry }
        $missing = @($entryNames | Where-Object { -not $entries.ContainsKey($_) })
        if ($missing) { throw "The zip is missing: $($missing -join ', ')." }
        foreach ($name in @('beer.exe', 'beer-launcher.exe')) {
            $memory = New-Object IO.MemoryStream
            $stream = $entries[$name].Open()
            try { $stream.CopyTo($memory) } finally { $stream.Dispose() }
            Assert-BuildId "zipped $name" $memory.ToArray() $buildId
        }
        # The updater of every launcher already installed takes at most 256 MB
        # in all and 128 MB a file (MAX_RELEASE_ZIP, MAX_RELEASE_MEMBER in
        # launcher\src-tauri\src\updater.rs): a larger package cannot be installed by them.
        $unpacked = ($archive.Entries | Measure-Object -Property Length -Sum).Sum
        $largest = $archive.Entries | Sort-Object Length -Descending | Select-Object -First 1
        if ($unpacked -gt 256MB -or $largest.Length -gt 128MB -or (Get-Item -LiteralPath $zip).Length -gt 256MB) {
            throw "The zip is too large for the launcher's updater ($([math]::Round($unpacked / 1MB)) MB unpacked, largest file $($largest.FullName))."
        }
    } finally {
        $archive.Dispose()
    }

    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLowerInvariant()
    $sumLines = New-Object System.Collections.Generic.List[string]
    $sumLines.Add("$hash  $zipName")

    # The source of this exact build (GPL): the released commit, as git has it.
    $sourceName = "beer-$version-source.zip"
    $sourceZip = Join-Path $stage $sourceName
    & git -C $repo archive --format=zip "--prefix=beer-$version-source/" -o $sourceZip $commit
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $sourceZip -PathType Leaf)) {
        throw 'git archive did not write the source zip.'
    }
    $sourceHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $sourceZip).Hash.ToLowerInvariant()
    $sumLines.Add("$sourceHash  $sourceName")

    $setup = $null
    if ($makensis) {
        $nsi = Join-Path $PSScriptRoot 'beer-setup.nsi'
        $icon = Join-Path $launcherDir 'src-tauri\icons\icon.ico'
        $setup = Join-Path $stage $setupName
        # Derive the uninstaller from the ZIP allowlist. User scripts and
        # custom replacements can share the same directories.
        $uninstallFiles = Join-Path $stage 'uninstall-files.nsh'
        $deletes = foreach ($entryName in $entryNames) {
            if ($entryName -notmatch '^[a-zA-Z0-9_./-]+$' -or $entryName.Contains('..')) {
                throw "Unexpected package name: $entryName"
            }
            'Delete "$INSTDIR\' + $entryName.Replace('/', '\') + '"'
        }
        Set-Content -LiteralPath $uninstallFiles -Value $deletes -Encoding ascii
        Invoke-Build $repo @{} {
            & $makensis /V2 "/DVERSION=$version" "/DPAYLOAD=$payload" "/DICON=$icon" "/DOUTFILE=$setup" "/DUNINSTALL_FILES=$uninstallFiles" $nsi
        }
        if (-not (Test-Path -LiteralPath $setup -PathType Leaf) -or (Get-Item -LiteralPath $setup).Length -lt 1MB) {
            throw "NSIS installer '$setup' is missing or unexpectedly small."
        }
        $setupHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $setup).Hash.ToLowerInvariant()
        $sumLines.Add("$setupHash  $setupName")
    }

    $sums = Join-Path $stage 'SHA256SUMS.txt'
    Set-Content -LiteralPath $sums -Value $sumLines -Encoding ascii

    if (Test-Path -LiteralPath $release) { [IO.Directory]::Move($release, $backup) }
    try {
        # A locked old installer must stop a portable-only release before the new
        # folder or zip appears. File.Delete is a no-op when no installer exists.
        if ($SkipInstaller) { [IO.File]::Delete((Join-Path $dist $setupName)) }
        [IO.Directory]::Move($payload, $release)
    } catch {
        if (Test-Path -LiteralPath $backup) { [IO.Directory]::Move($backup, $release) }
        throw
    }
    Move-Item -LiteralPath $zip -Destination (Join-Path $dist $zipName) -Force
    Move-Item -LiteralPath $sourceZip -Destination (Join-Path $dist $sourceName) -Force
    if ($setup) {
        Move-Item -LiteralPath $setup -Destination (Join-Path $dist $setupName) -Force
    }
    Move-Item -LiteralPath $sums -Destination (Join-Path $dist 'SHA256SUMS.txt') -Force
} finally {
    $preserveBackup = (Test-Path -LiteralPath $backup) -and -not (Test-Path -LiteralPath $release)
    if ($preserveBackup) {
        Write-Warning "The previous release folder is still at '$backup'."
    } elseif (Test-Path -LiteralPath $stage -PathType Container) {
        $resolvedStage = (Resolve-Path -LiteralPath $stage).ProviderPath
        if ($resolvedStage -eq $stage -and $resolvedStage.StartsWith("$dist\", [StringComparison]::OrdinalIgnoreCase)) {
            Remove-Item -LiteralPath $resolvedStage -Recurse -Force
        }
    }
}

$installerNote = if ($makensis) { ", $(Join-Path $dist $setupName)" } else { '' }
Write-Host "Wrote $(Join-Path $dist $zipName), $sourceName$installerNote and SHA256SUMS.txt: v$version, build $buildId ($(@($shaderFiles).Count) shader files)."
