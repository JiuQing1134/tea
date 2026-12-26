#requires -Version 5.1
<#
.SYNOPSIS
  Authenticode-sign the Tessera NSIS installer and verify the signature.

.DESCRIPTION
  Three ways to supply the signing certificate:
    1. -PfxPath <file> -PfxPassword <pwd>   production: a purchased code-signing
       certificate exported as PFX (prefer passing the password through the
       TESSERA_PFX_PASSWORD environment variable instead of the command line).
    2. -Thumbprint <sha1>                   a certificate already imported into
       Cert:\CurrentUser\My.
    3. -SelfSigned                          creates an ephemeral self-signed
       code-signing certificate, signs, verifies, then removes the certificate.
       ONLY for verifying the signing pipeline on a dev machine: Windows shows
       "Unknown publisher" until the certificate chains to a trusted root, so
       the artifact must not be published as a trusted build.

  Signing requires Set-AuthenticodeSignature (built into Windows PowerShell).
  Timestamping uses the RFC 3161 server below (override with -TimestampServer);
  pass -NoTimestamp to skip it (e.g. offline).

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\sign-installer.ps1 -SelfSigned
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\sign-installer.ps1 `
      -PfxPath C:\keys\tessera-codesign.pfx -PfxPassword $env:TESSERA_PFX_PASSWORD
#>
param(
    [string]$FilePath = "",
    [string]$PfxPath = "",
    [string]$PfxPassword = $env:TESSERA_PFX_PASSWORD,
    [string]$Thumbprint = "",
    [switch]$SelfSigned,
    [string]$TimestampServer = "http://timestamp.digicert.com",
    [switch]$NoTimestamp
)

$ErrorActionPreference = "Stop"

function Resolve-InstallerPath([string]$p) {
    if ($p) {
        if (-not (Test-Path -LiteralPath $p)) { throw "File not found: $p" }
        return (Resolve-Path -LiteralPath $p).Path
    }
    $root = Split-Path -Parent $PSScriptRoot
    $rel = Join-Path $root "apps\desktop\release"
    $f = Get-ChildItem -LiteralPath $rel -Filter "Tessera_*_x64-setup.exe" -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $f) { throw "No installer found under $rel. Run apps/desktop/scripts/package-installer.sh first." }
    return $f.FullName
}

function Verify-Signature([string]$path, [bool]$allowUntrusted) {
    $sig = Get-AuthenticodeSignature -LiteralPath $path
    $hasCert = ($null -ne $sig.SignerCertificate)
    Write-Host ("Signature status : {0}" -f $sig.Status)
    Write-Host ("Status message   : {0}" -f $sig.StatusMessage)
    if ($hasCert) {
        Write-Host ("Signer subject   : {0}" -f $sig.SignerCertificate.Subject)
        Write-Host ("Signer thumbprint: {0}" -f $sig.SignerCertificate.Thumbprint)
        Write-Host ("Signature type   : {0}  hash: {1}" -f $sig.SignatureType, $sig.HashAlgorithm)
    }
    if (-not $hasCert -or $sig.Status -eq "NotSigned") {
        Write-Error "Installer is NOT signed."
        exit 1
    }
    if ($sig.Status -eq "Valid") {
        Write-Host "OK: signature is valid and chains to a trusted root."
        return
    }
    if ($allowUntrusted) {
        Write-Host "OK (self-signed test): signature present; trust chain expected to be untrusted."
        return
    }
    Write-Error ("Signature present but not trusted ({0}). Install the certificate into the trusted root store or use a publicly trusted certificate." -f $sig.Status)
    exit 1
}

$target = Resolve-InstallerPath $FilePath
Write-Host "Target: $target"
Write-Host ("SHA256 (before): {0}" -f (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash)

$modes = @($SelfSigned.IsPresent, [bool]$PfxPath, [bool]$Thumbprint) | Where-Object { $_ }
if ($modes.Count -ne 1) {
    throw "Specify exactly one of: -SelfSigned, -PfxPath, -Thumbprint."
}

$cert = $null
$ephemeral = $null
$certMgr = $null
try {
    if ($SelfSigned) {
        Write-Host "Creating ephemeral self-signed code-signing certificate..."
        $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject "CN=Tessera Dev Self-Signed (do not publish)" `
            -KeyAlgorithm RSA -KeyLength 3072 -HashAlgorithm SHA256 -CertStoreLocation "Cert:\CurrentUser\My" `
            -NotAfter (Get-Date).AddDays(2)
        $ephemeral = $cert
    } elseif ($Thumbprint) {
        $store = "Cert:\CurrentUser\My\$($Thumbprint -replace '\s','')"
        $cert = Get-Item -LiteralPath $store -ErrorAction Stop
        if (-not $cert.HasPrivateKey) { throw "Certificate $Thumbprint has no private key in CurrentUser\My." }
    } else {
        if (-not (Test-Path -LiteralPath $PfxPath)) { throw "PFX not found: $PfxPath" }
        if (-not $PfxPassword) { throw "PFX password missing: pass -PfxPassword or set TESSERA_PFX_PASSWORD." }
        $sec = ConvertTo-SecureString -String $PfxPassword -AsPlainText -Force
        $imported = Import-PfxCertificate -FilePath $PfxPath -CertStoreLocation "Cert:\CurrentUser\My" -Password $sec -Exportable:$false
        # ImportPfxCertificate returns a certificate in the store; keep a handle so we can remove it after signing.
        $cert = Get-Item -LiteralPath ("Cert:\CurrentUser\My\" + $imported.Thumbprint)
        $certMgr = $cert
    }

    $signParams = @{
        FilePath      = $target
        Certificate   = $cert
        HashAlgorithm = "SHA256"
    }
    if (-not $NoTimestamp) {
        $signParams.TimestampServer = $TimestampServer
    }
    Write-Host "Signing..."
    $result = Set-AuthenticodeSignature @signParams
    if ($result.Status -ne "Valid" -and $result.Status -ne "UnknownError") {
        throw ("Signing failed: {0} - {1}" -f $result.Status, $result.StatusMessage)
    }
    Write-Host ("SHA256 (after) : {0}" -f (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash)
    Verify-Signature $target ([bool]$SelfSigned)
    if ($SelfSigned) {
        Write-Host ""
        Write-Host "NOTE: self-signed signature verified the pipeline only. Before publishing, sign with a" `
            "trusted code-signing certificate (-PfxPath / -Thumbprint) so Windows SmartScreen reports a publisher."
    }
} finally {
    if ($ephemeral) {
        Remove-Item -LiteralPath ("Cert:\CurrentUser\My\" + $ephemeral.Thumbprint) -ErrorAction SilentlyContinue
        Write-Host "Removed ephemeral self-signed certificate."
    }
    if ($certMgr) {
        Remove-Item -LiteralPath ("Cert:\CurrentUser\My\" + $certMgr.Thumbprint) -ErrorAction SilentlyContinue
    }
}
