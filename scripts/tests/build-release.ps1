# Run with Windows PowerShell. Exercises the real packager without Cargo, DXC or NSIS.
$ErrorActionPreference = 'Stop'
$temp = [IO.Path]::GetTempPath()
$fixture = Join-Path $temp ('beer-package-' + [guid]::NewGuid().ToString('N'))
$packager = Join-Path $fixture 'scripts\build-release.ps1'
$target = Join-Path $fixture 'target'
$oldPrivate = $env:BEER_PRIVATE_DIR

function Set-FixtureFile([string]$Name, [string]$Content) {
    $path = Join-Path $fixture $Name
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))
    [IO.File]::WriteAllText($path, $Content)
}

# No commits needed. Leave status to Git so the test exercises its real porcelain output.
function git {
    if ($args[2] -eq 'rev-parse') { return 'a' * 40 }
    # The fixture has no commit to archive: stand in for the source zip.
    if ($args[2] -eq 'archive') {
        [IO.File]::WriteAllText($args[[array]::IndexOf($args, '-o') + 1], 'source fixture')
        return
    }
    & git.exe @args
}

function Assert-PackageFailure([string]$Pattern) {
    try {
        & $packager -TargetDir $target -SkipBuild -SkipInstaller
    } catch {
        if ($_.Exception.Message -notmatch $Pattern) { throw }
        return
    }
    throw "Expected packaging to fail with '$Pattern'."
}

try {
    [void][IO.Directory]::CreateDirectory((Split-Path -Parent $packager))
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '..\build-release.ps1') -Destination $packager
    foreach ($file in @('LICENSE', 'docs/README-release.txt', 'crates/beer-texfast/THIRD_PARTY_LICENSES.txt',
        'launcher/licenses/hdr-library-LICENSE.txt', 'launcher/licenses/trainer-loader-NOTICE.txt',
        'launcher/licenses/trainer-loader-LICENSE.txt',
        'crates/beer-gpu/d3d12ma/LICENSE.txt', 'crates/beer-gpu/d3d12ma/NOTICES.txt',
        'linux/build-launcher.sh', 'linux/run.sh', 'linux/setup.sh', 'linux/common.sh', 'linux/README.md')) {
        Set-FixtureFile $file 'fixture'
    }
    # The trainer files come from a private folder outside the checkout, checked by
    # the SHA-256 in scripts\trainer-files.psd1 (the fixture lists its own).
    $private = Join-Path $fixture 'private'
    $trainer = Join-Path $private 'trainer'
    $listed = Import-PowerShellDataFile -LiteralPath (Join-Path $PSScriptRoot '..\trainer-files.psd1')
    $rows = foreach ($file in $listed.Files) {
        $path = Join-Path $trainer $file.Name
        [void][IO.Directory]::CreateDirectory($trainer)
        [IO.File]::WriteAllText($path, "fixture $($file.Name)")
        $sha = if ($file.Sha256) { "; Sha256 = '$((Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash.ToLowerInvariant())'" } else { '' }
        "        @{ Name = '$($file.Name)'; Entry = '$($file.Entry)'$sha }"
    }
    Set-FixtureFile 'scripts/trainer-files.psd1' ("@{`n    Files = @(`n" + ($rows -join "`n") + "`n    )`n}")
    $env:BEER_PRIVATE_DIR = $private
    $package = 'name = "beer-launcher"' + "`n" + 'version = "1.2.3"'
    $lock = 'launcher/src-tauri/Cargo.lock'
    Set-FixtureFile 'launcher/src-tauri/Cargo.toml' "[package]`n$package"
    Set-FixtureFile $lock "version = 4`n[[package]]`n$package"
    Set-FixtureFile 'launcher/package.json' '{"version":"1.2.3"}'
    Set-FixtureFile 'launcher/src-tauri/tauri.conf.json' '{"version":"1.2.3"}'
    Set-FixtureFile 'CHANGELOG.md' "## Unreleased`n## 1.2.3 - Example"
    $rust = 'crates/beer-gpu/src/shader_replace.rs'
    $list = 'const RETIRED: &[&str] = &['
    Set-FixtureFile $rust ($list + " // ignored`n" + '"aaaaaaaaaaaaaaaa.pixel",];')
    foreach ($shader in 'aaaaaaaaaaaaaaaa.pixel', 'bbbbbbbbbbbbbbbb.compute') {
        Set-FixtureFile "shaders/replace/$shader.hlsl" 'fixture'
        Set-FixtureFile "target/shader-replace/$shader.dxil" ('0' * 32)
    }
    $id = 'BEER-BUILD-ID:aaaaaaaaaaaa-20260101000000;'
    Set-FixtureFile 'target/x86_64-pc-windows-msvc/release/beer.exe' $id
    Set-FixtureFile 'target/launcher/release/beer-launcher.exe' $id
    & git.exe init --quiet $fixture
    if ($LASTEXITCODE) { throw 'Fixture git init failed.' }
    # Ignore only the baseline files and outputs. New inputs must remain visible.
    $baseline = Get-ChildItem -LiteralPath $fixture -Recurse -File |
        ForEach-Object { $_.FullName.Substring($fixture.Length).Replace('\', '/') }
    Set-FixtureFile '.git/info/exclude' (($baseline + '/dist/') -join "`n")
    foreach ($i in 1..7) { Set-FixtureFile "launcher/src-tauri/icons/icon-$i.png" 'draft' }
    Set-FixtureFile 'dist/BEER-Setup.exe' 'old installer'
    Set-FixtureFile 'dist/beer-win64.zip' 'old zip'
    Set-FixtureFile 'dist/beer-win64/README.txt' 'old folder'
    $setup = Join-Path $fixture 'dist\BEER-Setup.exe'
    $zip = Join-Path $fixture 'dist\beer-win64.zip'
    # A missing installer tool must be diagnosed before checking an absent
    # binary, so it fails before the long build.
    $oldNsis = $env:MAKENSIS
    try {
        $env:MAKENSIS = 'missing-' + [guid]::NewGuid().ToString('N') + '.exe'
        try {
            & $packager -TargetDir (Join-Path $fixture 'missing') -SkipBuild
            throw 'Expected the installer preflight to fail.'
        } catch {
            if ($_.Exception.Message -notmatch 'MAKENSIS points to') { throw }
        }
    } finally {
        if ($null -eq $oldNsis) { Remove-Item -LiteralPath Env:MAKENSIS -ErrorAction SilentlyContinue }
        else { $env:MAKENSIS = $oldNsis }
    }

    $handle = [IO.File]::Open($setup, 'Open', 'Read', 'None')
    try { Assert-PackageFailure 'BEER-Setup\.exe' } finally { $handle.Dispose() }
    if ([IO.File]::ReadAllText($zip) -ne 'old zip') { throw 'Published zip with locked installer.' }
    if ([IO.File]::ReadAllText((Join-Path $fixture 'dist\beer-win64\README.txt')) -ne 'old folder') {
        throw 'Did not restore the previous folder with locked installer.'
    }
    & {
        # Dot-source only the fixture copy, in an isolated scope, to exercise
        # the real environment helper without invoking cargo, pnpm or NSIS.
        . $packager -TargetDir $target -SkipBuild -SkipInstaller
        $key = 'BEER_FIXTURE_' + [guid]::NewGuid().ToString('N')
        try {
            Invoke-Build $fixture @{ $key = '1' } {
                if ([Environment]::GetEnvironmentVariable($key) -ne '1') { throw 'Variable not set.' }
                $LASTEXITCODE = 0
            }
            if ($null -ne [Environment]::GetEnvironmentVariable($key)) { throw 'Absent variable became empty.' }
            [Environment]::SetEnvironmentVariable($key, 'prior')
            try {
                Invoke-Build $fixture @{ $key = $null } {
                    if ($null -ne [Environment]::GetEnvironmentVariable($key)) { throw 'Variable not removed.' }
                    throw 'Simulated command failure.'
                }
                throw 'Ignored command failure.'
            } catch {
                if ($_.Exception.Message -ne 'Simulated command failure.') { throw }
            }
            if ([Environment]::GetEnvironmentVariable($key) -ne 'prior') { throw 'Variable not restored.' }
        } finally {
            Remove-Item -LiteralPath "Env:$key" -ErrorAction SilentlyContinue
        }
    }
    if (Test-Path -LiteralPath $setup) { throw 'Stale installer survived.' }
    $sums = [IO.File]::ReadAllText((Join-Path $fixture 'dist\SHA256SUMS.txt')).Trim()
    $source = Join-Path $fixture 'dist\beer-1.2.3-source.zip'
    if ([IO.File]::ReadAllText($source) -ne 'source fixture') { throw 'Missing source zip.' }
    $expected = "$((Get-FileHash -LiteralPath $zip).Hash)  beer-win64.zip`r`n$((Get-FileHash -LiteralPath $source).Hash)  beer-1.2.3-source.zip"
    if ($sums -ne $expected) { throw "Incorrect sums:`n$sums" }
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $shaders = @($archive.Entries.FullName -like 'shader-replace/*')
        if ($shaders.Count -ne 1 -or $shaders[0] -ne 'shader-replace/bbbbbbbbbbbbbbbb.compute.dxil') {
            throw "Unexpected packaged shaders: $shaders"
        }
        foreach ($file in $listed.Files) {
            if ($archive.Entries.FullName -notcontains $file.Entry) { throw "The zip lacks $($file.Entry)." }
        }
    } finally { $archive.Dispose() }

    # A trainer file that is not the listed one, or no private folder: no package.
    $hostFile = $listed.Files | Where-Object { $_.Sha256 } | Select-Object -First 1
    $hostPath = Join-Path $trainer $hostFile.Name
    [IO.File]::WriteAllText($hostPath, 'someone else''s build')
    Assert-PackageFailure 'SHA-256 listed'
    [IO.File]::WriteAllText($hostPath, "fixture $($hostFile.Name)")
    $env:BEER_PRIVATE_DIR = Join-Path $fixture 'no-private'
    Assert-PackageFailure 'trainer files are missing'
    $env:BEER_PRIVATE_DIR = $private

    Set-FixtureFile $lock ("[[package]]`n$package" -replace '1\.2\.3', '1.2.4')
    Assert-PackageFailure 'Versions disagree: .*Cargo\.lock=1\.2\.4'
    Set-FixtureFile $lock ("[[package]]`n$package" -replace 'beer-launcher', 'other')
    Assert-PackageFailure 'Expected one beer-launcher package'
    Set-FixtureFile $lock "[[package]]`n$package"
    Set-FixtureFile 'launcher/package.json' '{}'
    Assert-PackageFailure 'Versions disagree'
    Set-FixtureFile 'launcher/package.json' '{"version":"1.2.3"}'
    foreach ($bad in 'missing', "$list];", ($list + '"aaaaaaaaaaaaaaaa.pixel", UNKNOWN];')) {
        Set-FixtureFile $rust $bad
        Assert-PackageFailure 'RETIRED'
    }
    Set-FixtureFile $rust ($list + '"aaaaaaaaaaaaaaaa.pixel"];')
    Set-FixtureFile 'launcher/src-tauri/icons/icon-8.png' 'unexpected'
    Assert-PackageFailure '\?\? launcher/src-tauri/icons/icon-8\.png'
    Remove-Item -LiteralPath (Join-Path $fixture 'launcher/src-tauri/icons/icon-8.png')
    Set-FixtureFile 'shaders/replace/local.hlsli' 'untracked'
    Assert-PackageFailure '\?\? shaders/replace/local\.hlsli'
    Set-FixtureFile 'target/shader-replace/bbbbbbbbbbbbbbbb.compute.dxil' ('1' * 32)
    & $packager -TargetDir $target -SkipBuild -SkipInstaller -AllowDirty
    Write-Host 'Release packaging checks passed.'
} finally {
    if ($null -eq $oldPrivate) { Remove-Item -LiteralPath Env:BEER_PRIVATE_DIR -ErrorAction SilentlyContinue }
    else { $env:BEER_PRIVATE_DIR = $oldPrivate }
    if ((Test-Path -LiteralPath $fixture) -and (Resolve-Path -LiteralPath $fixture).ProviderPath -eq $fixture -and
        $fixture.StartsWith($temp, [StringComparison]::OrdinalIgnoreCase)) {
        Remove-Item -LiteralPath $fixture -Recurse -Force
    }
}
