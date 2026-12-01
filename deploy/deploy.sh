#!/usr/bin/env bash
# Доставка sudact-mcp-rs на VPS: бинарник (сборка, готовый файл или выпуск с
# GitHub) → копирование по ssh → атомарная замена /usr/local/bin/sudact-mcp-rs →
# перезапуск службы → проверка /healthz с самого VPS. Если служба не поднялась,
# возвращается предыдущий бинарник. Подробности — docs/operations.md.
#
# Использование:
#   DEPLOY_HOST=vps.example.ru deploy/deploy.sh                   собрать и выкатить
#   DEPLOY_HOST=… BINARY=./sudact-mcp-rs deploy/deploy.sh         выкатить готовый файл
#   DEPLOY_HOST=… RELEASE=v0.2.0 deploy/deploy.sh                 выпуск с GitHub (или latest)
#   DEPLOY_HOST=… INSTALL_UNITS=1 deploy/deploy.sh                заодно обновить unit-файлы
#   DEPLOY_HOST=… deploy/deploy.sh rollback                       вернуть предыдущий бинарник
#
# Переменные окружения:
#   DEPLOY_HOST      адрес VPS (обязательно)
#   DEPLOY_USER      пользователь ssh; не root — нужен sudo без пароля (по умолчанию root)
#   DEPLOY_PORT      порт ssh (по умолчанию 22)
#   DEPLOY_SSH_OPTS  дополнительные параметры ssh/scp через пробел, например "-i $HOME/.ssh/vps"
#   BINARY           путь к готовому бинарнику; без него — RELEASE или сборка
#   RELEASE          тег выпуска на GitHub (v0.2.0) или latest
#   REPO             репозиторий выпусков (по умолчанию strigov/sudact-mcp-rs)
#   TARGET           цель сборки (по умолчанию x86_64-unknown-linux-musl)
#   INSTALL_UNITS    1 — скопировать deploy/systemd/*.service|*.timer и включить их
#   HEALTH_URL       адрес проверки на VPS (по умолчанию http://127.0.0.1:8787/healthz)
#   AUTO_ROLLBACK    0 — не откатывать при неудачной проверке (по умолчанию 1)

set -euo pipefail

readonly SERVICE=sudact-mcp-rs
readonly INSTALL_PATH=/usr/local/bin/sudact-mcp-rs
readonly ASSET=sudact-mcp-rs-x86_64-unknown-linux-musl

DEPLOY_HOST="${DEPLOY_HOST:-}"
DEPLOY_USER="${DEPLOY_USER:-root}"
DEPLOY_PORT="${DEPLOY_PORT:-22}"
BINARY="${BINARY:-}"
RELEASE="${RELEASE:-}"
REPO="${REPO:-strigov/sudact-mcp-rs}"
TARGET="${TARGET:-x86_64-unknown-linux-musl}"
INSTALL_UNITS="${INSTALL_UNITS:-0}"
HEALTH_URL="${HEALTH_URL:-http://127.0.0.1:8787/healthz}"
AUTO_ROLLBACK="${AUTO_ROLLBACK:-1}"

log() { printf '==> %s\n' "$*" >&2; }
die() {
	printf 'Ошибка: %s\n' "$*" >&2
	exit 1
}

usage() {
	sed -n '2,/^$/s/^# \{0,1\}//p' "$0" >&2
	exit "${1:-0}"
}

# SHA-256 файла: sha256sum (Linux) или shasum (macOS).
sha256_of() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1" | cut -d' ' -f1
	else
		shasum -a 256 "$1" | cut -d' ' -f1
	fi
}

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

ssh_opts=(-o ConnectTimeout=15)
if [[ -n "${DEPLOY_SSH_OPTS:-}" ]]; then
	read -r -a extra <<<"$DEPLOY_SSH_OPTS"
	ssh_opts+=("${extra[@]}")
fi
remote_target="${DEPLOY_USER}@${DEPLOY_HOST}"
sudo_cmd=""
if [[ "$DEPLOY_USER" != root ]]; then
	sudo_cmd="sudo -n"
fi

# Выполняет на VPS сценарий со стандартного ввода от имени root; аргументы —
# простые слова (пути из mktemp, hex), без пробелов и кавычек.
remote_root() {
	# shellcheck disable=SC2029 # аргументы намеренно раскрываются на этой стороне
	ssh "${ssh_opts[@]}" -p "$DEPLOY_PORT" "$remote_target" "$sudo_cmd bash -s -- $*"
}

upload() {
	scp -q "${ssh_opts[@]}" -P "$DEPLOY_PORT" "$@"
}

# Проверка службы на VPS; при неудаче печатает хвост журнала и возвращает 1.
remote_check() {
	remote_root "$SERVICE" "$HEALTH_URL" <<'EOF'
set -euo pipefail
service=$1 url=$2
for _ in $(seq 1 30); do
	if systemctl is-active --quiet "$service" && curl -fsS --max-time 2 "$url" >/dev/null 2>&1; then
		echo "служба $service работает, $url отвечает"
		# /readyz — для сведения: разомкнутый выключатель не повод для отката.
		ready=$(curl -sS --max-time 5 -w ' [HTTP %{http_code}]' "${url%/healthz}/readyz" 2>/dev/null || echo 'нет ответа')
		echo "readyz: $ready"
		exit 0
	fi
	sleep 1
done
echo "служба $service не ответила на $url за 30 с; журнал:" >&2
journalctl -u "$service" -n 40 --no-pager >&2 || true
exit 1
EOF
}

rollback() {
	log "Откат на $DEPLOY_HOST: возвращаю $INSTALL_PATH.prev"
	remote_root "$SERVICE" "$INSTALL_PATH" <<'EOF'
set -euo pipefail
service=$1 dst=$2
[ -e "$dst.prev" ] || { echo "нет $dst.prev — откатывать не на что" >&2; exit 1; }
mv -f "$dst.prev" "$dst"
systemctl restart "$service"
EOF
	remote_check
}

# Готовит бинарник в $BINARY: готовый файл, выпуск с GitHub или локальная сборка.
obtain_binary() {
	if [[ -n "$BINARY" ]]; then
		[[ -f "$BINARY" ]] || die "нет файла BINARY=$BINARY"
		return
	fi
	if [[ -n "$RELEASE" ]]; then
		local base
		if [[ "$RELEASE" == latest ]]; then
			base="https://github.com/${REPO}/releases/latest/download"
		else
			base="https://github.com/${REPO}/releases/download/${RELEASE}"
		fi
		log "Скачиваю $ASSET ($RELEASE) из $REPO"
		curl -fsSL --proto '=https' -o "$work/$ASSET" "$base/$ASSET"
		curl -fsSL --proto '=https' -o "$work/$ASSET.sha256" "$base/$ASSET.sha256"
		local expected actual
		expected="$(cut -d' ' -f1 <"$work/$ASSET.sha256")"
		actual="$(sha256_of "$work/$ASSET")"
		[[ "$expected" == "$actual" ]] || die "контрольная сумма не совпала: ожидалась $expected, получена $actual"
		BINARY="$work/$ASSET"
		return
	fi
	log "Сборка: cargo build --release --locked --target $TARGET"
	(cd "$repo_root" && cargo build --release --locked --target "$TARGET")
	local target_dir="${CARGO_TARGET_DIR:-$repo_root/target}"
	BINARY="$target_dir/$TARGET/release/sudact-mcp-rs"
	[[ -f "$BINARY" ]] || die "сборка не дала $BINARY"
}

install_units() {
	log "Обновляю unit-файлы systemd"
	local units=(sudact-mcp-rs.service sudact-mcp-rs-canary.service sudact-mcp-rs-canary.timer)
	local remote_dir
	remote_dir="$(ssh "${ssh_opts[@]}" -p "$DEPLOY_PORT" "$remote_target" mktemp -d)"
	upload "${units[@]/#/$repo_root/deploy/systemd/}" "$repo_root/deploy/systemd/env.example" \
		"$remote_target:$remote_dir/"
	remote_root "$remote_dir" <<'EOF'
set -euo pipefail
src=$1
install -m 0644 "$src"/sudact-mcp-rs.service "$src"/sudact-mcp-rs-canary.service \
	"$src"/sudact-mcp-rs-canary.timer /etc/systemd/system/
install -d -m 0700 /etc/sudact-mcp-rs
if [ ! -e /etc/sudact-mcp-rs/env ]; then
	install -m 0600 "$src"/env.example /etc/sudact-mcp-rs/env
	echo "создан /etc/sudact-mcp-rs/env из образца — заполните его и запустите сценарий снова" >&2
	rm -rf "$src"
	exit 3
fi
rm -rf "$src"
systemctl daemon-reload
systemctl enable sudact-mcp-rs.service
systemctl enable --now sudact-mcp-rs-canary.timer
EOF
}

deploy() {
	obtain_binary
	if command -v file >/dev/null 2>&1; then
		file -b "$BINARY" | grep -q 'ELF 64-bit.*x86-64' ||
			die "$BINARY — не исполняемый файл Linux x86-64: $(file -b "$BINARY")"
	fi
	local sum
	sum="$(sha256_of "$BINARY")"
	log "Бинарник: $BINARY (sha256 $sum)"

	if [[ "$INSTALL_UNITS" == 1 ]]; then
		install_units
	fi

	log "Копирую на $DEPLOY_HOST"
	local remote_dir
	remote_dir="$(ssh "${ssh_opts[@]}" -p "$DEPLOY_PORT" "$remote_target" mktemp -d)"
	upload "$BINARY" "$remote_target:$remote_dir/sudact-mcp-rs"

	log "Устанавливаю $INSTALL_PATH и перезапускаю $SERVICE"
	remote_root "$remote_dir" "$sum" "$INSTALL_PATH" "$SERVICE" <<'EOF'
set -euo pipefail
src_dir=$1 sum=$2 dst=$3 service=$4
src="$src_dir/sudact-mcp-rs"
echo "$sum  $src" | sha256sum -c --quiet -
# Новый файл кладётся рядом с целевым (та же файловая система), затем
# переименовывается поверх: rename атомарен, работающий процесс не задет.
install -m 0755 -o root -g root "$src" "$dst.new"
rm -rf "$src_dir"
"$dst.new" --version >/dev/null
if [ -e "$dst" ]; then
	ln -f "$dst" "$dst.prev"
fi
mv -f "$dst.new" "$dst"
systemctl restart "$service"
"$dst" --version
EOF

	if remote_check; then
		log "Готово"
		return
	fi
	if [[ "$AUTO_ROLLBACK" == 1 ]]; then
		rollback || die "откат тоже не помог — смотрите journalctl -u $SERVICE на VPS"
		die "новая версия не поднялась; возвращена предыдущая"
	fi
	die "новая версия не поднялась (AUTO_ROLLBACK=0, откат не выполнялся)"
}

main() {
	local cmd="${1:-deploy}"
	case "$cmd" in
		-h | --help | help) usage 0 ;;
		deploy | rollback) ;;
		*) usage 2 ;;
	esac
	[[ -n "$DEPLOY_HOST" ]] || die "задайте DEPLOY_HOST — адрес VPS"
	"$cmd"
}

main "$@"
