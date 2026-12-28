param(
    [string]$Version = "1.0.3",
    [string]$RepoRoot = (Split-Path $PSScriptRoot -Parent),
    [string]$DistRoot = ""
)

$ErrorActionPreference = "Stop"
if ([string]::IsNullOrWhiteSpace($DistRoot)) {
    $DistRoot = Join-Path $RepoRoot "dist"
}
$exe = Join-Path $RepoRoot "target\x86_64-pc-windows-msvc\release\hyperdrop.exe"
if (-not (Test-Path $exe)) {
    $exe = Join-Path $RepoRoot "target\release\hyperdrop.exe"
}
if (-not (Test-Path $exe)) { throw "Release binary missing: $exe" }

$pkgName = "HyperDrop-v$Version-win64"
$pkgDir = Join-Path $DistRoot $pkgName
$zipPath = Join-Path $DistRoot "$pkgName.zip"
$sumPath = Join-Path $DistRoot "SHA256SUMS.txt"

if (Test-Path $pkgDir) { Remove-Item $pkgDir -Recurse -Force }
if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
New-Item -ItemType Directory -Force -Path "$pkgDir\scripts" | Out-Null

Copy-Item $exe "$pkgDir\hyperdrop.exe" -Force
Copy-Item (Join-Path $RepoRoot "LICENSE") "$pkgDir\LICENSE" -Force
Copy-Item (Join-Path $RepoRoot "THIRD_PARTY_NOTICES.md") "$pkgDir\THIRD_PARTY_NOTICES.md" -Force
Copy-Item (Join-Path $RepoRoot "CHANGELOG.md") "$pkgDir\CHANGELOG.md" -Force
Copy-Item (Join-Path $RepoRoot "README.md") "$pkgDir\README.md" -Force
Copy-Item (Join-Path $RepoRoot "scripts\bench-memory.ps1") "$pkgDir\scripts\bench-memory.ps1" -Force

@'
@echo off
chcp 65001 >nul
start "" "%~dp0hyperdrop.exe"
'@ | Set-Content -Path "$pkgDir\启动 HyperDrop.bat" -Encoding UTF8

@'
@echo off
chcp 65001 >nul
start "" "%~dp0hyperdrop.exe" --daemon
'@ | Set-Content -Path "$pkgDir\启动纯后台服务.bat" -Encoding UTF8

@'
@echo off
chcp 65001 >nul
start "" "%~dp0hyperdrop.exe" --send-ui %*
'@ | Set-Content -Path "$pkgDir\发送文件.bat" -Encoding UTF8

@'
@echo off
chcp 65001 >nul
echo 正在停止 HyperDrop（澎湃快传）并移除开机自启与右键菜单项...
taskkill /IM hyperdrop.exe /F >nul 2>&1
reg delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v HyperDrop /f >nul 2>&1
reg delete "HKCU\Software\Classes\*\shell\HyperDropSend" /f >nul 2>&1
reg delete "HKCU\Software\Classes\Directory\shell\HyperDropSend" /f >nul 2>&1
if exist "%APPDATA%\Microsoft\Windows\SendTo\HyperDrop 发送.lnk" del /f /q "%APPDATA%\Microsoft\Windows\SendTo\HyperDrop 发送.lnk" >nul 2>&1
echo 已停止进程并移除开机自启、右键菜单与「发送到」入口。
echo 如需清理本地账号凭证、配置与日志，请手动删除：
echo   %LOCALAPPDATA%\zeroye\hyperdrop
echo   %APPDATA%\zeroye\hyperdrop
echo 如曾使用应用内「一键放行防火墙」，可在 Windows 高级安全防火墙中移除 HyperDrop-Inbound-TCP / UDP 规则。
pause
'@ | Set-Content -Path "$pkgDir\一键卸载还原.bat" -Encoding UTF8

Compress-Archive -Path "$pkgDir\*" -DestinationPath $zipPath -Force

$exeHash = (Get-FileHash -Algorithm SHA256 $exe).Hash.ToLowerInvariant()
$zipHash = (Get-FileHash -Algorithm SHA256 $zipPath).Hash.ToLowerInvariant()
@"
$zipHash  $pkgName.zip
$exeHash  hyperdrop.exe
"@ | Set-Content -Path $sumPath -Encoding ASCII

Get-Item $zipPath, $sumPath | Select-Object Name, Length
Get-Content $sumPath
