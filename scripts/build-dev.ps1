# Windows: builds "Iron Dev" (identifier app.iron.dev) and installs it to
# %LOCALAPPDATA%\Programs\Iron Dev, with a Start menu shortcut. Its own identifier gives it its own
# data folder (%APPDATA%\app.iron.dev) and WebView2 profile, so testing never touches daily Iron.
# Usage (PowerShell): scripts\build-dev.ps1
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..\app')
# Some machines set NODE_ENV=production, which makes npm skip vite and the Tauri CLI.
$env:NODE_ENV = ''
npm ci --include=dev --no-audit --no-fund
if ($LASTEXITCODE) { throw 'npm ci failed' }
$cfg = Join-Path $env:TEMP 'iron-dev-config.json'
'{"identifier":"app.iron.dev","productName":"Iron Dev"}' | Set-Content -Encoding ascii $cfg
npm run tauri build -- --no-bundle --config $cfg
if ($LASTEXITCODE) { throw 'build failed' }
$exe = Get-ChildItem 'src-tauri\target\release' -Filter '*.exe' | Sort-Object LastWriteTime -Descending | Select-Object -First 1
$dest = Join-Path $env:LOCALAPPDATA 'Programs\Iron Dev'
New-Item -ItemType Directory -Force $dest | Out-Null
$running = Get-Process -Name 'Iron Dev' -ErrorAction SilentlyContinue
if ($running) {
  # Never quit a running Iron: stage the new build; it is swapped in at the next start of this script
  # after Iron Dev was closed.
  Copy-Item $exe.FullName (Join-Path $dest 'Iron Dev.new.exe') -Force
  Write-Host "Iron Dev is open. Staged the new build; run this again after you close Iron Dev."
} else {
  $staged = Join-Path $dest 'Iron Dev.new.exe'
  if (Test-Path $staged) { Remove-Item $staged -Force }
  Copy-Item $exe.FullName (Join-Path $dest 'Iron Dev.exe') -Force
  Write-Host "Installed $dest\Iron Dev.exe"
}
$lnk = Join-Path ([Environment]::GetFolderPath('Programs')) 'Iron Dev.lnk'
$sh = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk)
$sh.TargetPath = Join-Path $dest 'Iron Dev.exe'
$sh.WorkingDirectory = $dest
$sh.Save()
