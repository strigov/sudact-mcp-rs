# Эталонные страницы sudact.ru, 1 декабря 2026

Сняты одиночными запросами с паузой не меньше двух секунд, только с адресов, не закрытых в `robots.txt`. Содержимое не изменялось. Назначение — тесты разбора.

| Файл | Адрес | Что это |
|---|---|---|
| `robots.txt` | `/robots.txt` | Правила для роботов |
| `regular_landing.html` | `/regular/` | Страница раздела: форма поиска, справочники, лента свежих актов (`ul.results2`) |
| `magistrate_landing.html` | `/magistrate/` | То же для мировых судей |
| `vsrf_landing.html` | `/vsrf/` | То же для Верховного суда |
| `regular_search_shell.html` | `/regular/doc/?regular-txt=снижение неустойки&regular-area=1011&regular-date_from=01.10.2025&regular-date_to=31.12.2025` | Страница поиска до загрузки выдачи: пустые контейнеры и вызов `getDocList` |
| `regular_doc_T13cdsfA411P.html` | `/regular/doc/T13cdsfA411P/` | Страница акта |
| `regular_judge_JrU1fRRNMwrt.html` | `/regular/judge/JrU1fRRNMwrt/` | Страница судьи: список актов и листание |
| `regular_judge_JrU1fRRNMwrt_page2.html` | `/regular/judge/JrU1fRRNMwrt/?regular-txt=регресс&page=2` | Вторая страница списка актов судьи |
| `regular_court_I2RANpIcphUR.html` | `/regular/court/I2RANpIcphUR/` | Страница суда: судьи и свежие акты |
| `autocomplete_regular_lawchunkinfo_333_gk.json` | `/autocomplete/regular/lawchunkinfo/?term=333 ГК` | Ответ автодополнения статьи закона |

Чего здесь нет: ответов `doc_ajax` (адрес закрыт в `robots.txt`, запросы к нему не делались), страницы арбитражного раздела (три попытки оборвались по соединению), страницы капчи.
