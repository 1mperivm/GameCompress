# GameCompress 0.10.0-dev

[English](#en) · [Русский](#ru) · [Source guide](README.md) · [Исходный код](README.ru.md)

<a id="en"></a>
## English

This Windows x64 preview follows 0.7.0. Archive play is experimental. Use ordinary installations for protected games and restore the original files before updates.

### Compression and reading

- The launcher embeds the GameVault Rust library. An isolated worker handles archive sessions. The standalone GameVault CLI uses the same engine. The GamePack single-file format remains separate.
- Dense tries byte-lane permutations, delta and XOR prediction. It compares encoded lengths with the original representation and spends extra match search and parsing time on the best candidate. It can take much longer to pack files. The archive keeps a raw block if encoding would expand it.
- Read-frequency mode uses a matching Steam build's saved map or falls back to ETW data. Pages of 32 KiB touched by at least four reads become independent blocks. Other data uses content-defined boundaries up to 256 KiB. Maximum mode ignores the map. A missing map leaves the entire file eligible for large blocks.
- Archive sessions serve byte ranges through Dokan 2.x x64, starting with 2.3.1.1000. Reading and prefetching share a bounded cache. Repeated reads of one block can share decoding work. Prefetches do not count as gameplay reads.
- Writes and deletions are tracked separately from the base archive. Keep the companion changes folder alongside the GVA. Use `unpack-game` to restore the combined view. A first write can require a full working copy of the affected file.

### Launcher and measurement

- The settings page offers manual update checks, Dokan installation, a read test and permission controls for the optional elevated FPS collector. Folder compression, packing and extraction work without the driver.
- Shortcuts can hand off to another launcher. Download progress or a detected launcher restart renews the five-minute search window. Initial associations need confirmation. Automatic resource repacking waits for a confirmed exit and at least 30 quiet seconds. An unconfirmed launch leaves the resources in place.
- Rust FPS uses DirectX Present events. Eligible games get one automatic attempt per side. The user can retry, opt out, compare seconds 65–90 when available, or choose PresentMon manually. The optional corner counter is hidden in full-screen windows.

### Verification

119 automated checks passed across the launcher (64), archive library (43), GamePack (3) and range library (9). The standard run skipped 20 opt-in checks. Tests that require special fixtures, installed games or system integration are opt-in. The [How to Fish report](docs/BENCHMARKS.md#en) separates measurements from the two pairs of runs. The read-frequency archive was 358.48 MiB for 649.26 MiB of input. The smallest archive, 357.88 MiB, was verified without a gameplay run. These figures do not establish compatibility or a performance improvement in other games.

<a id="ru"></a>
## Русский

Предварительная сборка для Windows x64 после 0.7.0. Запуск из архива остаётся экспериментальным. Для защищённых игр сохраняйте обычную установку. Перед обновлениями восстанавливайте исходные файлы.

### Сжатие и чтение

- Лаунчер включает библиотеку GameVault на Rust. Сеансом работы с архивом управляет отдельный процесс. Консольная утилита GameVault использует тот же движок. Для упаковки одиночных файлов остался отдельный формат GamePack.
- Dense проверяет перестановки байтов, разностное и XOR-предсказание. Кодировщик сравнивает фактические размеры и для лучшего кандидата глубже ищет совпадения и варианты разбиения. Упаковка может занять значительно больше времени. Если сокращения нет, блок хранится без сжатия.
- Режим «По частоте чтения» использует карту для текущей сборки Steam или историю ETW. Участки по 32 КиБ с четырьмя и более чтениями становятся самостоятельными блоками. Для остальных данных границы зависят от содержимого, предел составляет 256 КиБ. В режиме «Только максимум» карта отключена. Если карты нет, крупные блоки доступны во всём файле.
- При запуске из архива запрошенные диапазоны передаются через Dokan 2.x x64 от 2.3.1.1000. У чтения и предзагрузки общий кэш с ограничением объёма. При одновременных запросах одного блока можно использовать результат одного декодирования. Прогрев не увеличивает счётчик игровых чтений.
- Записи и удаления сохраняются отдельно от основного архива. Храните папку изменений рядом с GVA. Команда `unpack-game` восстанавливает игру с изменениями. При первой записи может понадобиться рабочая копия всего изменяемого файла.

### Лаунчер и замеры

- В настройках доступны ручная проверка обновлений, установка Dokan, тест чтения и разрешение запроса UAC для отдельного сборщика FPS. Сжатие папки, упаковка и извлечение доступны без драйвера.
- Ярлык может передать запуск другому клиенту. При прогрессе загрузки или обнаруженном перезапуске лаунчера отсчёт пяти минут поиска начинается заново. Первую связь с игрой нужно подтвердить. Автосжатие ресурсов ждёт подтверждённого выхода и минимум 30 секунд без активности. Если запуск не распознан, файлы останутся на месте.
- Rust FPS использует события Present в DirectX. Для подходящих игр предусмотрено по одной автоматической попытке до и после сжатия. Можно отключить автоматический замер, повторить запись, сравнить интервал 65–90 секунд при наличии данных или вручную выбрать PresentMon. Оконный счётчик скрывается в полноэкранном режиме.

### Проверка

Прошли 119 автоматических проверок. Из них 64 относятся к лаунчеру, 43 к архиватору, 3 к GamePack и 9 к библиотеке диапазонов. Стандартный запуск пропустил 20 дополнительных проверок. Тесты, требующие специальных данных, установленных игр или системных компонентов, запускаются отдельно. В [отчёте How to Fish](docs/BENCHMARKS.md#ru) разделены две пары запусков. При исходном размере 649,26 МиБ архив по частоте чтения занял 358,48 МиБ. Самый маленький архив на 357,88 МиБ прошёл проверку без игрового запуска. Эти результаты не доказывают совместимость или прирост производительности в других играх.
