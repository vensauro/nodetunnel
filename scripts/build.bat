@echo off
rem Build the Godot plugin and install it into addons\ and the dev project.
rem Usage: scripts\build.bat [--release]
setlocal
cd /d "%~dp0\.."

set PROFILE=debug
set FLAGS=
if "%1"=="--release" (
  set PROFILE=release
  set FLAGS=--release
)

cargo build -p nodetunnel %FLAGS% || exit /b 1

if not exist addons\nodetunnel\bin mkdir addons\nodetunnel\bin
copy /Y target\%PROFILE%\nodetunnel.dll addons\nodetunnel\bin\ || exit /b 1

for %%P in (dev starter) do (
  if exist examples\%%P\addons\nodetunnel rmdir /S /Q examples\%%P\addons\nodetunnel
  xcopy /E /I /Y addons\nodetunnel examples\%%P\addons\nodetunnel >nul
)
echo Built %PROFILE% and synced addons\nodetunnel to examples\dev and examples\starter
