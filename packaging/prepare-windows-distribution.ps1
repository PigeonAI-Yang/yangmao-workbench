param([Parameter(Mandatory)][string]$OutputDir)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$ProgressPreference = 'SilentlyContinue'

function Copy-RuntimeTree([string]$Source, [string]$Destination, [string[]]$Ignore) {
    python -c "import shutil, sys; shutil.copytree(sys.argv[1], sys.argv[2], ignore=shutil.ignore_patterns(*sys.argv[3:]))" $Source $Destination @Ignore
}

Set-Location (Split-Path -Parent $PSScriptRoot)
if (Test-Path -LiteralPath $OutputDir) { throw 'Distribution output directory must be new' }
$OutputDir = (New-Item -ItemType Directory -Path $OutputDir).FullName
$target = 'x86_64-pc-windows-msvc'
if (!$env:CARGO_TARGET_DIR) { throw 'Set CARGO_TARGET_DIR to the Windows build output directory' }
$binaries = Join-Path $env:CARGO_TARGET_DIR "$target/release"
$bundle = Join-Path $OutputDir 'bundle'
$workbench = Join-Path $bundle 'workbench'
$runtime = Join-Path $workbench 'runtime'
$release = Get-Content -LiteralPath packaging/bundle.json -Raw | ConvertFrom-Json
$readerMeta = Get-Content -LiteralPath reader/plugin.json -Raw | ConvertFrom-Json
if ($readerMeta.id -ne 'yangmao.reader.pyaireader' -or $readerMeta.version -ne $release.reader_version -or
    $readerMeta.version -notmatch '^\d+\.\d+\.\d+$') { throw 'Reader release metadata does not match' }
$reader = Join-Path $workbench "plugins/$($readerMeta.id)/$($readerMeta.version)"
$redist = Join-Path $bundle 'redist'
$docs = Join-Path $workbench 'site/docs/operations'
New-Item -ItemType Directory -Path $runtime,$reader,"$reader/scripts",$redist,$docs,"$workbench/seed" -Force | Out-Null

Copy-Item -LiteralPath "$binaries/yangmao-ops-shell.exe" -Destination $bundle
Copy-Item -LiteralPath "$binaries/yangmao-ops.exe",packaging/bundle.json,packaging/update.json,LICENSE -Destination $workbench
Copy-Item -LiteralPath dist-next -Destination "$workbench/assets" -Recurse
Copy-Item -LiteralPath docs/operations/windows-build.md -Destination $docs
Copy-Item -LiteralPath reader/plugin.json,reader/LICENSE -Destination $reader
Copy-Item -LiteralPath reader/src -Destination $reader -Recurse
Copy-Item -LiteralPath reader/scripts/reader_preflight.py -Destination "$reader/scripts"

# Stage the pinned GitHub runner's CPython without any runner site packages.
$python = python -c "import sys; assert sys.version_info[:3] == (3, 11, 9) and sys.maxsize > 2**32; print(sys.base_prefix)"
$pythonFiles = 'python.exe','python3.dll','python311.dll','vcruntime140.dll','vcruntime140_1.dll'
foreach ($file in $pythonFiles) { Copy-Item -LiteralPath "$python/$file" -Destination $runtime }
Copy-Item -LiteralPath "$python/LICENSE.txt" -Destination "$runtime/Python-LICENSE.txt"
Copy-RuntimeTree "$python/DLLs" "$runtime/DLLs" @('__pycache__','*.pyc')
Copy-RuntimeTree "$python/Lib" "$runtime/Lib" @('site-packages','__pycache__','*.pyc','test','tests','tkinter','idlelib','ensurepip')

$uvAsset = Join-Path $OutputDir 'uv.zip'
Invoke-WebRequest 'https://github.com/astral-sh/uv/releases/download/0.10.8/uv-x86_64-pc-windows-msvc.zip' -OutFile $uvAsset
if ((Get-FileHash -LiteralPath $uvAsset).Hash -ne '2e70ecd22196cbd9d14eefb700814bcafc5b75a0d8275b52e8402e5fe256d928') {
    throw 'Unexpected uv release archive hash'
}
Expand-Archive -LiteralPath $uvAsset -DestinationPath "$OutputDir/uv"
$uv = @(Get-ChildItem -LiteralPath "$OutputDir/uv" -Recurse -Filter uv.exe -File)
if ($uv.Count -ne 1) { throw 'Expected a single uv executable' }
Copy-Item -LiteralPath $uv[0].FullName -Destination $runtime

$packages = Join-Path $OutputDir 'sidecar-dependencies'
& "$runtime/uv.exe" pip install --python "$runtime/python.exe" --target $packages --link-mode copy --only-binary :all: --require-hashes -r reader/requirements-windows-sidecar.txt
# Wheel-generated command shims refer to the build machine and are not in the installed runtime contract.
$dest = "$runtime/Lib/site-packages"
New-Item -ItemType Directory -Path $dest | Out-Null
Get-ChildItem -LiteralPath $packages | Where-Object { $_.Name -notin @('bin','Scripts','__pycache__') -and $_.Extension -ne '.pyc' } |
    ForEach-Object {
        if ($_.PSIsContainer) {
            Copy-RuntimeTree $_.FullName (Join-Path $dest $_.Name) @('__pycache__','*.pyc')
        } else {
            Copy-Item -LiteralPath $_.FullName -Destination $dest
        }
    }

$webview = Join-Path $redist 'MicrosoftEdgeWebView2RuntimeInstallerX64.exe'
Invoke-WebRequest 'https://go.microsoft.com/fwlink/p/?LinkId=2124701' -OutFile $webview -TimeoutSec 180
$microsoft = Get-AuthenticodeSignature -LiteralPath $webview
if ($microsoft.Status -ne 'Valid' -or $microsoft.SignerCertificate.Subject -notmatch '(?:^|,\s*)CN=Microsoft Corporation(?:,|$)') {
    throw 'WebView2 redistributable was not signed by Microsoft'
}

cargo +1.93.1 metadata --locked --format-version 1 --filter-platform $target |
    Set-Content -LiteralPath "$OutputDir/metadata-host.json" -Encoding utf8NoBOM
cargo +1.93.1 metadata --locked --format-version 1 --filter-platform $target --manifest-path desktop/Cargo.toml --features workbench-next |
    Set-Content -LiteralPath "$OutputDir/metadata-shell.json" -Encoding utf8NoBOM
python packaging/dependency-notices.py $OutputDir .
$notices = Join-Path $workbench 'third-party'
Copy-Item -LiteralPath "$OutputDir/licenses" -Destination $notices -Recurse
Get-ChildItem -LiteralPath packaging/licenses | Copy-Item -Destination $notices -Recurse

python -c "import sys; from pathlib import Path; sys.path.insert(0, 'checks'); from installed import seed; seed(Path(sys.argv[1]))" "$workbench/seed/ops.sqlite3"
python checks/bundle-verify.py --distribution $bundle --nsis-files "$OutputDir/payload-files.nsh"
python packaging/check-windows-distribution.py $workbench $OutputDir
@{
    commit = (git rev-parse HEAD)
    version = $release.version
    platform = 'windows-x64'
    host_sha256 = (Get-FileHash -LiteralPath "$workbench/yangmao-ops.exe").Hash.ToLowerInvariant()
    shell_sha256 = (Get-FileHash -LiteralPath "$bundle/yangmao-ops-shell.exe").Hash.ToLowerInvariant()
    webview2_sha256 = (Get-FileHash -LiteralPath $webview).Hash.ToLowerInvariant()
    verified = @('bundle inventory','installed host','Reader start and stop')
} | ConvertTo-Json | Set-Content -LiteralPath "$OutputDir/build-receipt.json" -Encoding utf8NoBOM
