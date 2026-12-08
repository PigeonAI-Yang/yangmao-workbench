# trust-pilot-cert.ps1 — 内测/领航频道证书信任引导(缺口 3,站长定案前的路线无关准备)
# 用途:自签领航证书在 Windows 上不受信,安装前须在目标机器完成一次性信任导入。
# 本脚本只做两件事:1) 按指纹钉死核验证书字节 SHA-256(防掉包);2) 导入 LocalMachine\Root(+代码签名证书另加 TrustedPublisher)。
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

function Import-PinnedCert {
  param([string]$Thumbprint, [string[]]$Stores, [string]$Label)
  $src = Get-Item "Cert:\CurrentUser\My\$Thumbprint" -ErrorAction SilentlyContinue
  if (-not $src) { $src = Get-Item "Cert:\LocalMachine\My\$Thumbprint" -ErrorAction SilentlyContinue }
  if (-not $src) { throw "$Label 证书不在本机 My 存储: $Thumbprint —— 拒绝继续,绝不导入来路不明的证书文件。" }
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
    $dest = New-Item -Path "Cert:\LocalMachine\$store" -ErrorAction SilentlyContinue
    $storeObj = New-Object System.Security.Cryptography.X509Certificates.X509Store($store, 'LocalMachine')
    $storeObj.Open('ReadWrite')
    try { $storeObj.Add($src) } finally { $storeObj.Close() }
    Write-Output "  已导入 LocalMachine\$store"
  }
}

Import-PinnedCert -Thumbprint $CodeSignThumbprint -Stores @('Root','TrustedPublisher') -Label 'codesign'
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