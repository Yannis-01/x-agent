$ErrorActionPreference = "Stop"

$uiRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
Push-Location $uiRoot
try {
    $dist = Join-Path $uiRoot "dist"
    if (Test-Path $dist) {
        Remove-Item -Recurse -Force $dist
    }
    New-Item -ItemType Directory -Force -Path (Join-Path $dist "styles") | Out-Null
    New-Item -ItemType Directory -Force -Path (Join-Path $dist "assets") | Out-Null

    $hasTailwind = Test-Path "node_modules\tailwindcss"
    $npxCmd = Get-Command npx -ErrorAction SilentlyContinue
    if ($hasTailwind -and $npxCmd) {
        Write-Host "Compiling Tailwind CSS..."
        npx tailwindcss -i "src\input.css" -o "dist\styles\app.css" --minify
        if ($LASTEXITCODE -ne 0) { throw "tailwindcss build failed" }
    } elseif (Test-Path "src\styles\app.css") {
        Write-Host "Using checked-in precompiled CSS fallback (ui/src/styles/app.css)"
        Copy-Item "src\styles\app.css" (Join-Path $dist "styles\app.css") -Force
    } else {
        throw "Neither Tailwind CSS (`ui\node_modules\tailwindcss` + `npx`) nor precompiled `src\styles\app.css` is available."
    }

    Copy-Item "src\index.html" (Join-Path $dist "index.html") -Force
    Copy-Item "src\bridge.js" (Join-Path $dist "bridge.js") -Force
    Copy-Item "src\i18n.js" (Join-Path $dist "i18n.js") -Force
    Copy-Item "src\app.js" (Join-Path $dist "app.js") -Force
    Copy-Item "src\assets\*" (Join-Path $dist "assets") -Force

    # Verify zero external CDN URLs exist in built frontend (ignore Tailwind's MIT license comment)
    $extHits = Select-String -Path (Get-ChildItem $dist -Recurse -Include *.html, *.js, *.css) -Pattern "https?://" |
        Where-Object { $_.Line -notmatch "tailwindcss\.com" }
    if ($extHits) {
        $extHits | ForEach-Object { Write-Warning "External URL found: $($_.Path):$($_.LineNumber): $($_.Line)" }
        throw "Offline frontend check failed: external HTTP(S) URLs found in ui/dist"
    }

    $inlineHandlers = Select-String -Path (Get-ChildItem $dist -Recurse -Include *.html, *.js) -Pattern "\b(onclick|onchange)="
    if ($inlineHandlers) {
        $inlineHandlers | ForEach-Object { Write-Warning "Inline handler found: $($_.Path):$($_.LineNumber): $($_.Line)" }
        throw "CSP check failed: inline onclick/onchange handlers found in ui/dist"
    }
    Write-Host "Built offline UI into $dist (0 external URLs, 0 inline handlers)."
} finally {
    Pop-Location
}
