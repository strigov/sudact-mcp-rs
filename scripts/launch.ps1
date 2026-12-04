# Подготовка sudact-mcp-rs для плагина Claude Code в Windows (architecture.md, 12.4).
#
# Берёт version из .claude-plugin\plugin.json, при первом запуске скачивает
# x86_64-pc-windows-msvc из выпуска v<version>, сверяет SHA256SUMS, кладёт в кэш
# и печатает в stdout ОДНУ строку — путь к sudact-mcp-rs.exe (в кодовой странице
# консоли: её же ждёт for /f в launch.cmd). Сам сервер запускает launch.cmd (или
# scripts/launch из Git Bash): так stdout сервера не проходит через PowerShell.
# scripts/launch путь не читает, а считает сам: путь кэша ниже должен совпадать
# с его веткой MINGW*. Сообщения — только в stderr.
#
# Переменные: SUDACT_BINARY, SUDACT_RELEASE_BASE_URL, CLAUDE_PLUGIN_DATA.

[CmdletBinding()]
param([switch]$PrintPath)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Say([string]$Message) { [Console]::Error.WriteLine("sudact: $Message") }
function Fail([string]$Message) { Say "ошибка: $Message"; exit 1 }

if ($env:SUDACT_BINARY) {
    if (-not (Test-Path -LiteralPath $env:SUDACT_BINARY -PathType Leaf)) {
        Fail "SUDACT_BINARY=$($env:SUDACT_BINARY): файл не найден"
    }
    [Console]::Out.WriteLine($env:SUDACT_BINARY)
    exit 0
}

$root = Split-Path -Parent $PSScriptRoot
$manifest = Join-Path $root '.claude-plugin\plugin.json'
if (-not (Test-Path -LiteralPath $manifest)) { Fail "не найден $manifest" }
try {
    $version = ([IO.File]::ReadAllText($manifest, [Text.Encoding]::UTF8) | ConvertFrom-Json).version
} catch {
    Fail "не удалось прочитать $manifest"
}
if (-not $version -or $version -notmatch '^[0-9A-Za-z.+-]+$') { Fail "в $manifest нет понятного поля version" }

# Сборка одна: x86_64. На Windows для ARM она идёт через эмуляцию.
$target = 'x86_64-pc-windows-msvc'

if ($env:CLAUDE_PLUGIN_DATA) {
    $cacheRoot = Join-Path $env:CLAUDE_PLUGIN_DATA 'bin'
} elseif ($env:LOCALAPPDATA) {
    $cacheRoot = Join-Path $env:LOCALAPPDATA 'sudact-mcp-rs\cache\bin'
} else {
    Fail 'не заданы ни CLAUDE_PLUGIN_DATA, ни LOCALAPPDATA'
}
$versionDir = Join-Path $cacheRoot $version
$binDir = Join-Path $versionDir $target
$exe = Join-Path $binDir 'sudact-mcp-rs.exe'

# Прежние версии не удаляем сразу: каталог данных плагина общий для всех версий,
# а открытые сессии работают на старой версии плагина до перезапуска. Каждый запуск
# обновляет время изменения каталога своей версии; удаляются каталоги других версий,
# которыми не пользовались дольше $keepDays дней (как в scripts/launch).
$keepDays = 7
function Update-Versions {
    try { (Get-Item -LiteralPath $versionDir).LastWriteTime = Get-Date } catch { }
    $limit = (Get-Date).AddDays(-$keepDays)
    Get-ChildItem -LiteralPath $cacheRoot -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -ne $version -and -not $_.Name.StartsWith('.') -and $_.LastWriteTime -lt $limit } |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Recurse -Force -ErrorAction SilentlyContinue }
}

if (Test-Path -LiteralPath $exe -PathType Leaf) {
    Update-Versions
    [Console]::Out.WriteLine($exe)
    exit 0
}

$name = "sudact-mcp-rs-$version-$target"
$archive = "$name.zip"
$base = $env:SUDACT_RELEASE_BASE_URL
if (-not $base) { $base = "https://github.com/strigov/sudact-mcp-rs/releases/download/v$version" }

# Windows PowerShell 5.1 на старых системах по умолчанию не включает TLS 1.2.
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch { }

New-Item -ItemType Directory -Force -Path $cacheRoot | Out-Null
$tmp = Join-Path $cacheRoot (".tmp." + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null

try {
    Say "первый запуск версии ${version}: загружаю $archive"
    $sums = Join-Path $tmp 'SHA256SUMS'
    $zip = Join-Path $tmp $archive
    try {
        Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS" -OutFile $sums
    } catch {
        Fail "не удалось скачать $base/SHA256SUMS: нет сети или выпуска v$version ещё нет ($($_.Exception.Message))"
    }
    try {
        Invoke-WebRequest -UseBasicParsing -Uri "$base/$archive" -OutFile $zip
    } catch {
        Fail "не удалось скачать $base/${archive}: нет сети или в выпуске нет сборки для $target ($($_.Exception.Message))"
    }

    $expected = $null
    foreach ($line in [IO.File]::ReadAllLines($sums)) {
        $parts = $line -split '\s+', 2
        if ($parts.Count -eq 2 -and ($parts[1] -eq $archive -or $parts[1] -eq "*$archive")) {
            $expected = $parts[0].ToLowerInvariant()
            break
        }
    }
    if (-not $expected) { Fail "в SHA256SUMS выпуска v$version нет строки для $archive" }
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        Fail "контрольная сумма $archive не сошлась (ожидалась $expected, получена $actual); файл не установлен"
    }

    $unpacked = Join-Path $tmp 'x'
    try {
        Expand-Archive -LiteralPath $zip -DestinationPath $unpacked
    } catch {
        Fail "не удалось распаковать ${archive}: $($_.Exception.Message)"
    }
    $staged = Join-Path (Join-Path $unpacked $name) 'sudact-mcp-rs.exe'
    if (-not (Test-Path -LiteralPath $staged -PathType Leaf)) { Fail "в $archive нет $name\sudact-mcp-rs.exe" }

    New-Item -ItemType Directory -Force -Path $binDir | Out-Null
    try {
        Move-Item -LiteralPath $staged -Destination $exe
    } catch {
        # Соседний запуск успел первым — берём его файл.
        if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { Fail "не удалось положить бинарник в ${binDir}: $($_.Exception.Message)" }
    }
    Say "установлен $exe"
    Update-Versions
} finally {
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
}

[Console]::Out.WriteLine($exe)
exit 0
