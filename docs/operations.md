# Эксплуатация `sudact-mcp-rs`

*Дата: 1 декабря 2026; 2 декабря 2026 добавлены выгрузки актов и настройки расхода контекста. Документ описывает, как поставить сервер на VPS, подключить к нему клиентов Claude и обслуживать его. Основания решений — [`architecture.md`](architecture.md), разделы 11–13 и 15; что проверено, а что нет — [`research.md`](research.md), раздел 8.*

Файлы, о которых идёт речь:

| Файл | Что это |
|---|---|
| [`deploy/systemd/sudact-mcp-rs.service`](../deploy/systemd/sudact-mcp-rs.service) | Служба: HTTP на `127.0.0.1:8787`, каталог данных, защита |
| [`deploy/systemd/sudact-mcp-rs-canary.service`](../deploy/systemd/sudact-mcp-rs-canary.service), [`.timer`](../deploy/systemd/sudact-mcp-rs-canary.timer) | Ежедневная канарейка (`doctor --record`) |
| [`deploy/systemd/env.example`](../deploy/systemd/env.example) | Образец `/etc/sudact-mcp-rs/env` со всеми переменными |
| [`deploy/caddy/Caddyfile`](../deploy/caddy/Caddyfile) | HTTPS, маршруты, ограничение секретного пути по адресам Anthropic, ссылки выгрузок `/x/` |
| [`deploy/deploy.sh`](../deploy/deploy.sh) | Доставка бинарника на VPS, перезапуск, проверка, откат |
| [`.github/workflows/ci.yml`](../.github/workflows/ci.yml) | CI: форматирование, clippy, тесты, cargo-deny |
| [`.github/workflows/release.yml`](../.github/workflows/release.yml) | Выпуск по тегу: статический бинарник под musl и контрольная сумма |
| [`deny.toml`](../deny.toml) | Разрешённые лицензии, запреты, источники, исключения по уязвимостям |

## 1. Схема

```text
Claude Code ──── https://ДОМЕН/mcp, Bearer ─────────┐
claude.ai, Desktop, телефон                          │
  └─ из облака Anthropic ─ https://ДОМЕН/c/СЕКРЕТ/mcp ┤
человек, браузер ─ https://ДОМЕН/x/ТОКЕН/файл ────────┤
                                                     ▼
                                    Caddy :443 (HTTPS, маршруты, диапазоны Anthropic)
                                                     │ http://127.0.0.1:8787
                                                     ▼
                                    sudact-mcp-rs (systemd, DynamicUser)
                                      └─ /var/lib/sudact-mcp-rs (SQLite, выгрузки)
                                                     │ 1 запрос/с, очередь
                                                     ▼
                                                 sudact.ru
```

Локальный режим (`--transport stdio`) обходится без VPS, Caddy и авторизации — раздел 8.3.

## 2. Требования к VPS

| Что | Требование |
|---|---|
| Размещение | Россия (решение № 5 в `architecture.md`, раздел 17): к sudact — напрямую |
| Система | Linux x86-64 с systemd 249 и новее: Ubuntu 22.04+, Debian 12+. Бинарник статический, версия glibc не важна |
| Ресурсы | 1 vCPU, 1 ГБ памяти (служба ограничена 512 МБ), 2 ГБ диска под кэш, выгрузки и журналы |
| Сеть | Публичный IPv4; входящие 443 и 80 (выпуск сертификата и перенаправление на HTTPS); исходящие 443 к `sudact.ru` и к удостоверяющему центру Caddy |
| Пакеты | `ca-certificates` (TLS к sudact проверяется по системному хранилищу), `curl` (проверки `deploy.sh`), `caddy`, по желанию `sqlite3` (резервные копии) |
| Время | Синхронизировано (`systemd-timesyncd` или `chrony`): от него зависят TLS и суточный потолок запросов (сутки — по UTC) |

Перед установкой — одна проверка доступности sudact с самого VPS (раздел 13, пункт 1):

```sh
curl -sS -o /dev/null -w '%{http_code} %{time_total}s\n' https://sudact.ru/regular/
```

## 3. DNS

- Запись **`A`** (IPv4) для домена сервера обязательна: клиенты Claude ходят из облака Anthropic только по IPv4 (`research.md`, 5.1).
- Запись `AAAA` не нужна. Если она есть, сервер обязан отвечать и по IPv6: Claude Code на машине пользователя может прийти по нему. Секретный путь из облака Anthropic всё равно приходит по IPv4.
- Одно имя на всё: перенаправлений между именами нет (при них клиент теряет заголовок `Authorization`). Это же имя — в `SUDACT_DOMAIN` у Caddy и в `SUDACT_PUBLIC_HOSTS` у сервера.

## 4. Первая установка

1. **DNS** — раздел 3; дождаться, пока запись `A` разойдётся.
2. **Caddy** — раздел 5.
3. **Секреты** — раздел 7: токен для Claude Code и секрет пути для claude.ai.
4. **Бинарник, unit-файлы и `/etc/sudact-mcp-rs/env`** — с рабочей машины:

   ```sh
   DEPLOY_HOST=vps.example.ru INSTALL_UNITS=1 RELEASE=latest deploy/deploy.sh
   ```

   Первый запуск создаёт `/etc/sudact-mcp-rs/env` из образца и останавливается. Заполнить его на VPS (`SUDACT_PUBLIC_HOSTS`, `SUDACT_TOKEN_HASHES`, `SUDACT_SECRET_PATH`; раздел 6) и запустить ту же команду ещё раз. Без `RELEASE` бинарник собирается локально (раздел 12.3).

   То же вручную, на VPS:

   ```sh
   install -m 0755 sudact-mcp-rs /usr/local/bin/
   install -m 0644 sudact-mcp-rs.service sudact-mcp-rs-canary.service sudact-mcp-rs-canary.timer /etc/systemd/system/
   install -d -m 0700 /etc/sudact-mcp-rs
   install -m 0600 env.example /etc/sudact-mcp-rs/env    # и заполнить
   systemctl daemon-reload
   systemctl enable --now sudact-mcp-rs.service sudact-mcp-rs-canary.timer
   ```

5. **Проверка** с VPS и снаружи:

   ```sh
   curl -s http://127.0.0.1:8787/healthz              # ok
   curl -s http://127.0.0.1:8787/readyz               # состояние выключателя и хранилища
   curl -s -o /dev/null -w '%{http_code}\n' -X POST https://ДОМЕН/mcp             # 401: нет токена
   curl -s -o /dev/null -w '%{http_code}\n' -X POST https://ДОМЕН/c/0000/mcp      # 403: не из облака Anthropic
   curl -s -o /dev/null -w '%{http_code}\n' https://ДОМЕН/x/0000/README.md       # 404: нет такой выгрузки
   curl -s -o /dev/null -w '%{http_code}\n' https://ДОМЕН/healthz                 # 404: служебное наружу не отдаётся
   ```

6. **Клиенты** — раздел 8; **канарейка** — `systemctl start sudact-mcp-rs-canary`, раздел 9.

## 5. Caddy

Установка — из официального репозитория Caddy (в Ubuntu 24.04 есть пакет `caddy` версии 2.6; конфигурация с ним работает, но лучше свежая версия). Затем:

```sh
install -m 0644 deploy/caddy/Caddyfile /etc/caddy/Caddyfile
systemctl edit caddy        # добавить строки:
#   [Service]
#   Environment=SUDACT_DOMAIN=mcp.example.ru
caddy validate --config /etc/caddy/Caddyfile --adapter caddyfile   # с той же переменной в окружении
systemctl restart caddy
```

Вместо переменной можно вписать домен прямо в первую строку блока сайта.

Что делает конфигурация:

| Адрес | Поведение |
|---|---|
| `/mcp` | Проксируется в приложение. Токен проверяет само приложение: без него — 401 |
| `/c/*` из `160.79.104.0/21`, `153.61.208.0/20` | Проксируется. Секрет пути проверяет приложение: чужой — 404, тот же ответ, что у любого несуществующего адреса (по нему не видно, включён ли вход) |
| `/c/*` с других адресов | 403 |
| `/x/*` с любых адресов | Проксируется: ссылки выгрузок `sudact_export` открывает человек в браузере, поэтому ограничения по диапазонам Anthropic нет. Токен и срок проверяет приложение; Caddy добавляет `X-Robots-Tag: noindex` и `Cache-Control: private, no-store` |
| `/healthz`, `/readyz`, всё остальное | 404. Служебные адреса проверяются с самого VPS по `http://127.0.0.1:8787` |

Подробности:

- **Без буферизации.** `flush_interval -1`: поток SSE уходит клиенту сразу. Служебные сообщения потока идут каждые 15 секунд, поэтому простой соединения не наступает. Тайм-ауты чтения ответа — 330 секунд: больше пяти минут простоя, после которых Claude Code обрывает вызов сам.
- **Первый байт ответа — не позже чем через секунду**, в том числе у долгого вызова инструмента от клиента ревизии `2026-07-28` без `progressToken`. SDK MCP (`rmcp` 3.12) на этом пути отдаёт заголовки только с первым сообщением обработчика — то есть с результатом, через десятки секунд. Поэтому сервер, если ответ не готов за секунду, сам открывает поток: `200`, `text/event-stream`, комментарий SSE сразу и затем каждые 15 секунд, а результат приходит событием в том же потоке. Быстрые ответы, в том числе ошибки протокола со своим кодом (400, 404), не меняются. Любому прокси между клиентом и сервером (в том числе ретранслятору, раздел 8.4) достаточно тайм-аута простоя больше 15 секунд.
- **Заголовки** `Authorization`, `MCP-Protocol-Version`, `Mcp-Method`, `Mcp-Name` и `Host` передаются приложению как есть. SDK MCP сверяет `Host` с `SUDACT_PUBLIC_HOSTS` и на чужое имя отвечает 403 — поэтому имя в этой переменной обязательно.
- **Диапазоны Anthropic** проверяются по адресу самого соединения (`remote_ip`): Caddy стоит первым, `X-Forwarded-For` не учитывается. Диапазоны берутся со страницы [IP addresses](https://platform.claude.com/docs/en/api/ip-addresses); если Anthropic их изменит, новые задаются переменной `SUDACT_CLAUDE_RANGES` (через пробел) без правки файла.
- **Тело запроса** — не больше 1 МБ.
- **Журнала доступа нет**: в нём оказались бы секретный путь и токены ссылок выгрузок. Журнал ошибок Caddy при сбое приложения пишет адрес запроса, в том числе секретный — это ещё одна причина не выносить `journalctl -u caddy` за пределы VPS.
- **Ограничение частоты** по адресу клиента возможно только со сборкой Caddy, в которую входит модуль [`caddy-ratelimit`](https://github.com/mholt/caddy-ratelimit) (`xcaddy build --with github.com/mholt/caddy-ratelimit`). Блоки для него в `Caddyfile` закомментированы; со стандартной сборкой они должны оставаться такими. Токены длиной 256 бит перебором не подбираются, так что это вторая линия защиты, а не первая.

## 6. systemd и переменные окружения

### 6.1. Служба

- Пользователь создаётся systemd на время работы (`DynamicUser=yes`, имя `sudact-mcp-rs`); в `/etc/passwd` его нет.
- Каталог данных — `StateDirectory=sudact-mcp-rs`: снаружи виден как `/var/lib/sudact-mcp-rs` (ссылка на `/var/lib/private/sudact-mcp-rs`), права 0700.
- Файловая система для процесса только для чтения, кроме каталога данных; домашние каталоги, устройства, модули ядра, лишние системные вызовы и семейства сокетов закрыты. `systemd-analyze security sudact-mcp-rs` даёт оценку 1,2 из 10 (меньше — лучше); незакрытым остаётся только то, без чего сервер не работает: сеть.
- Память ограничена 512 МБ; при сбое служба перезапускается через 5 секунд.

Обычные команды:

```sh
systemctl status sudact-mcp-rs
systemctl restart sudact-mcp-rs                 # после правки /etc/sudact-mcp-rs/env
journalctl -u sudact-mcp-rs -f
systemd-analyze security sudact-mcp-rs
```

Свои изменения — дополнением `systemctl edit sudact-mcp-rs`, а не правкой unit-файла (его перезапишет `deploy.sh` с `INSTALL_UNITS=1`). Например, свой текст `instructions` (`casuslegal-synergy.md`, 3.7):

```sh
install -m 0600 instructions.md /etc/sudact-mcp-rs/instructions.md
systemctl edit sudact-mcp-rs
```

```ini
[Service]
LoadCredential=instructions:/etc/sudact-mcp-rs/instructions.md
ExecStart=
ExecStart=/usr/local/bin/sudact-mcp-rs serve --transport http --listen 127.0.0.1:8787 --data-dir ${STATE_DIRECTORY} --instructions-file ${CREDENTIALS_DIRECTORY}/instructions
```

Пользователь службы сам не может прочитать ничего в `/etc/sudact-mcp-rs`: каталог закрыт (root, 0700), а у службы нет ни одной привилегии (`CapabilityBoundingSet=` пуст). Поэтому файл передаётся через `LoadCredential=`: systemd читает его от root до сброса привилегий и кладёт копию, доступную только службе, в `$CREDENTIALS_DIRECTORY` (`/run/credentials/sudact-mcp-rs.service/`). Файл остаётся root:root 0600; права каталога не меняются. Указать в `--instructions-file` сам путь `/etc/sudact-mcp-rs/instructions.md` нельзя: служба не запустится (`Permission denied`) и будет перезапускаться каждые 5 секунд. После правки файла — `systemctl restart sudact-mcp-rs`: копия обновляется при запуске.

Так же передаются свои справочники фильтров: `LoadCredential=dicts:/etc/sudact-mcp-rs/sudact_dicts.json` и флаг `--dicts-file ${CREDENTIALS_DIRECTORY}/dicts` в той же строке `ExecStart`. Переменные `SUDACT_INSTRUCTIONS_FILE` и `SUDACT_DICTS_FILE` в `/etc/sudact-mcp-rs/env` не задаются: файл по этому пути служба открывает сама, после сброса привилегий, и путь в `/etc/sudact-mcp-rs` даст тот же отказ; кроме того, `env` общий с канарейкой, у которой своих `LoadCredential=` нет.

### 6.2. Переменные

Все переменные с пояснениями — в [`deploy/systemd/env.example`](../deploy/systemd/env.example). Флаг командной строки сильнее переменной: адрес и каталог данных заданы в `ExecStart` и через `env` не меняются.

| Переменная | По умолчанию | Назначение |
|---|---|---|
| `SUDACT_PUBLIC_HOSTS` | — | Публичные имена сервера через запятую. **Обязательна** для HTTP |
| `SUDACT_TOKEN_HASHES` | — | SHA-256 Bearer-токенов через запятую. Без неё `/mcp` выключен |
| `SUDACT_SECRET_PATH` | — | Секрет пути `/c/<секрет>/mcp`, 64 hex-символа. Без неё путь выключен |
| `SUDACT_PROFILE` | `none` | Профиль соседства: `none`, `casuslegal`, `consultant` |
| `SUDACT_TOOLS` | `core,stats,service` | Группы инструментов. Без `stats` не публикуются и промпты `stats`, `rare`, и скилл `sudact-stats`; выключенные инструменты перечисляются в конце `instructions` |
| `SUDACT_LISTEN` | `127.0.0.1:8787` | Адрес HTTP (в службе задан флагом) |
| `SUDACT_DATA_DIR` | — | Каталог данных (в службе задан флагом); без него — хранилище в памяти |
| `SUDACT_UPSTREAM_PROXY` | — | Прокси к sudact, если сайт заблокирует адрес VPS |
| `SUDACT_USER_AGENT` | `sudact-mcp-rs/<версия> (+https://github.com/strigov/sudact-mcp-rs)` | User-Agent для sudact |
| `SUDACT_RATE_PER_SEC` | `1` | Средняя частота запросов к sudact |
| `SUDACT_DAILY_CAP` | `3000` | Суточный потолок запросов |
| `SUDACT_JOB_MAX_REQUESTS` | `300` | Предел запросов на задание сбора выборки |
| `SUDACT_STRUCTURED_OUTPUT` | `false` | Отдавать `structuredContent` и `outputSchema`. Выключено: Claude Code при `structuredContent` показывает модели только его JSON, почти вдвое длиннее текста (`research.md`, 5.4) |
| `SUDACT_EXPORT_DIR` | `./sudact-export` (в образце — `/var/lib/sudact-mcp-rs/exports`) | Каталог выгрузок `sudact_export`. У службы — только внутри каталога данных: остальное для неё только для чтения |
| `SUDACT_PUBLIC_URL` | `https://` + первое имя `SUDACT_PUBLIC_HOSTS` | Начало ссылок на выгрузки `…/x/<токен>/<файл>`; при ретрансляторе — его имя (раздел 8.4) |
| `SUDACT_EXPORT_TTL_HOURS` | `24` | Срок жизни выгрузки по ссылке, часов |
| `SUDACT_LOG_FORMAT` | `text` (в образце — `json`) | Формат журнала |
| `RUST_LOG` | `info` | Подробность журнала |

## 7. Доступ: токены и секретный путь

### 7.1. Bearer-токен для Claude Code

Токен — 32 случайных байта. На сервере хранится только его SHA-256; сам токен знает только клиент.

```sh
TOKEN=$(openssl rand -hex 32)
printf %s "$TOKEN" | sudact-mcp-rs hash-token      # или: printf %s "$TOKEN" | sha256sum | cut -d' ' -f1
```

Хэш — в `SUDACT_TOKEN_HASHES` (несколько — через запятую), затем `systemctl restart sudact-mcp-rs`. Токен передаётся через стандартный ввод, а не аргументом: так он не попадает ни в историю оболочки, ни в список процессов. Лучше заводить по токену на устройство: отзыв одного не задевает остальные.

Сравнение идёт за постоянное время; токены в строке запроса не принимаются.

### 7.2. Секретный путь для claude.ai, Desktop и телефона

Веб-версия передаёт заголовки с токеном только ограниченному кругу организаций (`research.md`, 5.1), поэтому для неё — секретный адрес:

```sh
openssl rand -hex 32        # → SUDACT_SECRET_PATH
```

Адрес коннектора: `https://ДОМЕН/c/<секрет>/mcp`. Честно о защите (`architecture.md`, 12.2): ограничение по диапазонам Anthropic не отличает одного пользователя Claude от другого, защищает только тайна адреса. Ущерб от утечки ограничен: данные открытые, чужих запросов посторонний не увидит, а квоту запросов к sudact держат общая очередь и суточный потолок.

## 8. Подключение клиентов

### 8.1. Claude Code по сети

```sh
claude mcp add --transport http sudact https://ДОМЕН/mcp --header "Authorization: Bearer ТОКЕН"
```

С `--scope user` сервер доступен во всех проектах. Свой заголовок `Authorization` отключает в Claude Code вход через OAuth — так и нужно. Проверка: `claude mcp list`, внутри сессии — `/mcp`.

### 8.2. claude.ai, Desktop, телефон

Настройки → Коннекторы → «Добавить свой коннектор» (Settings → Connectors → Add custom connector) → адрес `https://ДОМЕН/c/<секрет>/mcp`, без авторизации. Коннектор, добавленный в веб-версии или Desktop, появляется на телефоне при следующем входе. Настройки коннектора после добавления не меняются: после смены секрета (раздел 11) коннектор удаляют и добавляют заново.

Если коннектор не подключается — сначала проверить, доходят ли запросы из облака Anthropic до VPS (раздел 13, пункт 2); при необходимости поставить ретранслятор (раздел 8.4).

### 8.3. Локально, через stdio

```sh
claude mcp add sudact -- sudact-mcp-rs serve --transport stdio
```

Авторизация не нужна. Без `--data-dir` хранилище живёт в памяти; чтобы кэш актов и справочник судов переживали перезапуск, добавьте `--data-dir ~/.local/share/sudact-mcp-rs`. Запросы к sudact в этом режиме идут с адреса пользователя, и пределы частоты действуют только внутри этого процесса.

Процесс завершается, когда клиент закрывает стандартный ввод, а также по SIGTERM или Ctrl+C — сразу, даже если ввод ещё открыт; повторный сигнал — выход без ожидания фоновых работ.

Профиль соседства задаётся так же, флагом или переменной: `--profile casuslegal`, если рядом подключён CasusLegal (`casuslegal-synergy.md`, 3.7).

**Выгрузки по stdio.** `sudact_export` пишет файлы в `--export-dir` (`SUDACT_EXPORT_DIR`), по умолчанию `./sudact-export` в рабочем каталоге сервера. Claude Code запускает сервер в папке проекта, поэтому выгрузка оказывается рядом с остальными файлами проекта: модель читает акты по одному, ищет по ним и раздаёт подагентам по файлу, не загружая тексты в разговор. Ссылок и маршрута `/x/` в этом режиме нет. Чтобы выгрузки не попадали в репозиторий проекта, добавьте `sudact-export/` в его `.gitignore` или задайте общий каталог:

```sh
claude mcp add sudact -- sudact-mcp-rs serve --transport stdio --export-dir ~/sudact-export
```

Без MCP — та же выгрузка из командной строки: `sudact-mcp-rs export … --out DIR` (параметры — `sudact-mcp-rs export --help`).

### 8.4. Ретранслятор

Нужен, если облако Anthropic не достаёт до российского адреса (`architecture.md`, 12.1). Схема: публичное имя указывает на зарубежный сервер с Caddy, тот пересылает запросы на VPS. У VPS своё имя для сертификата.

```text
claude.ai ─► mcp.example.com (ретранслятор, за рубежом) ─► origin.example.ru (VPS) ─► 127.0.0.1:8787
```

На ретрансляторе — Caddy с тем же ограничением секретного пути; `SUDACT_DOMAIN` — публичное имя, `SUDACT_ORIGIN` — имя VPS:

```caddyfile
(to_origin) {
	reverse_proxy https://{$SUDACT_ORIGIN} {
		header_up Host {$SUDACT_ORIGIN}
		flush_interval -1
		transport http {
			response_header_timeout 330s
			read_timeout 330s
			write_timeout 330s
		}
	}
}

{$SUDACT_DOMAIN} {
	request_body {
		max_size 1MB
	}
	handle /mcp {
		import to_origin
	}
	@from_claude_cloud {
		path /c/*
		remote_ip 160.79.104.0/21 153.61.208.0/20
	}
	handle @from_claude_cloud {
		import to_origin
	}
	handle /c/* {
		respond 403
	}
	handle /x/* {
		import to_origin
	}
	handle {
		respond 404
	}
}
```

На VPS:

- в окружении Caddy `SUDACT_DOMAIN=origin.example.ru` и `SUDACT_CLAUDE_RANGES=<IPv4 ретранслятора>/32` — секретный путь принимается только от ретранслятора;
- в `/etc/sudact-mcp-rs/env` `SUDACT_PUBLIC_HOSTS=origin.example.ru`: ретранслятор передаёт этот `Host`;
- там же `SUDACT_PUBLIC_URL=https://mcp.example.com`, если ссылки выгрузок должны вести через ретранслятор; без неё они ведут прямо на `https://origin.example.ru/x/…` — это тоже работает, если человек достаёт до VPS.

Если ретранслятор не на Caddy (например, nginx), буферизация ответа на нём выключается (`proxy_buffering off`), а тайм-аут чтения ответа должен быть больше 15 секунд — периода служебных сообщений потока (раздел 5); с запасом — как здесь, 330 секунд.

Ретранслятор расшифровывает трафик, поэтому это должен быть свой сервер. Claude Code может по-прежнему ходить на VPS напрямую, по `https://origin.example.ru/mcp`.

### 8.5. Расход контекста

Замеры в Claude Code 2.1.334 (`research.md`, 5.4): с поиском инструментов, как в Claude Code по умолчанию, сервер стоит около 1 тыс. токенов до первого вызова; со всеми определениями сразу — около 10,5 тыс. Всеми определениями сразу, вероятно, работают claude.ai, Desktop и телефон. Что из этого следует:

- **Claude Code:** поиск инструментов не выключать (`ENABLE_TOOL_SEARCH`); группы оставить все.
- **Чат-клиенты:** группа `stats` — примерно 40 % определений (оценка по длине описаний и числу параметров). Если выборки и поиск редких решений с телефона и из claude.ai не нужны — `SUDACT_TOOLS=core,service`. Группы задаются на весь сервер, в том числе для Claude Code по сети; выборки тогда можно вести локально по stdio (раздел 8.3), где к тому же выгрузки ложатся файлами в папку проекта.
- **`SUDACT_STRUCTURED_OUTPUT`** оставить выключенным: иначе Claude Code получает вместо текстового блока более длинный JSON.
- Тексты актов — основной расход в работе. По умолчанию акт читается в виде «шапка и резолютив»; много актов — `sudact_export`: по stdio — файлы, по HTTP — ссылка для человека (модель claude.ai её не скачает).

## 9. Канарейка

Раз в сутки таймер запускает `sudact-mcp-rs doctor --record`: один известный поиск и чтение одного известного акта (`architecture.md`, 13). Результат пишется в базу и виден в `sudact_status` с любого клиента, в том числе с телефона; провал — ненулевой код выхода и состояние `failed` у службы канарейки. Время запуска — с 05:00 до 07:00 по часам сервера (случайная задержка, постоянная для машины). Канарейка работает на VPS, а не в CI: с адресов CI сайт может быть недоступен, а проверять нужно именно адрес сервера. Стоит она несколько запросов в сутки.

```sh
systemctl list-timers sudact-mcp-rs-canary.timer
systemctl start sudact-mcp-rs-canary                 # запустить сейчас
journalctl -u sudact-mcp-rs-canary -n 50
systemctl --failed                                   # провал виден здесь
sudact-mcp-rs doctor                                 # ручная проверка без записи в базу
```

`doctor --record` без `--data-dir` не запускается: результат записался бы в хранилище в памяти и пропал. Ручной запуск с записью — только с каталогом данных службы, лучше через саму службу канарейки (`systemctl start`).

Чтобы получать оповещение о провале, добавьте к службе канарейки `OnFailure=` с вашей службой уведомлений (`systemctl edit sudact-mcp-rs-canary`).

## 10. Журналы

```sh
journalctl -u sudact-mcp-rs -f
journalctl -u sudact-mcp-rs -o cat --since today | jq -c 'select(.level != "INFO")'
```

- Формат JSON (`SUDACT_LOG_FORMAT=json`), пишется в journald.
- В журнале: инструмент, раздел, класс ответа sudact (`ok`, `empty`, `incomplete`, `landing`, `blocked`, `mismatch`), путь поиска, время, попадание в кэш.
- **Параметров запросов в журнале нет — намеренно**: ни текста поиска, ни его хэша, ни пути ссылки выгрузки `/x/<токен>/…` (`architecture.md`, 7 и 12.3). Поэтому `RUST_LOG` не поднимается выше `info` для чужих крейтов: отладочный журнал HTTP-клиента может содержать адреса запросов к sudact вместе с текстом поиска. Если нужна отладка — только для самого сервера и ненадолго: `RUST_LOG=info,sudact_mcp=debug`.
- Капча и блокировки видны как класс `blocked`; о них — раздел 15.
- Срок хранения журналов — настройкой journald (`SystemMaxUse=`, `MaxRetentionSec=` в `/etc/systemd/journald.conf`).

## 11. Смена токенов и секрета

Когда: утечка, потерянное или отданное устройство, уход человека; без повода — раз в год.

**Токен** (без перерыва в работе):

1. Новый токен и его хэш — раздел 7.1. Хэш дописать в `SUDACT_TOKEN_HASHES` через запятую, `systemctl restart sudact-mcp-rs`.
2. На клиенте: `claude mcp remove sudact`, затем `claude mcp add …` с новым токеном.
3. Старый хэш убрать из `SUDACT_TOKEN_HASHES`, снова `systemctl restart sudact-mcp-rs`.

**Секрет пути**: новый `openssl rand -hex 32` в `SUDACT_SECRET_PATH`, `systemctl restart sudact-mcp-rs`, затем в claude.ai удалить коннектор и добавить заново с новым адресом. Старый адрес перестаёт работать сразу после перезапуска. Если утёк журнал Caddy — секрет тоже меняется (раздел 5).

## 12. Обновление, откат, сборка

### 12.1. Обновление

```sh
DEPLOY_HOST=vps.example.ru RELEASE=v0.2.0 deploy/deploy.sh     # выпуск с GitHub, сумма сверяется
DEPLOY_HOST=vps.example.ru deploy/deploy.sh                     # локальная сборка под musl
DEPLOY_HOST=vps.example.ru BINARY=./sudact-mcp-rs deploy/deploy.sh
```

Сценарий копирует бинарник по `scp`, сверяет контрольную сумму на VPS, кладёт файл рядом с `/usr/local/bin/sudact-mcp-rs` и переименовывает поверх (замена атомарна), сохраняет прежний как `sudact-mcp-rs.prev`, перезапускает службу и ждёт ответа `/healthz` до 30 секунд — через ssh, с самого VPS. Не дождался — показывает хвост журнала и возвращает прежний бинарник (`AUTO_ROLLBACK=0` отключает возврат). `/readyz` выводится для сведения: разомкнутый выключатель — состояние источника, а не повод для отката.

Параметры: `DEPLOY_HOST` (обязательно), `DEPLOY_USER` (по умолчанию `root`; другой пользователь — с `sudo` без пароля), `DEPLOY_PORT`, `DEPLOY_SSH_OPTS`, `BINARY`, `RELEASE`, `INSTALL_UNITS=1` (обновить unit-файлы), `HEALTH_URL`. Полный список — `deploy/deploy.sh --help`.

### 12.2. Откат

```sh
DEPLOY_HOST=vps.example.ru deploy/deploy.sh rollback
```

Возвращает `sudact-mcp-rs.prev` и перезапускает службу. Хранится одна предыдущая версия; откатиться дальше — `RELEASE=<старый тег>`. Если в примечаниях к выпуску сказано, что сменилась схема базы, перед обновлением делается резервная копия (раздел 14): старый бинарник может не открыть базу новой схемы. Кэш и справочник судов в крайнем случае восстанавливаются сами, если удалить файл базы.

### 12.3. Сборка и выпуск

- **CI** (`ci.yml`) на каждый пуш в `main`, на пул-реквест и раз в неделю по расписанию: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo deny check`. Версия Rust закреплена в файле (1.97.0) и поднимается отдельным коммитом. Новая уязвимость в зависимостях не блокирует пул-реквест, но роняет CI на `main` и по расписанию.
- **`deny.toml`**: разрешены MIT, Apache-2.0, ISC, BSD-3-Clause, Unicode-3.0, MPL-2.0, Zlib — ровно то, что встречается в дереве (проверено `cargo metadata` и `cargo deny` 0.22.2). Новая лицензия роняет CI: её читают и добавляют осознанно. OpenSSL и `native-tls` запрещены: статическая сборка держится на rustls. Исключения по уязвимостям — только с номером и причиной; сейчас одно — `RUSTSEC-2026-0543` (chrono не сопровождается; уязвимости нет, крейт приходит через `rmcp` и `schemars`).
- **Выпуск** (`release.yml`): тег `vX.Y.Z`, совпадающий с версией в `Cargo.toml`, — `git tag v0.2.0 && git push origin v0.2.0`. Собирается статический бинарник, проверяется отсутствие загрузчика, считается SHA-256; выпуск получает файлы `sudact-mcp-rs-x86_64-unknown-linux-musl` и `….sha256`. Тег с дефисом (`v0.2.0-rc.1`) даёт предварительный выпуск.

**Статическая сборка под musl** (открытый вопрос 7 из `research.md`, раздел 8) проверена 1 декабря 2026 на Ubuntu 24.04, Rust 1.97.0:

```sh
rustup target add x86_64-unknown-linux-musl
sudo apt-get install -y musl-tools          # musl-gcc для C-кода: SQLite (bundled) и aws-lc (rustls)
cargo build --release --locked --target x86_64-unknown-linux-musl
```

| Проверка | Результат |
|---|---|
| Сборка всех зависимостей | Проходит: `libsqlite3-sys` (bundled) и `aws-lc-sys` компилируются `musl-gcc`, который `cc` выбирает сам; `cmake` и OpenSSL не нужны. 2,5 минуты на двух потоках с нуля |
| Бинарник-заглушка проекта | 425 КБ; `file`: `ELF 64-bit LSB pie executable, x86-64, static-pie linked, stripped`; `ldd`: `statically linked` |
| Пробный бинарник со всем стеком (SQLite в файле с WAL, axum и reqwest по петле, TLS-рукопожатие rustls с aws-lc, разбор HTML, gzip, DNS) | 10 МБ, `static-pie linked`, загрузчика (`PT_INTERP`) нет; всё отработало, SQLite 3.54.1 |
| `strip` поверх `strip = true` из профиля | Безвреден, бинарник работает |

Собирать под musl на macOS не нужно: берите выпуск (`RELEASE=…`) или собирайте на Linux.

## 13. Нулевой этап: что ещё не проверено

Открытые вопросы `research.md` (раздел 8) и `architecture.md` (раздел 16), которые закрываются только на VPS или в живом клиенте:

- [ ] **Доступность в обе стороны.** sudact отвечает адресу VPS (`curl` из раздела 2, затем `sudact-mcp-rs doctor`); облако Anthropic достаёт до VPS (коннектор в claude.ai и вызов `sudact_status`; в журнале службы виден запрос). Если второе не так — ретранслятор, раздел 8.4; если первое — `SUDACT_UPSTREAM_PROXY`.
- [ ] **Обрывы соединения через 11 секунд** (6 из 31 запроса при исследовании). С VPS: несколько одиночных запросов к `https://sudact.ru/arbitral/` с паузой, `curl -w '%{time_total}'`; в журнале службы — ошибки соединения в первые недели. Выяснить, сайт это или прокси среды исследования.
- [ ] **Страница капчи.** При первом появлении (класс `blocked` в журнале) снять её командой `capture-fixtures` в `tests/fixtures/` для тестов разбора и убедиться, что выключатель встал на паузу.
- [ ] **Блок «документы по делу»** на странице акта: найти дело с несколькими актами, снять страницу, проверить разбор `related` и полноту блока.
- [ ] **Что claude.ai передаёт модели**: `instructions`, `structuredContent`, уведомления о ходе выполнения, `resource_link`; загружает ли все определения сразу (раздел 8.5). Подключить коннектор и спросить модель, что она видит в описании сервера и в ответе инструмента. В Claude Code проверено (`research.md`, 5.4).
- [ ] **Ссылка выгрузки с телефона**: вызвать `sudact_export` в claude.ai, открыть ссылку на телефоне, скачать `bundle.zip`.
- [ ] **Арбитражный раздел**: форма снята при реализации (`arbitral_landing.html`), поиск в разделе проверить с VPS.
- [x] **Сборка под musl** — раздел 12.3.

## 14. Резервные копии

Что лежит в каталоге данных (`/var/lib/sudact-mcp-rs`): файл SQLite `sudact.sqlite3`, его журнал WAL и каталог выгрузок `exports/`.

| Таблицы | Ценность |
|---|---|
| `courts` — справочник названий судов | Единственное, что копится само и не восстанавливается быстро |
| `documents` — кэш актов | Восстанавливается с сайта; 30 дней |
| `jobs` и связанные — незавершённые задания | Живут до 24 часов после завершения |
| `meta` | Версия схемы, дата справочников, результат канарейки |
| `exports/` — выгрузки `sudact_export` | Не нужна: живут 24 часа; в копию не берутся |

Копия на ходу, без остановки службы (нужен пакет `sqlite3`; SQLite сам согласует копию с журналом WAL):

```sh
DB=/var/lib/sudact-mcp-rs/sudact.sqlite3
install -d -m 0700 /root/backup
sqlite3 "$DB" ".backup '/root/backup/sudact-$(date +%F).sqlite'"
```

Простой вариант без `sqlite3`: `systemctl stop sudact-mcp-rs`, скопировать каталог целиком (`cp -a /var/lib/private/sudact-mcp-rs …`; `exports/` в копии можно удалить), `systemctl start sudact-mcp-rs`.

Восстановление: `systemctl stop sudact-mcp-rs`, скопировать файл на место прежнего, отдать его пользователю службы — `chown --reference=/var/lib/private/sudact-mcp-rs <файл>` (systemd не меняет владельца файлов внутри каталога, если сам каталог уже его), удалить старые `-wal` и `-shm`, `systemctl start sudact-mcp-rs`.

В копии нет истории запросов (раздел 16), но есть параметры незавершённых заданий сбора выборки.

## 15. Бюджеты запросов к sudact

| Предел | По умолчанию | Переменная |
|---|---|---|
| Средняя частота | 1 запрос/с, всплеск до 5 подряд | `SUDACT_RATE_PER_SEC` |
| Суточный потолок на весь сервер | 3 000 (сутки по UTC) | `SUDACT_DAILY_CAP` |
| Запросов на одно задание сбора выборки | 300 | `SUDACT_JOB_MAX_REQUESTS` |

Пределы задаёт только владелец сервера: модель может уменьшить бюджет задания параметром `max_requests`, но не поднять. Меняются в `/etc/sudact-mcp-rs/env` с перезапуском службы. Начатые задания при перезапуске продолжаются с места остановки.

Когда менять (`architecture.md`, 5.2 и 5.7):

- **Частота.** Если за первые недели в журнале не было ни одного `blocked`, её можно поднять до 2. При первой же капче — вернуть 1.
- **Бюджет задания.** Больше 300 — только осознанно: режим дробления по регионам стоит тысячи запросов, а массовое листание выдачи — поведение робота, от которого `robots.txt` сайт закрыл. Суточный потолок поднимается вместе с ним.
- **Блокировка.** При капче или ответах 403/429 сервер сам останавливает запросы на 15 минут с удвоением до 4 часов; пока пауза, чтение из кэша работает. Состояние видно в `sudact_status` и `/readyz`. Если блокировка держится сутками — `SUDACT_UPSTREAM_PROXY`.

**Задания сбора выборки** смотрят и останавливают на VPS, от root, по базе службы:

```sh
sudact-mcp-rs jobs list --data-dir /var/lib/sudact-mcp-rs
sudact-mcp-rs jobs cancel <job_id> --data-dir /var/lib/sudact-mcp-rs     # работающая служба остановит задание
sudact-mcp-rs jobs delete <job_id> --data-dir /var/lib/sudact-mcp-rs     # удалить вместе с параметрами
```

Без `--data-dir` (или с каталогом, где нет `sudact.sqlite3`) команда откажет: хранилище в памяти пустое, и «заданий нет» или «не найдено» было бы ложью, а задание продолжало бы тратить запросы. `SUDACT_DATA_DIR` в оболочке root не задан — каталог службы указан только в её `ExecStart`.

## 15а. Выгрузки и диск

Выгрузки `sudact_export` по HTTP лежат в `SUDACT_EXPORT_DIR` (у службы — `/var/lib/sudact-mcp-rs/exports`) и удаляются через `SUDACT_EXPORT_TTL_HOURS` (24 часа). Оценка объёма: акт — 10–40 тыс. символов, в UTF-8 это 20–80 КБ; выгрузка по ссылкам (до 30 актов) — 1–3 МБ вместе с архивом `bundle.zip`, выгрузка задания (до 200 актов) — 5–20 МБ. Число новых актов в сутки ограничено суточным потолком запросов, повторные выгрузки берут акты из кэша, но место занимают заново.

```sh
du -sh /var/lib/sudact-mcp-rs/exports
find /var/lib/sudact-mcp-rs/exports -mindepth 1 -maxdepth 1 | wc -l    # число выгрузок
```

## 16. Приватность

- **Истории запросов нет.** Выдачи обычного поиска живут только в памяти процесса 30 минут; на диске — тексты актов по идентификатору (открытые данные, без запросов), названия судов и рабочее состояние заданий.
- **Задания удаляются целиком через 24 часа после завершения** — вместе с параметрами. Отчёт и строки выборки нужно забрать в этот срок.
- **Выгрузки живут 24 часа** (`SUDACT_EXPORT_TTL_HOURS`). Выгрузка по ссылкам и `doc_id` — только открытые акты; выгрузка задания несёт и его параметры (что искали) — тот же срок, что у задания. Ссылка `/x/<токен>/…` открывается без входа: кому её передали, тот и скачает (`architecture.md`, 12.2).
- **В журнале нет параметров запросов и путей выгрузок** (раздел 10), у Caddy нет журнала доступа (раздел 5). Телеметрии вовне нет.
- Кэш актов отключается настройкой сервера (`sudact-mcp-rs serve --help`).
- В резервных копиях — то же, что в базе (раздел 14); выгрузки в них не берутся.
