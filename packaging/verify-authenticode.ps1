# verify-authenticode.ps1 — emit one file's Authenticode signer/status as stable parse lines.
# Build-chain helper: fetch_webview2_bootstrapper.py consumes 'signer:'/'status:' lines;
# powershell -File avoids the outer-shell variable expansion that corrupts -Command strings.
param(
  [Parameter(Mandatory=$true)][string]$Path
)
$ErrorActionPreference = "Stop"
$sig = Get-AuthenticodeSignature -LiteralPath $Path
if ($null -eq $sig.SignerCertificate) {
  Write-Output "signer: none"
} else {
  Write-Output ("signer: " + $sig.SignerCertificate.Subject)
}
Write-Output ("status: " + $sig.Status)
