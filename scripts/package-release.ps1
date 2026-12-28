param(
    [string]$Version = "1.1.1",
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
taskkill /IM hyperdrop-mirror.exe /F >nul 2>&1
reg delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v HyperDrop /f >nul 2>&1
reg delete "HKCU\Software\Classes\*\shell\HyperDropSend" /f >nul 2>&1
reg delete "HKCU\Software\Classes\Directory\shell\HyperDropSend" /f >nul 2>&1
if exist "%APPDATA%\Microsoft\Windows\SendTo\HyperDrop 发送.lnk" del /f /q "%APPDATA%\Microsoft\Windows\SendTo\HyperDrop 发送.lnk" >nul 2>&1
echo 已停止进程并移除开机自启、右键菜单与「发送到」入口。
echo 如需清理本地账号凭证、配置、插件与日志，请手动删除：
echo   %LOCALAPPDATA%\zeroye\hyperdrop
echo   %APPDATA%\zeroye\hyperdrop
echo 如曾使用应用内「一键放行防火墙」，可在 Windows 高级安全防火墙中移除 HyperDrop-Inbound-TCP / UDP 规则。
pause
'@ | Set-Content -Path "$pkgDir\一键卸载还原.bat" -Encoding UTF8

Compress-Archive -Path "$pkgDir\*" -DestinationPath $zipPath -Force

$exeHash = (Get-FileHash -Algorithm SHA256 $exe).Hash.ToLowerInvariant()
$zipHash = (Get-FileHash -Algorithm SHA256 $zipPath).Hash.ToLowerInvariant()
$sumLines = @(
    "$zipHash  $pkgName.zip",
    "$exeHash  hyperdrop.exe"
)

# Optional modular plugin package: hyperdrop-mirror (kept separate from the slim core zip)
$mirrorExe = Join-Path $RepoRoot "target\x86_64-pc-windows-msvc\release\hyperdrop-mirror.exe"
if (-not (Test-Path $mirrorExe)) {
    $mirrorExe = Join-Path $RepoRoot "target\release\hyperdrop-mirror.exe"
}
if (Test-Path $mirrorExe) {
    $mirrorPkgName = "HyperDrop-v$Version-plugin-mirror-win64"
    $mirrorDir = Join-Path $DistRoot $mirrorPkgName
    $mirrorZip = Join-Path $DistRoot "$mirrorPkgName.zip"
    if (Test-Path $mirrorDir) { Remove-Item $mirrorDir -Recurse -Force }
    if (Test-Path $mirrorZip) { Remove-Item $mirrorZip -Force }
    New-Item -ItemType Directory -Force -Path $mirrorDir | Out-Null

    Copy-Item $mirrorExe "$mirrorDir\hyperdrop-mirror.exe" -Force
    Copy-Item (Join-Path $RepoRoot "LICENSE") "$mirrorDir\LICENSE" -Force
    Copy-Item (Join-Path $RepoRoot "THIRD_PARTY_NOTICES.md") "$mirrorDir\THIRD_PARTY_NOTICES.md" -Force

    $pluginManifest = [ordered]@{
        id = "mirror"
        name = "妙享桌面 · 手机投屏"
        version = $Version
        description = "独立进程运行的低延迟 H.264 小米妙享桌面与独立应用投屏插件，支持键鼠反控与文本输入。"
        entry_exe = "hyperdrop-mirror.exe"
        min_host_version = "1.1.0"
        capabilities = @("手机全屏镜像", "应用独立小窗", "键鼠反控输入", "进程崩溃隔离")
        asset_name = "$mirrorPkgName.zip"
        size_bytes = 0
        sha256 = ""
        installed_at_secs = 0
    }
    ($pluginManifest | ConvertTo-Json -Depth 4) | Set-Content -Path "$mirrorDir\plugin.json" -Encoding UTF8

    Compress-Archive -Path "$mirrorDir\*" -DestinationPath $mirrorZip -Force
    $mirrorZipHash = (Get-FileHash -Algorithm SHA256 $mirrorZip).Hash.ToLowerInvariant()
    $mirrorZipSize = (Get-Item $mirrorZip).Length
    $sumLines += "$mirrorZipHash  $mirrorPkgName.zip"

    $catalogManifest = [ordered]@{
        release_tag = "plugins-v1"
        plugins = @(
            [ordered]@{
                id = "mirror"
                name = "妙享桌面 · 手机投屏"
                version = $Version
                summary = "低延迟 H.264 手机桌面与独立应用投屏，支持键鼠反控与文本输入"
                description = "以独立进程运行，通过主程序本地挑战-响应认证 IPC 复用已建立的小米互联会话。内置纯 Rust WFD RTSP/RTP、MPEG-2 TS 解复用与 OpenH264 实时解码，支持手机主屏镜像、最近应用独立小窗、键鼠反控与音量调节。"
                entry_exe = "hyperdrop-mirror.exe"
                min_host_version = "1.1.0"
                asset_name = "$mirrorPkgName.zip"
                size_bytes = $mirrorZipSize
                sha256 = $mirrorZipHash
                capabilities = @("手机全屏镜像", "应用独立小窗", "键鼠反控输入", "进程崩溃隔离")
                available = $true
            },
            [ordered]@{
                id = "camera"
                name = "跨设备无线相机"
                version = "规划中"
                summary = "将小米手机/平板摄像头作为电脑虚拟摄像头，用于视频会议与直播（二期规划）"
                description = "计划于第二期推出的独立扩展插件：复用主程序设备连接与账号鉴权，将手机摄像头低延迟串流至电脑虚拟摄像头，按需下载安装，不增加主程序体积与常驻内存。"
                entry_exe = "hyperdrop-camera.exe"
                min_host_version = "1.1.0"
                asset_name = "HyperDrop-plugin-camera-win64.zip"
                size_bytes = 0
                sha256 = ""
                capabilities = @("手机高清镜头", "虚拟摄像头", "独立进程隔离", "二期规划")
                available = $false
            }
        )
    }
    $catalogPath = Join-Path $DistRoot "plugins-manifest.json"
    ($catalogManifest | ConvertTo-Json -Depth 6) | Set-Content -Path $catalogPath -Encoding UTF8
    Get-Item $mirrorZip, $catalogPath | Select-Object Name, Length
}

($sumLines -join "`r`n") | Set-Content -Path $sumPath -Encoding ASCII

Get-Item $zipPath, $sumPath | Select-Object Name, Length
Get-Content $sumPath
