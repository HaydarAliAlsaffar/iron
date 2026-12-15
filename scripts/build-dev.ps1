# Windows build and install.
#   scripts\build-dev.ps1          builds "Iron Dev" (identifier app.iron.dev), the test copy, with its
#                                  own data folder (%APPDATA%\app.iron.dev) and WebView2 profile.
#   scripts\build-dev.ps1 -Daily   builds daily "Iron" (identifier app.iron.browser).
# Each installs to %LOCALAPPDATA%\Programs\<name>, with a Start menu shortcut. A running copy is never
# quit: the new build is staged as <name>.new.exe and swapped in by the next run after it was closed.
param([switch]$Daily)
$ErrorActionPreference = 'Stop'
$name = if ($Daily) { 'Iron' } else { 'Iron Dev' }
Set-Location (Join-Path $PSScriptRoot '..\app')
# Some machines set NODE_ENV=production, which makes npm skip vite and the Tauri CLI.
$env:NODE_ENV = ''
npm ci --include=dev --no-audit --no-fund
if ($LASTEXITCODE) { throw 'npm ci failed' }
if ($Daily) {
  npm run tauri build -- --no-bundle
} else {
  $cfg = Join-Path $env:TEMP 'iron-dev-config.json'
  '{"identifier":"app.iron.dev","productName":"Iron Dev"}' | Set-Content -Encoding ascii $cfg
  npm run tauri build -- --no-bundle --config $cfg
}
if ($LASTEXITCODE) { throw 'build failed' }
$exe = Get-ChildItem 'src-tauri\target\release' -Filter '*.exe' | Sort-Object LastWriteTime -Descending | Select-Object -First 1
$dest = Join-Path $env:LOCALAPPDATA "Programs\$name"
New-Item -ItemType Directory -Force $dest | Out-Null
$target = Join-Path $dest "$name.exe"
$staged = Join-Path $dest "$name.new.exe"
# Running means this copy's own exe, by path, so Iron and Iron Dev never block each other.
$running = Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $target }
if ($running) {
  Copy-Item $exe.FullName $staged -Force
  Write-Host "$name is open. Staged the new build; run this again after you close $name."
} else {
  if (Test-Path $staged) { Remove-Item $staged -Force }
  Copy-Item $exe.FullName $target -Force
  Write-Host "Installed $target"
}
$lnk = Join-Path ([Environment]::GetFolderPath('Programs')) "$name.lnk"
$sh = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk)
$sh.TargetPath = $target
$sh.WorkingDirectory = $dest
$sh.Save()
