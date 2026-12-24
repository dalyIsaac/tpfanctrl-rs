<#
.SYNOPSIS
Signs tpfan_ec.sys with a throwaway certificate, for use with Windows' test-signing mode.

.DESCRIPTION
In test-signing mode Windows loads drivers signed by anyone, but not unsigned ones. The certificate
is created for this one signature, is not added to any trusted store, and its private key is deleted
right away.

This script does not change any system setting. See "Installing the driver" in the README.
#>
param(
    [string]$Driver = (Join-Path $PSScriptRoot 'tpfan_ec.sys')
)
$ErrorActionPreference = 'Stop'

$cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=tpfanctrl test signing' `
    -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddYears(10)
try {
    $result = Set-AuthenticodeSignature -FilePath $Driver -Certificate $cert -HashAlgorithm SHA256
    # The status is not "Valid", as nobody trusts the certificate. What counts is that it is there.
    if ($result.SignerCertificate.Thumbprint -ne $cert.Thumbprint) {
        throw "Signing failed: $($result.StatusMessage)"
    }
}
finally {
    Remove-Item "Cert:\CurrentUser\My\$($cert.Thumbprint)" -DeleteKey
}
Write-Host "Signed $Driver"
