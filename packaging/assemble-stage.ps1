# assemble-stage.ps1 — 按发行文档暂存布局拼装(发行负责人复核后启用)
# 对照 workbench-windows-install.md「发行输入与命令」逐条:
#   yangmao-ops-shell.exe / workbench/{bundle.json,update.json,yangmao-ops.exe,assets,site,seed,plugins,runtime} / redist
param(
  [Parameter(Mandatory=$true)][string]$Stage,
  [Parameter(Mandatory=$true)][string]$Version,
  [string]$ReaderVersion = "0.1.0"
)
$ErrorActionPreference = "Stop"
$src = Join-Path $Stage "src"
$wb  = Join-Path $Stage "workbench"

# 1) 双 exe —— 文档要求两个 Release x64
$hostExe  = Join-Path $src "target\x86_64-pc-windows-msvc\release\yangmao-ops.exe"
$shellExe = Join-Path $src "desktop\target\x86_64-pc-windows-msvc\release\yangmao-ops-shell.exe"
foreach ($p in @($hostExe, $shellExe)) {
  if (-not (Test-Path -LiteralPath $p)) { throw "缺少构建产物: $p" }
}
New-Item -ItemType Directory -Force -Path $wb | Out-Null
Copy-Item -LiteralPath $shellExe -Destination (Join-Path $Stage "yangmao-ops-shell.exe") -Force
Copy-Item -LiteralPath $hostExe  -Destination (Join-Path $wb "yangmao-ops.exe") -Force

# 2) bundle.json —— 版本绑定定版;回退合同 workbench-data.v1(文档硬性要求)
$bundle = [ordered]@{
  schema_version   = 1
  version          = $Version
  reader_version   = $ReaderVersion
  rollback_contract = "workbench-data.v1"
}
$bundlePath = Join-Path $wb "bundle.json"
[System.IO.File]::WriteAllText($bundlePath, ($bundle | ConvertTo-Json -Compress), [System.Text.UTF8Encoding]::new($false))

# 3) update.json —— 启用自动更新时由发行负责人预置可信清单地址;缺省不生成(宿主报 unconfigured)
#    (运维配置,不属于构建器职责,见文档「第一次启用更新前」一节)

# 4) UI dist-next —— 完成选择器与能力链接的前端包(文档:不可用旧 Next 构建)
$dist = Join-Path $src "dist-next"
if (-not (Test-Path -LiteralPath (Join-Path $dist "index.html"))) { throw "缺少 UI 构建产物: $dist\index.html" }
$assets = Join-Path $wb "assets"
New-Item -ItemType Directory -Force -Path $assets | Out-Null
Copy-Item -LiteralPath (Join-Path $dist "index.html") -Destination $assets -Force
if (Test-Path -LiteralPath (Join-Path $dist "assets")) {
  Copy-Item -LiteralPath (Join-Path $dist "assets") -Destination $assets -Recurse -Force
}

# 5) 文档树 / 初始库 / 插件 / 运行时 —— 均为发行负责人运维件,校验存在与文档硬条件,不伪造内容
# Reader 属快照内构件不是运维件:源码就在发行快照 reader/,按文档既定布局
# 拷进 workbench/plugins/yangmao.reader.pyaireader/<reader_version>/ ——
# 文档原句「Reader 的 plugin.json、src/、scripts/reader_preflight.py 和 LICENSE 放在 workbench/plugins/yangmao.reader.pyaireader/0.1.0/」,
# 运行时加载(plugin_host.rs 按 id/version 拼路径)与 bundle-verify 发行校验同一形状。
$readerSrc = Join-Path $src "reader"
$readerManifest = Join-Path $readerSrc "plugin.json"
if (-not (Test-Path -LiteralPath $readerManifest)) { throw "快照内缺少 Reader 发行清单: $readerManifest" }
$manifestJson = Get-Content -LiteralPath $readerManifest -Raw -Encoding UTF8 | ConvertFrom-Json
$readerVersionActual = [string]$manifestJson.version
if ($readerVersionActual -ne $ReaderVersion) { throw "快照内 Reader 版本 $readerVersionActual 与 bundle 绑定 $ReaderVersion 不符——按文档『实际版本以定版记录为准』请先核对定版" }
$readerDir = Join-Path $wb "plugins\yangmao.reader.pyaireader\$ReaderVersion"
New-Item -ItemType Directory -Force -Path $readerDir | Out-Null
foreach ($item in @("plugin.json", "src", "scripts", "LICENSE")) {
  $origin = Join-Path $readerSrc $item
  if (-not (Test-Path -LiteralPath $origin)) { throw "快照内 Reader 发行件缺失: $origin" }
  Copy-Item -LiteralPath $origin -Destination $readerDir -Recurse -Force
}

# update.json —— 文档既定布局「packaging/update.json(复制为 update.json)」,
# 快照内就是生产清单地址(packaging/update.json 由发行维护人值守),复制进包让自动更新链可实证;
# 缺省不生成则宿主如实报 unconfigured(文档「第一次启用更新前」)。
$updateJsonSrc = Join-Path $src "packaging\update.json"
if (Test-Path -LiteralPath $updateJsonSrc) {
  Copy-Item -LiteralPath $updateJsonSrc -Destination (Join-Path $wb "update.json") -Force
}

# 5) 文档树 / 初始库 / 运行时 —— 均为发行负责人运维件,校验存在与文档硬条件,不伪造内容
$required = @(
  (Join-Path $wb "site\docs\operations"),
  (Join-Path $wb "seed\ops.sqlite3"),
  (Join-Path $wb "runtime\python.exe"),
  (Join-Path $Stage "redist\MicrosoftEdgeWebView2RuntimeInstallerX64.exe")
)
$missing = @($required | Where-Object { -not (Test-Path -LiteralPath $_) })
if ($missing.Count -gt 0) {
  throw ("发行输入暂存不完整(需发行负责人按文档就位,构建器不伪造):`n - " + ($missing -join "`n - "))
}

# 5a) 初始库文档硬条件:无 WAL/SHM 残留、SQLite 完整性通过(文档原文「脱敏且有支撑快照的初始库,完整性通过,无 WAL/SHM」)
$seed = Join-Path $wb "seed\ops.sqlite3"
foreach ($sidecar in @("$seed-wal", "$seed-shm", "$seed-journal")) {
  if (Test-Path -LiteralPath $sidecar) { throw "初始库存在事务残留文件: $sidecar —— 文档禁止 WAL/SHM 入包" }
}
$integrity = (& python -c "import sqlite3,sys; db=sqlite3.connect(sys.argv[1]); r=db.execute('PRAGMA integrity_check').fetchone(); print(r[0] if r else 'FAIL')" $seed 2>&1 | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or $integrity -ne 'ok') { throw "初始库完整性检查未通过: $integrity" }

# 5b) Reader 形状校验并入上方拷贝段——版本化布局在拷贝时即校验,bundle-verify 做发行级严格校验,不孪生两套形状。

# 5c) runtime 文档硬条件:python.exe 在 runtime 根目录(上一步已校验),且不能只放单独 python.exe——至少要有 Lib 或 DLLs 痕迹证明是可迁移运行时
if (-not (Test-Path -LiteralPath (Join-Path $wb "runtime\Lib")) -and -not (Test-Path -LiteralPath (Join-Path $wb "runtime\DLLs"))) {
  Write-Warning "runtime 仅有 python.exe 而无 Lib/DLLs —— 文档要求可迁移 Windows x64 Python(含依赖、许可)及 uv.exe,请发行负责人确认"
}

Write-Output "assemble-stage OK: $bundlePath"
