@echo off
chcp 65001 >nul
title Neptune Tray Kurulumu
if not exist "%~dp0install.ps1" goto not_extracted
if not exist "%~dp0neptune-tray.exe" goto not_extracted

echo Neptune Tray kuruluyor, birkaç saniye sürer...
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1"
if errorlevel 1 goto failed

echo.
echo Kuruldu. Gösterge görev çubuğunda, saatin solunda görünecek.
echo Bu pencereyi ve indirdiğin dosyaları kapatıp silebilirsin.
pause
exit /b 0

:not_extracted
echo Önce zip dosyasını bir klasöre çıkar, sonra o klasördeki Kur.cmd dosyasına çift tıkla.
pause
exit /b 1

:failed
echo.
echo Kurulum tamamlanamadı. Yukarıdaki hatanın ekran görüntüsünü al.
pause
exit /b 1
