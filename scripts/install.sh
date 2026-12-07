#!/bin/sh
# Установка sudact-mcp-rs с автозапуском для ChatGPT и других клиентов через
# туннель (docs/chatgpt.md) — macOS и Linux:
#
#   curl -fsSL https://github.com/strigov/sudact-mcp-rs/releases/latest/download/install.sh | sh
#   curl -fsSL …/install.sh | sh -s -- --public-url https://<адрес туннеля>
#
# Скачивает архив своей платформы из выпуска, сверяет SHA256SUMS и запускает
# `sudact-mcp-rs service install` с переданными аргументами: тот кладёт
# бинарник в ~/.local/bin, включает запуск при входе и печатает ссылку
# коннектора. Повторный запуск обновляет сервер; настройки сохраняются.
#
# Версия подставляется при выпуске (.github/workflows/release.yml).
#
# Переменные:
#   SUDACT_RELEASE_BASE_URL  другой адрес файлов выпуска (зеркало, проверка)
#   SUDACT_VERSION           версия, если скрипт запущен не из выпуска

set -eu

say() { printf 'sudact: %s\n' "$*" >&2; }
die() {
    say "ошибка: $*"
    exit 1
}

main() {
    version='@VERSION@'
    case "$version" in
        @*) version="${SUDACT_VERSION:-}" ;;
    esac
    case "$version" in
        '' | *[!0-9A-Za-z.+-]*) die "неизвестна версия: скачайте install.sh со страницы выпуска или задайте SUDACT_VERSION" ;;
    esac

    if [ "$(id -u)" = 0 ]; then
        die "запустите без sudo: автозапуск ставится для пользователя, который входит в систему"
    fi

    os=$(uname -s)
    arch=$(uname -m)
    case "$os" in
        Linux)
            case "$arch" in
                x86_64 | amd64) target=x86_64-unknown-linux-musl ;;
                aarch64 | arm64) target=aarch64-unknown-linux-musl ;;
                *) die "Linux $arch не поддерживается" ;;
            esac
            ;;
        Darwin)
            # Под Rosetta uname -m показывает x86_64; родная сборка быстрее.
            if [ "$arch" = x86_64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
                arch=arm64
            fi
            case "$arch" in
                arm64 | aarch64) target=aarch64-apple-darwin ;;
                x86_64) target=x86_64-apple-darwin ;;
                *) die "macOS $arch не поддерживается" ;;
            esac
            ;;
        MINGW* | MSYS* | CYGWIN*) die "в Windows запустите install.ps1 в PowerShell (docs/chatgpt.md)" ;;
        *) die "ОС $os не поддерживается" ;;
    esac

    base="${SUDACT_RELEASE_BASE_URL:-https://github.com/strigov/sudact-mcp-rs/releases/download/v$version}"
    name="sudact-mcp-rs-$version-$target"
    archive="$name.tar.gz"

    # --speed-limit/--speed-time: обрыв посреди загрузки тоже ошибка, а не зависание.
    if command -v curl >/dev/null 2>&1; then
        fetch() { curl -fsSL --retry 3 --connect-timeout 20 --speed-limit 1024 --speed-time 30 -o "$2" "$1"; }
    elif command -v wget >/dev/null 2>&1; then
        fetch() { wget -q -T 20 --read-timeout=30 -t 3 -O "$2" "$1"; }
    else
        die "для загрузки нужен curl или wget"
    fi

    if command -v sha256sum >/dev/null 2>&1; then
        sha256() { sha256sum "$1" | awk '{print $1}'; }
    elif command -v shasum >/dev/null 2>&1; then
        sha256() { shasum -a 256 "$1" | awk '{print $1}'; }
    elif command -v openssl >/dev/null 2>&1; then
        sha256() { openssl dgst -sha256 -r "$1" | awk '{print $1}'; }
    else
        die "нечем посчитать SHA-256: нужен sha256sum, shasum или openssl"
    fi

    tmp=$(mktemp -d 2>/dev/null || mktemp -d -t sudact) || die "не создан временный каталог"
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM

    say "загружаю $archive (версия $version)"
    fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS" ||
        die "не скачан $base/SHA256SUMS: нет сети или выпуска; проверьте, что VPN пропускает github.com"
    fetch "$base/$archive" "$tmp/$archive" ||
        die "не скачан $base/$archive; проверьте, что VPN пропускает github.com и githubusercontent.com"

    expected=$(awk -v f="$archive" '$2 == f || $2 == "*" f {print $1; exit}' "$tmp/SHA256SUMS")
    [ -n "$expected" ] || die "в SHA256SUMS нет строки для $archive"
    actual=$(sha256 "$tmp/$archive")
    [ "$actual" = "$expected" ] || die "контрольная сумма $archive не сошлась; файл не установлен"

    mkdir "$tmp/x"
    tar -xzf "$tmp/$archive" -C "$tmp/x" || die "не распакован $archive"
    bin="$tmp/x/$name/sudact-mcp-rs"
    [ -f "$bin" ] || die "в $archive нет $name/sudact-mcp-rs"
    chmod 755 "$bin"

    "$bin" service install "$@"
}

main "$@"
