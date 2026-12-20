param([Parameter(Mandatory)][string]$File)
$ErrorActionPreference = 'Stop'
$signature = Get-AuthenticodeSignature -LiteralPath $File
if ($signature.Status -ne 'Valid' -or $signature.SignatureType -ne 'Authenticode') {
    throw "Windows did not validate the signature for $File ($($signature.StatusMessage))"
}
if (!$signature.TimeStamperCertificate) {
    throw "Missing signing timestamp for $File"
}
Write-Output "Verified $File ($($signature.SignerCertificate.Subject))"
