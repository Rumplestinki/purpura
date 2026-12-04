# Instala Purpura para el usuario actual (sin permisos de administrador).
#   powershell -ExecutionPolicy Bypass -File .\instalar.ps1 [-Escritorio] [-Abrir] [-Desinstalar]
# Desde el zip de la versión publicada basta con abrir «Instalar.cmd».
param(
    [switch]$Escritorio,
    [switch]$Abrir,
    [switch]$Desinstalar
)
$ErrorActionPreference = 'Stop'
$destDir = Join-Path $env:LOCALAPPDATA 'Programs\Purpura'
$exe = Join-Path $destDir 'Purpura.exe'
$menu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Purpura.lnk'
$desk = Join-Path ([Environment]::GetFolderPath('Desktop')) 'Purpura.lnk'

if ($Desinstalar) {
    Get-Process purpura -ErrorAction SilentlyContinue | Stop-Process -Force
    foreach ($p in @($menu, $desk)) { if (Test-Path $p) { Remove-Item $p -Force } }
    if (Test-Path $destDir) { Remove-Item $destDir -Recurse -Force }
    Write-Host 'Purpura desinstalado. Tus ajustes siguen en %APPDATA%\Purpura (bórralo si no los quieres).'
    exit 0
}

# En el zip descargado el exe va junto a este script; en el código fuente, en target\release.
$src = Join-Path $PSScriptRoot 'Purpura.exe'
if (-not (Test-Path $src)) { $src = Join-Path $PSScriptRoot 'target\release\purpura.exe' }
if (-not (Test-Path $src)) {
    Write-Host 'Compilando la versión optimizada (cargo build --release)...'
    Push-Location $PSScriptRoot
    try { cargo build --release } finally { Pop-Location }
}
New-Item -ItemType Directory -Force $destDir | Out-Null
Get-Process purpura -ErrorAction SilentlyContinue | Stop-Process -Force
Copy-Item $src $exe -Force
# Descargado de internet: sin esto Windows avisa («Windows protegió su PC») al abrirlo.
Unblock-File $exe -ErrorAction SilentlyContinue

$shell = New-Object -ComObject WScript.Shell
$targets = @($menu)
if ($Escritorio) { $targets += $desk }
foreach ($lnkPath in $targets) {
    $lnk = $shell.CreateShortcut($lnkPath)
    $lnk.TargetPath = $exe
    $lnk.WorkingDirectory = $destDir
    $lnk.Description = 'Purpura: directos de Twitch con poco consumo'
    $lnk.Save()
}

# Dependencias de ejecución (paquetes de winget).
function Get-Missing {
    $m = @()
    if (-not (Get-Command streamlink -ErrorAction SilentlyContinue) -and
        -not (Test-Path (Join-Path $env:LOCALAPPDATA 'Programs\Streamlink\bin\streamlink.exe'))) {
        $m += 'Streamlink.Streamlink'
    }
    if (-not (Get-Command mpv -ErrorAction SilentlyContinue) -and
        -not (Test-Path (Join-Path $env:ProgramFiles 'MPV Player\mpv.exe'))) {
        $m += 'shinchiro.mpv'
    }
    return $m
}

Write-Host "Purpura instalado en $exe"
Write-Host 'Ábrelo desde el menú Inicio (busca "Purpura").'
$missing = @(Get-Missing)
if ($missing.Count -gt 0) {
    Write-Host "Purpura necesita: $($missing -join ', ')" -ForegroundColor Yellow
    $winget = Get-Command winget -ErrorAction SilentlyContinue
    $answer = 'n'
    if ($winget -and [Environment]::UserInteractive) {
        $answer = Read-Host '¿Instalarlas ahora con winget? (S/n)'
    }
    if ($winget -and $answer -notmatch '^[nN]') {
        foreach ($id in $missing) {
            winget install --id $id --exact --accept-package-agreements --accept-source-agreements
        }
        $missing = @(Get-Missing)
    }
    if ($missing.Count -gt 0) {
        Write-Host 'Instálalas con:' -ForegroundColor Yellow
        $missing | ForEach-Object { Write-Host "  winget install $_" -ForegroundColor Yellow }
    }
}
if ($Abrir -and $missing.Count -eq 0) {
    Start-Process $exe
}
