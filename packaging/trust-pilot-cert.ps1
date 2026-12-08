# trust-pilot-cert.ps1 — 内测/领航频道证书信任引导(缺口 3,站长定案前的路线无关准备)
# 用途:自签领航证书在 Windows 上不受信,安装前须在目标机器完成一次性信任导入。
# 本脚本只做三件事:1) 按指纹钉死核验证书字节 SHA-256(防掉包);2) 核验证书用途与有效期
#   (代码签名证书才许进 TrustedPublisher,过期/类型不符拒绝导入);3) 导入后逐项回读实证。
# 边界:仅用于领航/内测频道;正式频道若走 SignPath 公开签名,用户机器不需要本脚本。
# 需要管理员权限;导入是不可逆信任决策,执行前必须由发行负责人亲口确认指纹。
param(
  [string]$CodeSignThumbprint = "DDCA344E0FAC9B3A8548CD46207467575EFF58D3",
  [string]$TlsThumbprint = "",
  [string]$VerifyExe = "",
  [switch]$WhatIfOnly
)
$ErrorActionPreference = "Stop"

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltinRole]::Administrator)
if (-not $isAdmin) { throw "需要管理员权限运行(导入 LocalMachine 存储)。请用提升的终端重跑。" }

function Test-CertPurpose {
  param([object]$Cert, [string]$NeedEku, [string]$Label)
  # 到期/未生效核验:信任导入是长期决策,过期证书导入等于埋雷。
  $now = Get-Date
  if ($Cert.NotBefore -gt $now) { throw "$Label 证书尚未生效(NotBefore $($Cert.NotBefore))——拒绝导入。" }
  if ($Cert.NotAfter -lt $now) { throw "$Label 证书已过期(NotAfter $($Cert.NotAfter))——拒绝导入过期证书。" }
  # EKU 核验:代码签名用途才可进 TrustedPublisher;EKU 缺失或不含目标用途都拒绝,
  # 防止把 TLS/客户端证书误当代码签名证书导入,造成信任面错配。
  if ($NeedEku) {
    # EnhancedKeyUsageList 的表示对象不带 OID 值;正确取法是从 Extensions 里找
    # X509EnhancedKeyUsageExtension,其 EnhancedKeyUsages 才是带 OID 值的 OidCollection。
    $ekuExt = $Cert.Extensions | Where-Object { $_ -is [System.Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension] }
    $ekuOids = @()
    if ($ekuExt) { $ekuOids = @($ekuExt.EnhancedKeyUsages | ForEach-Object { $_.Value }) }
    if ($ekuOids.Count -eq 0) { throw "$Label 证书没有增强型密钥用法(EKU)扩展——无法证明它是$Label 证书,拒绝导入。" }
    if ($ekuOids -notcontains $NeedEku) {
      $names = ($Cert.EnhancedKeyUsageList | ForEach-Object { $_.FriendlyName }) -join ', '
      throw "$Label 证书 EKU 不含目标用途(实际: $names)——拒绝把非$Label 证书导入签名信任面。"
    }
  }
}

function Import-PinnedCert {
  param([string]$Thumbprint, [string[]]$Stores, [string]$Label, [string]$NeedEku = "")
  $src = Get-Item "Cert:\CurrentUser\My\$Thumbprint" -ErrorAction SilentlyContinue
  if (-not $src) { $src = Get-Item "Cert:\LocalMachine\My\$Thumbprint" -ErrorAction SilentlyContinue }
  if (-not $src) { throw "$Label 证书不在本机 My 存储: $Thumbprint —— 拒绝继续,绝不导入来路不明的证书文件。" }
  Test-CertPurpose -Cert $src -NeedEku $NeedEku -Label $Label
  $sha256 = [System.BitConverter]::ToString([System.Security.Cryptography.SHA256]::Create().ComputeHash($src.RawData)).Replace('-','').ToLower()
  Write-Output "$Label : $($src.Subject)"
  Write-Output "  thumbprint(sha1) = $Thumbprint"
  Write-Output "  cert-bytes-sha256 = $sha256"
  Write-Output "  issuer = $($src.Issuer)  notAfter = $($src.NotAfter)"
  Write-Output "  !! 人工核对:上方 sha256 必须与发行负责人当面对照的值逐字一致,不一致立即中止。"
  foreach ($store in $Stores) {
    $existing = Get-Item "Cert:\LocalMachine\$store\$Thumbprint" -ErrorAction SilentlyContinue
    if ($existing) { Write-Output "  已在 LocalMachine\$store,跳过。"; continue }
    if ($WhatIfOnly) { Write-Output "  [WhatIf] 将导入 LocalMachine\$store"; continue }
    $storeObj = New-Object System.Security.Cryptography.X509Certificates.X509Store($store, 'LocalMachine')
    $storeObj.Open('ReadWrite')
    try { $storeObj.Add($src) } finally { $storeObj.Close() }
    # 导入后回读实证:存储写入失败不能靠静默通过,逐项核对字节一致才算落地。
    $check = Get-Item "Cert:\LocalMachine\$store\$Thumbprint" -ErrorAction SilentlyContinue
    if (-not $check) { throw "导入后回读失败: LocalMachine\$store 中找不到 $Thumbprint —— 信任未生效,如实上报。" }
    $checkSha = [System.BitConverter]::ToString([System.Security.Cryptography.SHA256]::Create().ComputeHash($check.RawData)).Replace('-','').ToLower()
    if ($checkSha -ne $sha256) { throw "导入后字节不一致: LocalMachine\$store 中的证书与源证书 SHA-256 不符——拒绝信任。" }
    Write-Output "  已导入并回读核实 LocalMachine\$store"
  }
}

# 1.3.6.1.5.5.7.3.3 = 代码签名 EKU OID
Import-PinnedCert -Thumbprint $CodeSignThumbprint -Stores @('Root','TrustedPublisher') -Label 'codesign' -NeedEku '1.3.6.1.5.5.7.3.3'
if ($TlsThumbprint) {
  Import-PinnedCert -Thumbprint $TlsThumbprint -Stores @('Root') -Label 'tls'
}

if ($VerifyExe -and -not $WhatIfOnly) {
  if (-not (Test-Path -LiteralPath $VerifyExe)) { throw "VerifyExe 不存在: $VerifyExe" }
  $signtool = "C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\signtool.exe"
  if (-not (Test-Path -LiteralPath $signtool)) { throw "signtool 不存在: $signtool" }
  & $signtool verify /pa $VerifyExe | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "signtool verify /pa 失败($LASTEXITCODE)——信任导入未生效或签名不符,如实上报,不绕过。" }
  Write-Output "signtool verify /pa 通过: $VerifyExe —— 信任链端到端成立。"
}
Write-Output "完成。撤销方法:Remove-Item Cert:\LocalMachine\Root\$CodeSignThumbprint 及 TrustedPublisher 同指纹项。"
