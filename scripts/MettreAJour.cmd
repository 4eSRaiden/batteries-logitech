@echo off
setlocal
if not exist "%~dp0BatteriesLogitech.exe" (
  echo Place MettreAJour.cmd a cote de la copie livree de BatteriesLogitech.exe.
  pause
  exit /b 1
)
start "" /wait "%~dp0BatteriesLogitech.exe" --mettre-a-jour
exit /b %errorlevel%
