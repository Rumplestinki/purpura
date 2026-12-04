@echo off
rem Instala Purpura para tu usuario y lo abre (sin permisos de administrador).
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0instalar.ps1" -Escritorio -Abrir
echo.
pause
