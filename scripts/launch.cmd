@echo off
rem Запуск sudact-mcp-rs из плагина Claude Code в Windows (architecture.md, 12.4).
rem Бинарник готовит launch.ps1: качает выпуск v-версии из plugin.json, сверяет SHA256SUMS,
rem кладёт в кэш и печатает путь. Сервер запускается отсюда напрямую, чтобы
rem его stdout (протокол MCP) не проходил через PowerShell.
rem Сам скрипт в stdout ничего не пишет; сообщения launch.ps1 идут в stderr.
setlocal

rem Пустые значения из настроек плагина приводит в порядок сам сервер.
rem Каталог данных: без него хранилище в памяти, и задание не переживёт закрытия клиента.
rem Без скобок: путь со скобками в имени не ломает разбор блока.
if not defined SUDACT_DATA_DIR if defined CLAUDE_PLUGIN_DATA set "SUDACT_DATA_DIR=%CLAUDE_PLUGIN_DATA%\data"
if not defined SUDACT_DATA_DIR set "SUDACT_DATA_DIR=%LOCALAPPDATA%\sudact-mcp-rs\data"

set "SUDACT_EXE="
for /f "usebackq delims=" %%P in (`powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "%~dp0launch.ps1" -PrintPath ^<nul`) do set "SUDACT_EXE=%%P"
if not defined SUDACT_EXE (
    1>&2 echo sudact: launch.ps1 did not prepare the binary, see messages above
    exit /b 1
)

"%SUDACT_EXE%" serve %*
exit /b %ERRORLEVEL%
