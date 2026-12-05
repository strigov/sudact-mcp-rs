# Установка

*Дата: 4 декабря 2026. Статус: первая версия, в разработке; выпуска с бинарниками ещё нет. Основание — [`architecture.md`](architecture.md), разделы 12.4 и 15.*

Сервер ставится на ваш компьютер. Клиент Claude сам запускает его при старте и останавливает при выходе; в простое сервер ничего не тратит. Без Claude (для ChatGPT) сервер запускается сам при входе в систему — [`chatgpt.md`](chatgpt.md). Запросы к sudact.ru идут с вашего адреса.

| Клиент | Как ставится | Скилл `sudact-stats` |
|---|---|---|
| Claude Code (macOS, Linux) | Плагин из маркетплейса `strigov-cc-plugins` | Приходит с плагином |
| Claude Code (Windows) | Плагин + ручная запись сервера, см. [ниже](#claude-code-в-windows) | Приходит с плагином |
| Claude Desktop (macOS, Windows) | Пакет `.mcpb` из выпуска | Архив скилла из выпуска — загрузить в настройках Claude |
| Codex CLI и другие клиенты с stdio | Бинарник из выпуска и запись в настройках клиента | Инструмент `sudact_guide` |
| ChatGPT без Claude | Установщик `install.sh` / `install.ps1`: сервер с автозапуском и туннелем ngrok, см. [`chatgpt.md`](chatgpt.md) | Инструмент `sudact_guide` |
| claude.ai, телефон | Через туннель к локальному серверу | См. [`tunnel.md`](tunnel.md) |

Файлы выпуска (`https://github.com/strigov/sudact-mcp-rs/releases`), для версии `X.Y.Z`:

| Файл | Что это |
|---|---|
| `sudact-mcp-rs-X.Y.Z-<цель>.tar.gz` | Бинарник для Linux (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`) и macOS (`x86_64-apple-darwin`, `aarch64-apple-darwin`) |
| `sudact-mcp-rs-X.Y.Z-x86_64-pc-windows-msvc.zip` | Бинарник для Windows |
| `sudact-mcp-rs-X.Y.Z.mcpb` | Пакет для Claude Desktop: macOS (универсальный бинарник) и Windows |
| `sudact-stats-skill-X.Y.Z.zip` | Скилл для загрузки в настройках Claude |
| `install.sh`, `install.ps1` | Установщики сервера с автозапуском для ChatGPT ([`chatgpt.md`](chatgpt.md)): macOS и Linux, Windows |
| `SHA256SUMS` | Контрольные суммы всех файлов |

## Claude Code

```text
/plugin marketplace add strigov/strigov-cc-plugins
/plugin install sudact@strigov-cc-plugins
```

С Claude Code 2.1.275 то же одной командой: `/plugin install sudact --marketplace strigov/strigov-cc-plugins`.

При включении плагин спрашивает три настройки; по умолчанию всё выключено и годится как есть. Изменить их позже — `/plugin configure sudact`.

| Настройка | Значения | Переменная сервера |
|---|---|---|
| Профиль совместной работы | `none` (по умолчанию), `casuslegal` — рядом CasusLegal | `SUDACT_PROFILE` |
| Доступ из веб-версии, телефона и ChatGPT | выключен по умолчанию; см. [`tunnel.md`](tunnel.md) | `SUDACT_LOCAL_HTTP` |
| Публичный адрес туннеля | пусто или `https://…` | `SUDACT_PUBLIC_URL` |

Что происходит при первом запуске. Бинарников в репозитории нет. Плагин запускает `scripts/launch`; скрипт читает `version` из `.claude-plugin/plugin.json`, скачивает архив своей платформы и `SHA256SUMS` из выпуска `v<version>`, сверяет сумму, распаковывает бинарник в кэш и запускает `sudact-mcp-rs serve`. Нужны `curl` или `wget` и `sha256sum` или `shasum`. Первый запуск занимает несколько секунд, следующие — без сети. Ошибки скрипта видны в журнале сервера (`/mcp` → сервер `sudact`).

Если скачивать нельзя (нет доступа к github.com), скачайте архив вручную, проверьте сумму и укажите бинарник в переменной окружения `SUDACT_BINARY` — скрипт запустит его без загрузки.

Почему скрипты лежат в `scripts/`, а не в `bin/`, как в `architecture.md`: по документации Claude Code файлы из `bin/` плагина попадают в `PATH` инструмента Bash, а claude.ai и Cowork отказываются ставить плагин с каталогом `bin/` в корне ([справочник манифеста](https://code.claude.com/docs/en/plugins-reference), [org-sync](https://claude.com/docs/plugins/org-sync)).

### Claude Code в Windows

Единого способа указать команду сервера для всех ОС в манифесте плагина нет: в `mcpServers` одна команда на все платформы. Плагин запускает `sh scripts/launch`. В Windows это сработает, только если `sh.exe` есть в `PATH` (например, Git for Windows с опцией «Unix tools from the Command Prompt»); тогда скрипт передаёт загрузку `scripts/launch.ps1`, а путь к бинарнику в кэше считает сам (кириллица в имени пользователя Windows ему не мешает). **Не проверено.**

Если сервер плагина в `/mcp` не запускается, отключите его там и подключите бинарник вручную: скачайте `sudact-mcp-rs-X.Y.Z-x86_64-pc-windows-msvc.zip`, проверьте сумму (см. [«Вручную»](#вручную-бинарник-и-любой-клиент-с-stdio)), распакуйте и выполните:

```powershell
claude mcp add --scope user --transport stdio sudact-local -- C:/Tools/sudact-mcp-rs/sudact-mcp-rs.exe serve
```

Скилл при этом остаётся из плагина. Есть и `scripts\launch.cmd` (качает бинарник версии плагина, как `scripts/launch`), но запускать `.cmd` клиент может только через `cmd /c`, а `claude mcp add` в Windows, по сообщениям пользователей, портит аргумент `/c`; надёжнее прямой путь к `.exe`. Всё это на Windows **не проверено**.

### Обновление

```text
/plugin marketplace update strigov-cc-plugins
/plugin update sudact@strigov-cc-plugins
```

Новая версия плагина скачает свой бинарник при первом запуске. Прежняя версия остаётся в кэше, пока ею пользуются: открытые сессии работают на старой версии плагина до перезапуска и при переподключении сервера запускают её бинарник. Каталог версии, которую не запускали дольше 7 дней, скрипт запуска удаляет.

### Удаление

```text
/plugin uninstall sudact@strigov-cc-plugins
```

Claude Code удаляет и каталог данных плагина `~/.claude/plugins/data/<id>/` (в нём кэш бинарника), если не указан `--keep-data`. Каталог данных сервера плагина лежит там же (`data/`) и удаляется вместе с ним — см. [«Где данные»](#где-данные).

## Claude Desktop

1. Скачайте `sudact-mcp-rs-X.Y.Z.mcpb` из выпуска.
2. Откройте файл двойным щелчком (или в Claude Desktop: «Настройки» → «Расширения» → установка из файла). Desktop покажет форму с теми же тремя настройками, что у плагина.
3. Для методики подсчётов загрузите `sudact-stats-skill-X.Y.Z.zip` в настройках Claude в разделе скиллов. Расширение скиллов через MCP для коннекторов Desktop не работает (`research.md`, 5.2), поэтому скилл ставится отдельно; без него методику отдаёт инструмент `sudact_guide`.

Пакет содержит бинарники для macOS (универсальный: Apple Silicon и Intel) и Windows x86_64. Для Linux пакета нет: Claude Desktop под Linux не выпускается, а манифест `.mcpb` не умеет выбирать бинарник по архитектуре.

Обновление — скачать и открыть пакет новой версии. Удаление — в списке расширений Claude Desktop.

**Не проверено:** как Gatekeeper (macOS) и SmartScreen (Windows) встречают неподписанный бинарник из пакета (`research.md`, вопрос 14). Бинарник для macOS подписан только ad-hoc, нотаризации нет. Названия пунктов меню Desktop приведены по общим сведениям и могут отличаться.

## Вручную: бинарник и любой клиент с stdio

1. Скачайте архив своей платформы и `SHA256SUMS`, проверьте сумму:

   ```sh
   a=sudact-mcp-rs-X.Y.Z-x86_64-unknown-linux-musl.tar.gz   # свой архив
   grep " $a\$" SHA256SUMS | sha256sum -c -        # Linux
   grep " $a\$" SHA256SUMS | shasum -a 256 -c -    # macOS
   ```

   В Windows: `Get-FileHash -Algorithm SHA256 <архив>` и сравнить со строкой в `SHA256SUMS`.

2. Распакуйте и положите бинарник в постоянное место, например `~/.local/bin/sudact-mcp-rs`.
3. Подключите к клиенту. Команда запуска — `sudact-mcp-rs serve` (по умолчанию `--transport stdio`). Задайте каталог данных (`--data-dir` или `SUDACT_DATA_DIR`): без него хранилище живёт в памяти и пропадает с процессом.

**Claude Code** без плагина:

```sh
claude mcp add --scope user --transport stdio sudact -- ~/.local/bin/sudact-mcp-rs --data-dir ~/.local/share/sudact-mcp-rs serve
# с настройками
claude mcp add --scope user --env SUDACT_PROFILE=casuslegal --transport stdio sudact -- ~/.local/bin/sudact-mcp-rs serve
```

**Codex CLI** — `~/.codex/config.toml`:

```toml
[mcp_servers.sudact]
command = "/home/you/.local/bin/sudact-mcp-rs"
args = ["--data-dir", "/home/you/.local/share/sudact-mcp-rs", "serve"]

[mcp_servers.sudact.env]
SUDACT_PROFILE = "none"
```

То же командой: `codex mcp add sudact -- /home/you/.local/bin/sudact-mcp-rs serve` ([документация Codex](https://developers.openai.com/codex/mcp)).

**Claude Desktop** без пакета — запись в `claude_desktop_config.json` в разделе `mcpServers` с `command` = путь к бинарнику и `args` = `["serve"]`.

### Настройки сервера

Флаги командной строки и переменные окружения (полный список — `sudact-mcp-rs serve --help`):

| Переменная | Флаг | По умолчанию | Что задаёт |
|---|---|---|---|
| `SUDACT_PROFILE` | `--profile` | `none` | Профиль совместной работы: `none`, `casuslegal` (регистр и пробелы по краям не важны; неизвестное значение — предупреждение в журнале и `none`) |
| `SUDACT_DATA_DIR` | `--data-dir` | без него хранилище в памяти | Каталог данных: SQLite с кэшем, справочником судов и заданиями, секрет HTTP-режима. Скрипты плагина и пакет `.mcpb` задают его сами; при ручной установке задайте его, иначе задание сбора выборки не переживёт перезапуска |
| `SUDACT_LOCAL_HTTP` | `--local-http` | выключен | Локальный HTTP-режим для туннеля: при stdio — в том же процессе; значения `true`/`false` |
| `SUDACT_LISTEN` | `--listen` | `127.0.0.1:8787` | Адрес HTTP-режима |
| `SUDACT_PUBLIC_URL` | `--public-url` | — | Публичный адрес туннеля |
| — | `--transport` | `stdio` | `http` — самостоятельный HTTP-сервер без stdio |
| `SUDACT_EXPORT_DIR` | `--export-dir` | `./sudact-export` от рабочего каталога | Куда `sudact_export` пишет файлы; пакет `.mcpb` задаёт `Документы/sudact-export` |
| `SUDACT_UPSTREAM_PROXY` | `--upstream-proxy` | — | Прокси для запросов к sudact |
| `SUDACT_RATE_PER_SEC` | `--rate-per-sec` | `1.0` | Средняя частота запросов к sudact, в секунду |
| `SUDACT_DAILY_CAP` | `--daily-cap` | `3000` | Суточный потолок запросов к sudact |
| `RUST_LOG` | — | `info` | Уровень журнала; журнал всегда идёт в stderr |

Только для скриптов запуска плагина: `SUDACT_BINARY` — готовый бинарник вместо загрузки; `SUDACT_RELEASE_BASE_URL` — другой адрес выпусков (отладка, зеркало).

Самопроверка разбора на живом сайте — `sudact-mcp-rs doctor` (один поиск и одно чтение акта).

## Где данные

| Что | Где |
|---|---|
| Каталог данных сервера: файл SQLite (кэш актов и страниц, справочник судов, задания сбора выборки), секрет HTTP-режима `local-http-secret` (создаётся при первом включении `--local-http` или `share-url`) | Плагин Claude Code: `~/.claude/plugins/data/<id>/data/`. Пакет `.mcpb` и скрипт запуска без плагина: Windows — `%LOCALAPPDATA%\sudact-mcp-rs\data`, macOS — `~/Library/Application Support/sudact-mcp-rs`, Linux — `$XDG_DATA_HOME/sudact-mcp-rs` (обычно `~/.local/share/sudact-mcp-rs`). Меняется `SUDACT_DATA_DIR` |
| Выгрузки `sudact_export` | Claude Code: `sudact-export/` в папке проекта. Claude Desktop: `Документы/sudact-export`. Сервер их не удаляет: это ваши файлы |
| Бинарник, скачанный плагином | `~/.claude/plugins/data/<id>/bin/<версия>/<цель>/`; если Claude Code не дал каталог данных плагина — `${XDG_CACHE_HOME:-~/.cache}/sudact-mcp-rs/bin/` (Windows: `%LOCALAPPDATA%\sudact-mcp-rs\cache\bin\`) |
| Бинарник из пакета `.mcpb` | В каталоге расширений Claude Desktop |

Истории запросов и поисков сервер не хранит (`architecture.md`, раздел 7); задание удаляется через 24 часа после завершения. Чтобы убрать всё, удалите каталог данных сервера после удаления плагина или расширения.
