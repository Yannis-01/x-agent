param([ValidateSet("Accept", "Cancel")] [string]$Elevation)

$ErrorActionPreference = "Stop"
$temporary = Join-Path ([IO.Path]::GetTempPath()) ("codeagent-authenticode-" + [Guid]::NewGuid().ToString("N"))
$cert = $null
New-Item -ItemType Directory $temporary | Out-Null
try {
    $binary = Join-Path $temporary "fixture.exe"
    $source = Join-Path (Split-Path -Parent $PSScriptRoot) "fixtures/windows_installer/fixture.rs"
    rustc +stable --edition=2024 $source -o $binary
    if ($LASTEXITCODE -ne 0) { throw "could not compile the Windows installer fixture" }

    $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject "CN=CodeAgent isolated Windows test" -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddHours(4)
    $certificateFile = Join-Path $temporary "fixture.cer"
    Export-Certificate -Cert $cert -FilePath $certificateFile | Out-Null
    Import-Certificate -FilePath $certificateFile -CertStoreLocation Cert:\CurrentUser\Root | Out-Null
    $signed = Set-AuthenticodeSignature -FilePath $binary -Certificate $cert -HashAlgorithm SHA256
    if ($signed.Status -ne "Valid") { throw "invalid fixture signature $($signed.StatusMessage)" }
    $env:CODEAGENT_TEST_AUTHENTICODE_INSTALLER = $binary

    if ($Elevation) {
        $elevated = Join-Path $temporary "fixture-elevated.exe"
        rustc +stable --edition=2024 $source -o $elevated -C 'link-arg=/MANIFEST:EMBED' -C "link-arg=/MANIFESTUAC:level='requireAdministrator'"
        if ($LASTEXITCODE -ne 0) { throw "could not compile the UAC fixture" }
        $signed = Set-AuthenticodeSignature -FilePath $elevated -Certificate $cert -HashAlgorithm SHA256
        if ($signed.Status -ne "Valid") { throw "invalid UAC fixture signature $($signed.StatusMessage)" }
        $env:CODEAGENT_TEST_ELEVATED_INSTALLER = $elevated
        $env:CODEAGENT_TEST_WINDOWS_CONSENT = $Elevation
        Write-Host "Respond to the CodeAgent isolated Windows test UAC prompt with $Elevation."
        cargo +stable test --locked -p codeagent-plugin-updates-and-operations --test release_install windows_installer::windows_installer_requires_user_consent -- --ignored --exact
        if ($LASTEXITCODE -ne 0) { throw "interactive Windows installer test failed" }
        return
    }

    cargo +stable test --locked -p codeagent-plugin-updates-and-operations --test release_install windows_installer:: -- --include-ignored --skip windows_installer::windows_installer_requires_user_consent
    if ($LASTEXITCODE -ne 0) { throw "Windows installer compatibility tests failed" }
    cargo +stable test --locked -p codeagent-core --test integration http_updates::online::failed_windows_corefull_prepare_uses_the_signed_catalog_installer -- --ignored --exact
    if ($LASTEXITCODE -ne 0) { throw "Windows installer catalog fallback test failed" }
}
finally {
    Remove-Item Env:\CODEAGENT_TEST_AUTHENTICODE_INSTALLER -ErrorAction SilentlyContinue
    Remove-Item Env:\CODEAGENT_TEST_ELEVATED_INSTALLER -ErrorAction SilentlyContinue
    Remove-Item Env:\CODEAGENT_TEST_WINDOWS_CONSENT -ErrorAction SilentlyContinue
    if ($null -ne $cert) {
        Remove-Item "Cert:\CurrentUser\My\$($cert.Thumbprint)" -DeleteKey -ErrorAction SilentlyContinue
        Remove-Item "Cert:\CurrentUser\Root\$($cert.Thumbprint)" -ErrorAction SilentlyContinue
    }
    Remove-Item $temporary -Recurse -Force
}
