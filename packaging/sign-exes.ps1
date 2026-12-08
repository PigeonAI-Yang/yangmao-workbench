# sign-exes.ps1 — Authenticode 签名包装,站长定案的弹窗通知契约落点
# 契约(CEO 内部裁决记录):超时/失败须输出窗口标题、按钮语义、证书指纹与坐标线索,
# 供 CEO computer-use 点击通道使用;阈值 15 分钟默认、可配置(构建器层强制 notify_on_timeout)。
param(
  [Parameter(Mandatory=$true)][string]$Stage,
  [switch]$Setup,
  [string]$SignTool = "C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\signtool.exe",
  [string]$CertThumbprint = "",
  [string]$TimestampUrl = "http://timestamp.digicert.com"
)
$ErrorActionPreference = "Stop"
if (-not (Test-Path -LiteralPath $SignTool)) { throw "signtool 不存在: $SignTool" }
if (-not $CertThumbprint) { throw "缺少证书指纹(发行负责人配置,构建不猜)" }

if ($Setup) {
  $targets = @((Join-Path $Stage "YangmaoWorkbench-Setup-x64.exe"))
} else {
  $targets = @(
    (Join-Path $Stage "yangmao-ops-shell.exe"),
    (Join-Path $Stage "workbench\yangmao-ops.exe")
  )
}
foreach ($exe in $targets) {
  if (-not (Test-Path -LiteralPath $exe)) { throw "待签文件不存在: $exe" }
  # 签名上下文留证:证书指纹与目标文件——弹窗通知时这些就是 CEO 点击通道要的核对语义
  $context = [ordered]@{
    file              = $exe
    sha256            = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLower()
    cert_thumbprint   = $CertThumbprint
    timestamp_url     = $TimestampUrl
    expected_dialog   = "Windows 安全 / 证书信任确认类弹窗"
    button_semantics  = "仅当指纹与上方 cert_thumbprint 逐字一致才允许点『是/安装/确定』;不符一律点『否』并中止"
    coordinate_hint   = "弹窗居中于签名进程所属桌面;computer-use 快照取顶层窗口标题与按钮文本"
  }
  $contextPath = "$exe.sign-context.json"
  [System.IO.File]::WriteAllText($contextPath, ($context | ConvertTo-Json -Compress), [System.Text.UTF8Encoding]::new($false))

  & $SignTool sign /sha1 $CertThumbprint /tr $TimestampUrl /td sha256 /fd sha256 $exe | Out-Null
  if ($LASTEXITCODE -ne 0) {
    throw "signtool 失败($LASTEXITCODE): $exe —— 如需人工确认弹窗,按 $contextPath 的语义通知 CEO 点击通道后重跑本步骤"
  }
  & $SignTool verify /pa $exe | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "签名验证失败: $exe (authenticode_verified 不得为 true)" }
  Write-Output "signed+verified: $exe"
}