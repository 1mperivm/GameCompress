# GameVault on Windows · 0.10.0-dev

[English](#en) · [Русский](#ru) · [GVA1](FORMAT.md)

<a id="en"></a>
## Playing from an archive

**GameCompress requires [Dokan](https://github.com/dokan-dev/dokany/releases/tag/v2.3.1.1000) 2.x x64 starting at 2.3.1.1000 to play from GVA.** This includes Steam and the cache experiment. The Rust GameVault engine implements the archive filesystem in user space. Dokan supplies the Windows driver. The launcher stops if that driver is unavailable. Ordinary folder compression uses Windows WOF. Packing, verification and extraction work without Dokan.

1. Open **Настройки** to see local versions. Choose **Установить Dokan** to install the signed driver once with Windows approval (UAC). Use **Проверить обновления** for manual update checks and **Обновить Dokan** for a supported driver update. The separate **Скачать обновление** button downloads the launcher installer for manual execution.
2. **Тест чтения** mounts a chosen archive read-only in a fresh temporary directory. The [probe](src/dokan.rs) compares reads near the start, middle and end of the largest file against an independent archive reader. It checks cleanup after unmount. It does not launch a game or exercise writes.
3. Use **Архивы** for game sessions. [play.rs](../src/play.rs) manages the worker `GameCompress.exe --vault dokan-game <archive> <signal> [original]`. The launcher supplies the session signal path and the optional original folder. Let it complete shutdown before closing GameCompress.

### Reads, writes and recovery

- [stream.rs](src/stream.rs) and [reader.rs](src/reader.rs) map each requested byte range to archive blocks. A miss can require decoding a whole block. The LRU cache holds verified blocks. For the first 45 seconds after the first read, the worker records which GVA records were used. The next launch can preload up to 128 unique records in archive order, with a budget of one quarter of cache capacity capped at 8 MiB. The game and Windows may issue additional reads.
- The first write to an archived file copies the file into a separate working tree. New files go there too. Allow temporary space for whole edited files, even for small changes.
- When the volume stops, [changes.rs](src/changes.rs) builds and verifies a separate `Game.gva.changes/session.gva` for changes and deletions. The base `Game.gva` stays unchanged. Keep both together. Use `GameCompress.exe --vault unpack-game Game.gva Restored` to recover their combined contents into a new directory.
- If `pending.txt` remains, preserve the working directory it names, the entire changes folder, the base archive, any original folder and `RECOVERY.txt`. A merged restore may be blocked. Never discard the working directory to clear a warning. Make a separate backup before recovery.

The Dokan game path is experimental. How to Fish ran from an archive in this version. Avoid online games and anti-cheat components. Restore the installation before updating. Historical [Cloud Files, local copy](src/vfs.rs) and [WinFsp](src/rangefs.rs) experiments remain CLI-only. The [measurements](../docs/BENCHMARKS.md#en) separate the current Dokan tests from earlier trials.

### Independent GVR1 protocol

`GameVault.exe fs-stdio file.gva` serves read-only binary requests over standard input and output until EOF. [port.rs](src/port.rs) uses one archive per process, with node 0 as the root. All integers are unsigned little-endian. A 28-byte request consists of ASCII `GVR1`, a tag, operation and node (u32 each), offset (u64) and count (u32).

| Operation | Node | Offset | Count | Response |
|---|---|---|---|---|
| 1 · lookup | 0 | 0 | UTF-8 bytes following the header, up to 32,768, with backslash separators | One entry |
| 2 · list | Directory | Zero-based starting index | 1–1,024 | Entries, empty at end |
| 3 · read | File | Byte offset | Up to 1 MiB | Bytes, empty at EOF |
| 4 · info | Any | 0 | 0 | One entry |

Each 16-byte reply header contains `GVR1`, the tag, status and byte count (u32 each). Status codes are 0 for success, 1 for an invalid request, 2 for a missing node, 3 for the wrong node type and 4 for a read error. An entry contains the node (u32), type (u32, 0 file or 1 directory), size (u64), name length (u32) and UTF-8 name without a terminator. Invalid headers, oversized paths and truncated requests terminate the session.

<a id="ru"></a>
## Запуск игры из архива

**Для запуска игр из GVA требуется драйвер [Dokan](https://github.com/dokan-dev/dokany/releases/tag/v2.3.1.1000) 2.x x64 начиная с 2.3.1.1000.** Это относится и к Steam, и к тесту кэша. Движок GameVault на Rust реализует файловую систему архива в пользовательском режиме. Dokan предоставляет драйвер Windows. Если драйвер недоступен, запуск прекращается. Обычное сжатие папки работает через Windows WOF. Упаковка, проверка и распаковка не требуют Dokan.

1. Откройте **Настройки**, чтобы увидеть локальные версии. Нажмите **Установить Dokan** и подтвердите однократную установку подписанного драйвера в Windows (UAC). Для ручной проверки есть кнопка **Проверить обновления**. Для установки поддерживаемой новой версии драйвера выберите **Обновить Dokan**. Отдельная кнопка **Скачать обновление** загружает установщик лаунчера для ручного запуска.
2. **Тест чтения** подключает выбранный архив в новой временной папке только для чтения. [Проверка](src/dokan.rs) сравнивает диапазоны в начале, середине и конце самого большого файла с независимо прочитанными данными и проверяет удаление точки подключения. Тест не запускает игру и не проверяет запись.
3. Для запуска используйте **Архивы**. Модуль [play.rs](../src/play.rs) управляет процессом `GameCompress.exe --vault dokan-game <archive> <signal> [original]`. Лаунчер передаёт путь к сигналу сеанса и при необходимости исходную папку игры. Дождитесь завершения сеанса перед выходом из GameCompress.

### Чтение, запись и восстановление

- [stream.rs](src/stream.rs) и [reader.rs](src/reader.rs) находят блоки, пересекающие запрошенный диапазон. При отсутствии блока в кэше может понадобиться его полное декодирование. В кэш LRU попадают проверенные блоки. В течение 45 секунд с первого чтения программа собирает историю обращений. При следующем запуске она может заранее загрузить до 128 уникальных блоков GVA в порядке их размещения в архиве. Лимит составляет четверть ёмкости кэша, максимум 8 МиБ. Игра и Windows могут дополнительно запрашивать данные.
- При первой записи в файл из архива движок копирует его в отдельный рабочий каталог. Туда же попадают новые файлы. Даже при небольших изменениях оставьте место для полной копии изменяемых файлов.
- После отключения тома [changes.rs](src/changes.rs) сохраняет и проверяет изменённые файлы и список удалений в `Game.gva.changes/session.gva`. Базовый `Game.gva` остаётся неизменным. Храните их вместе. Команда `GameCompress.exe --vault unpack-game Game.gva Restored` восстановит игру с сохранёнными изменениями в новой папке.
- Если остался `pending.txt`, сохраните указанный в нём рабочий каталог, папку изменений целиком, базовый архив, исходную папку и `RECOVERY.txt`. Восстановление с изменениями может быть заблокировано. Не удаляйте рабочий каталог, чтобы убрать предупреждение. Перед восстановлением сделайте отдельную резервную копию.

В этой версии проверили экспериментальный запуск How to Fish из GVA через Dokan. Избегайте сетевых игр и компонентов античита. Перед обновлением верните обычную папку игры. Предыдущие варианты с [Cloud Files, локальной копией](src/vfs.rs) и [WinFsp](src/rangefs.rs) остались только в CLI. В [отчёте](../docs/BENCHMARKS.md#ru) результаты Dokan отделены от прежних испытаний.

[port.rs](src/port.rs) предоставляет отдельный доступ на чтение без подключения тома. Команда `GameVault.exe fs-stdio file.gva` обслуживает двоичные запросы через стандартные потоки процесса до EOF. Статистика пишется в stderr. Сервер работает с правами вызывающего пользователя. Для проверки протокола есть тест `port::tests::request_boundaries`.

## Протокол GVR1

Все целые без знака, младшие байты первыми. Один ответ на запрос в том же порядке. Имя тома в запросах отсутствует, один процесс обслуживает один архив. Номер корня 0. Зависимости от размеров указателей нет.

Заголовок запроса занимает 28 байт. Поля по порядку — 4 ASCII-байта GVR1, идентификатор запроса u32, операция u32, номер узла u32, смещение u64, количество u32. После заголовка следуют дополнительные байты только для операции 1.

| Операция | Узел | Смещение | Количество | Ответ |
|---|---|---|---|---|
| 1 — поиск | 0 | 0 | длина строки до 32768 байт | одна запись. После запроса передать путь UTF-8 с разделителем обратная косая черта |
| 2 — список | каталог | номер первого элемента с нуля | от 1 до 1024 | последовательность записей, пустая в конце |
| 3 — чтение | файл | начало диапазона в байтах | не более 1 МиБ | запрошенные данные, на EOF ноль байт |
| 4 — сведения | произвольный | 0 | 0 | одна запись |

Заголовок ответа занимает 16 байт. Сначала GVR1, затем исходный идентификатор, статус и длина данных по 4 байта. Статус 0 означает успех, 1 неверный запрос, 2 узел отсутствует, 3 неверный тип узла, 4 ошибка чтения. Ошибка формата заголовка, чрезмерная длина пути или обрыв посреди запроса завершают сеанс. Запись узла состоит из номера u32, типа u32 (0 файл, 1 каталог), размера u64, длины имени u32 и самого имени в UTF-8 без завершающего нуля.
