# Эталонные страницы sudact.ru, 1 декабря 2026

Сняты одиночными запросами с паузой не меньше двух секунд. Содержимое не изменялось. Назначение — тесты разбора.

Страницы с адресов, не закрытых в `robots.txt` (19 запросов):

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
| `arbitral_landing.html` | `/arbitral/` | Страница арбитражного раздела: форма (поле `arbitral-region` — 10 округов, инстанции нет), лента свежих актов. Снята при реализации 1 декабря 2026, одним запросом |
| `autocomplete_regular_lawchunkinfo_333_gk.json` | `/autocomplete/regular/lawchunkinfo/?term=333 ГК` | Ответ автодополнения статьи закона |

Ответы адреса поиска `doc_ajax` (сняты после решения владельца проекта считать диалоговый поиск действием пользователя; 12 запросов):

| Файл | Параметры | Что это |
|---|---|---|
| `doc_ajax_regular_status_new.json` | `regular-txt=регресс ОСАГО`, регион 1013, даты 01.07–30.09.2026 | Первый ответ: поиск принят, результата ещё нет |
| `doc_ajax_regular_empty.json` | те же | Поиск завершён, ничего не найдено: `content` непустой, в нём сообщение |
| `doc_ajax_regular_results_page1.json` | `regular-txt=снижение неустойки`, регион 1011, даты 01.10–31.12.2025 | Выдача, первая страница |
| `doc_ajax_regular_results_page2.json` | те же, `page=2` | Вторая страница |
| `doc_ajax_arbitral_case_number.json` | `arbitral-case_doc=А60-5533/2025` | Поиск по номеру дела в арбитражном разделе; карточки с «сутью спора» |
| `doc_ajax_regular_date_filter_ignored.json` | `regular-txt=неустойка`, статья «333 ГК РФ», регион 1013, даты 01.09–30.09.2026 | Сайт проигнорировал фильтр дат: в выдаче акты мая 2026 |

Чего здесь нет: страницы капчи, акта с блоком «документы по делу». Страница арбитражного раздела при исследовании не открылась (две попытки оборвались по соединению); при реализации она получена с первой попытки.
