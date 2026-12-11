# Аудит производительности — 22 октября 2026

Проверена версия `28ce2c4` и изменения в PR #452. Приоритет — время до полезных данных и объём ответов. Изменения не требуют новых зависимостей.

| Приоритет | Подтверждённая проблема | Исправление и проверка |
| --- | --- | --- |
| Высокий | Главная ждала профиль, историю и когорту через один `Promise.all`. Повторяющийся 503 дополнительного запроса мог скрывать готовый профиль неограниченно долго. | Профиль публикуется отдельно. История и когорта дополняют его по готовности. Тесты с управляемыми ответами проверяют задержку, отказ, ранние результаты, обновление кэша и отмену при переключении режима. |
| Высокий | Для трёх графиков главная скачивала также данные населения, оценки риска, другие показатели и прежние серии. | `view=home` возвращает только используемые поля и текущую серию трёх показателей. Обычный ответ API сохранён. Проверены совпадение всех отображаемых точек, идентичность игрока/режима/цикла, строгая проверка параметров и заголовки кэша. |
| Средний | Восемь одновременных промахов серверного кэша одного профиля создавали восемь одинаковых обращений к Tarkov API. | Существующий `singleFlight` объединяет совместимые запросы: в тесте 8 → 1. Режим, принудительное обновление и ожидаемая версия разделены; запросы со своим сигналом отмены остаются независимыми. Ошибка освобождает запись для повторной попытки. |
| Средний | Сравнение Arena с избранным обходило общий клиентский кэш профилей. | Используется существующий загрузчик с кэшем и объединением запросов. Отмена и обработка ошибок сохранены. |
| Низкий | Клиент главной отключал HTTP-кэш публичной конфигурации примера, хотя сервер уже задаёт короткий срок хранения. | Убрано клиентское `no-store`; используется существующая политика `max-age=30, s-maxage=60`. |

## Измерения

Компактный ответ проверен на сохранённом публичном примере: seasonal, AID 5869253, цикл `kord-breach-s1`. Размер — UTF-8 JSON; ответ обработан существующим `compressedJsonResponse()` с `Accept-Encoding: br`.

| Величина | До | После |
| --- | ---: | ---: |
| JSON истории | 395 377 байт | 1 739 байт |
| Тело ответа после серверного кодирования | 49 466 байт, Brotli | 1 739 байт, identity |
| Обращения upstream при восьми совместимых параллельных запросах | 8 | 1 |

Сокращение тела ответа в этом примере — **96,5%**. Маленький ответ не достигает существующего порога сжатия. Это один пример, а не распределение производственных ответов. SHA-256 сохранённого файла примеров: `3bd1ef688031d994063c799db0c829580b65574b5de37529406adc09d9c1591c`.

Размер начальных скриптов проверен в двух production-сборках на одной машине, Node 24.19.0 / Next 16.3.8, через `next start`. Учтены уникальные `script src` из HTML; `nomodule` исключён. Gzip рассчитан для каждого файла отдельно средствами Node, это не замер переданных браузеру байтов.

| Маршрут | JS до, байт | JS после, байт | Суммарный gzip до → после |
| --- | ---: | ---: | ---: |
| `/` | 886 767 | 886 479 | 258 617 → 258 557 |
| `/player/regular/8008486` | 1 017 301 | 1 017 297 | 295 813 → 295 805 |
| `/player/pve/8008486` | 1 017 301 | 1 017 297 | 295 813 → 295 805 |
| `/player/arena/8008486` | 1 017 301 | 1 017 297 | 295 813 → 295 805 |
| `/population/regular` | 877 529 | 877 529 | 254 435 → 254 435 |
| `/compare` | 903 374 | 903 374 | 263 913 → 263 901 |

Начальный JavaScript практически не изменился. Экспериментальное разбиение компонентов увеличивало код профилей; эти границы удалены. Измерение не включает предварительную загрузку ссылок, дополнительные запросы после гидратации и выполнение кода в браузере.

В итоговой сборке главная ссылается на четыре CSS-файла: 216 929 байт суммарно, расчётный gzip — 39 351 байт. Изображение hero уже обрабатывается Next Image: из исходного WebP 585 536 байт получены варианты 750 px / 39 308 байт и 1080 px / 71 908 байт при качестве 75. Изображения и стили в этом PR не менялись.

## Что проверено и что остаётся

Локально прошли production-сборка, TypeScript, проверка 1 982 ключей переводов и 80 целевых тестов. Линтер завершился без ошибок; сохранилось прежнее предупреждение в `HomeComparison.tsx:115`. Полный локальный запуск на Windows был прерван после таймаутов служебных процессов. Полный `npm test`, проверки зависимостей и сборка контейнера прошли в Linux / Node 22 на первоначальной ревизии PR; актуальный результат проверяется на вкладке Checks PR #452.

Независимый критик GPT-6.1 Sol High проверил согласованность компактного ответа, отмену запросов, повторные попытки и кэширование. Выявленная регрессия размера скриптов устранена возвратом прежних импортов.

Сопоставимого браузерного измерения LCP, INP, CLS, гидратации и времени показа профиля после исправлений нет: доступ к Chrome был заблокирован занятым профилем. Результаты тестов порядка завершения запросов не являются замерами пользовательской задержки. Визуальная проверка итоговой версии на мобильном и настольном экранах остаётся ограничением; разметка, CSS и интерактивные элементы сохранены.

Следующие кандидаты требуют измерения покрытия и производственной нагрузки:

- Крупнейший прикладной chunk с переводами — 270 756 байт, расчётный gzip 70 340 байт. Возможное разделение публичных и административных пространств ключей должно сохранить оба языка, мгновенное переключение и проверки полноты словаря.
- Общий CSS содержит стили административных и Axis-экранов. Выделение стилей по маршрутам требует проверки общих селекторов, переходов между страницами, размеров экрана и reduced motion.
- Поиск уже использует нормализованные точные/диапазонные запросы и индексированные идентификаторы; счётчик покрытия читает метаданные вместо подсчёта многомиллионной таблицы. Средние данные и профили имеют сохранённые публикации/снимки и фоновые обновления. Для дальнейших изменений БД нужны производственные планы запросов, задержки и конкуренция записи; этот аудит не подтверждает необходимость нового индекса или переписывания этих путей.
- Реальный сетевой waterfall, покрытие JavaScript/CSS, время гидратации и взаимодействий нужно измерить в доступном браузере при одинаковых условиях до/после. Локальные короткие ответы HTML не подтверждают ускорение VPS или мобильной сети.

### Native PvP and PvE leaderboard rebuilds (opt-in)

`LEADERBOARD_REGULAR_BACKEND=rust` and `LEADERBOARD_PVE_BACKEND=rust` independently
enable the bundled worker for Regular PvP and PvE.
It calculates scores and assigns all six ordering ordinals on full rebuilds; incremental
runs calculate changed scores in Rust and retain the existing SQLite ordinal update.
Public readers, reference calibration, membership filters, schema and the other modes
stay unchanged. Switching back or forth forces a new generation for that mode.
The native full batch accepts at most 200,000 source rows. An unavailable worker, invalid
result, or exceeded limit fails the job without publishing a partial generation for that mode;
remove the flag to use the default Node/SQLite path. Keep the flag off until benchmarking
a production-size copy. Cross-platform floating point can differ in the last bits.

To compare full and incremental runs with synthetic profiles after `npm run rust:build`:

```sh
LEADERBOARD_BENCH_ROWS=50000 node --test tests/leaderboard-native.test.mjs
```

### Native Seasonal PvP leaderboard rebuild (opt-in)

`LEADERBOARD_SEASONAL_BACKEND=rust` enables the same worker for the active Seasonal
PvP cycle. It uses the existing progress database read snapshot, activity cutoff
(including the season start), exact PMC counters, and local/global exclusions.
The flag does not enable Seasonal collection, activate a cycle, or recalculate
previous cycles. Other modes keep their own backend selection. Use the same
production-size parity and memory checks as Regular PvP before enabling.

### Native Arena leaderboard rebuilds (opt-in)

`LEADERBOARD_ARENA_BACKEND=rust` enables the bundled worker for all five Arena
modes and both scan periods. Blast Gang keeps its composite ARP primary key,
including the unconfirmed-season gate; Last Hero still ranks by kills per match.
Performance, K/D, kills per match, kills and hours remain independent sorts.
Candidate scoring and full-rebuild ordinals move to native code; the existing
source selection, reference calibration, SQLite publication and incremental
ordinal updates stay in place. Switching backends forces a new Arena generation.

Keep the default Node path until testing an Arena-size copy and mixed write load.
The worker and materializer must come from the same build. The 200,000-row cap
per board and safe publication failure behavior still apply. Synthetic comparison:

```sh
LEADERBOARD_ARENA_BENCH_ROWS=5000 node --experimental-strip-types --experimental-sqlite --test tests/leaderboard-native-arena.test.mjs
```
