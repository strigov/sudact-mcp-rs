#!/bin/sh
# Сборка пакета .mcpb для Claude Desktop из готовых архивов выпуска (architecture.md, 12.4, 15).
#
#   packaging/mcpb/build.sh <каталог с архивами> [<файл .mcpb>]
#
# В каталоге должны лежать архивы с именами, которые собирает release.yml:
#   sudact-mcp-rs-<версия>-aarch64-apple-darwin.tar.gz
#   sudact-mcp-rs-<версия>-x86_64-apple-darwin.tar.gz
#   sudact-mcp-rs-<версия>-x86_64-pc-windows-msvc.zip
#
# Внутри пакета: manifest.json, server/sudact-mcp-rs (macOS, универсальный
# бинарник из двух архитектур через lipo) и server/sudact-mcp-rs.exe (Windows).
# Linux в пакет не входит: Claude Desktop под Linux нет, а platform_overrides
# не различают архитектуры.
#
# Версия берётся из Cargo.toml и подставляется в manifest.json.
# Упаковка — `mcpb pack` (npx @anthropic-ai/mcpb), без Node — zip по спецификации.
#
# Переменные: LIPO (по умолчанию lipo или llvm-lipo), MCPB_VERSION (версия
# пакета @anthropic-ai/mcpb), MCPB_NO_NPX=1 (упаковать zip без mcpb).

set -eu

say() { printf 'mcpb: %s\n' "$*" >&2; }
die() {
    say "ошибка: $*"
    exit 1
}

if [ $# -lt 1 ] || [ $# -gt 2 ]; then
    die "использование: $0 <каталог с архивами> [<файл .mcpb>]"
fi

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
repo=$(CDPATH='' cd -- "$here/../.." && pwd)
dist=$(CDPATH='' cd -- "$1" && pwd) || die "нет каталога $1"

version=$(sed -n '/^\[package\]/,/^\[/s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*$/\1/p' "$repo/Cargo.toml" | head -n 1)
[ -n "$version" ] || die "не удалось прочитать version из Cargo.toml"

out="${2:-$dist/sudact-mcp-rs-$version.mcpb}"
case "$out" in
    /*) ;;
    *) out="$(pwd)/$out" ;;
esac

mcpb_version="${MCPB_VERSION:-2.1.2}"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
stage="$tmp/stage"
mkdir -p "$stage/server" "$tmp/x"

# manifest.json с версией из Cargo.toml. Ключ version верхнего уровня — с отступом в два пробела.
sed "s/^  \"version\": \"[^\"]*\"/  \"version\": \"$version\"/" "$here/manifest.json" >"$stage/manifest.json"
grep -q "^  \"version\": \"$version\"" "$stage/manifest.json" || die "версия не подставилась в manifest.json"
cp "$repo/LICENSE" "$stage/LICENSE"

unpack_tar() { # <цель> → путь к бинарнику
    name="sudact-mcp-rs-$version-$1"
    [ -f "$dist/$name.tar.gz" ] || die "нет $dist/$name.tar.gz"
    tar -xzf "$dist/$name.tar.gz" -C "$tmp/x" || die "не распаковался $name.tar.gz"
    [ -f "$tmp/x/$name/sudact-mcp-rs" ] || die "в $name.tar.gz нет $name/sudact-mcp-rs"
    printf '%s\n' "$tmp/x/$name/sudact-mcp-rs"
}

# macOS: один универсальный файл, потому что platform_overrides знают только ОС.
arm=$(unpack_tar aarch64-apple-darwin)
x64=$(unpack_tar x86_64-apple-darwin)
lipo="${LIPO:-}"
if [ -z "$lipo" ]; then
    if command -v lipo >/dev/null 2>&1; then
        lipo=lipo
    elif command -v llvm-lipo >/dev/null 2>&1; then
        lipo=llvm-lipo
    else
        die "нужен lipo (macOS) или llvm-lipo, чтобы склеить бинарники macOS"
    fi
fi
"$lipo" -create -output "$stage/server/sudact-mcp-rs" "$arm" "$x64" || die "lipo не склеил бинарники macOS"
chmod 755 "$stage/server/sudact-mcp-rs"

# Windows.
name="sudact-mcp-rs-$version-x86_64-pc-windows-msvc"
[ -f "$dist/$name.zip" ] || die "нет $dist/$name.zip"
command -v unzip >/dev/null 2>&1 || die "нужен unzip"
unzip -q "$dist/$name.zip" -d "$tmp/x" || die "не распаковался $name.zip"
[ -f "$tmp/x/$name/sudact-mcp-rs.exe" ] || die "в $name.zip нет $name/sudact-mcp-rs.exe"
cp "$tmp/x/$name/sudact-mcp-rs.exe" "$stage/server/sudact-mcp-rs.exe"

mkdir -p "$(dirname -- "$out")"
rm -f "$out"
if [ "${MCPB_NO_NPX:-}" != 1 ] && command -v npx >/dev/null 2>&1; then
    say "проверка и упаковка через @anthropic-ai/mcpb@$mcpb_version"
    npx --yes "@anthropic-ai/mcpb@$mcpb_version" validate "$stage/manifest.json" >&2
    npx --yes "@anthropic-ai/mcpb@$mcpb_version" pack "$stage" "$out" >&2
else
    # Пакет — обычный zip с manifest.json в корне; zip сохраняет права файлов Unix.
    command -v zip >/dev/null 2>&1 || die "нет ни npx, ни zip"
    say "npx недоступен: упаковка zip без проверки манифеста"
    (cd "$stage" && zip -q -X -r "$out" manifest.json LICENSE server) || die "zip не собрал пакет"
fi

[ -f "$out" ] || die "пакет не создан"
say "готово: $out"
