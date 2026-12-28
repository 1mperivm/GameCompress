# GameVault Archive v1 (GVA1)

[English](#en) · [Русский](#ru) · [Windows integration](DRIVER.md)

<a id="en"></a>
## Format and game sessions

GameCompress 0.10.0-dev uses GVA1 for a base game archive and a separate archive of saved changes. The WOF folder-compression mode does not produce GVA files. Dokan is required for playing from a GVA through the launcher. Inspecting, verifying or extracting the format requires no driver.

The magic is ASCII `GVA1` (hex `47 56 41 31`). A `.gva` extension alone cannot identify the contents. Unreal Engine saves beginning with `GVAS` have a different signature. All integer fields are little-endian. Offsets are relative to the beginning of the file.

| Order | Data | Size |
|---|---|---|
| 1 | GVA1 signature | 4 bytes |
| 2 | Independently decodable blocks | Variable |
| 3 | File index | N bytes |
| 4 | BLAKE3 of the index | 32 bytes |
| 5 | N as a u64 | 8 bytes |

The index starts at `archive length − 40 − N`. Its size is limited to 256 MiB. Each record contains a path length (u32), a relative UTF-8 path with backslash separators, a file size (u64) and 49-byte block descriptors until their original sizes sum to the file size. Empty files have zero descriptors.

A descriptor stores a block offset (u64), original length (u32, 1 byte to 256 KiB), stored length (u32), transform tag (u8) and the reconstructed block's 32-byte BLAKE3 hash. Identical blocks may share stored bytes. Tag 255 stores raw data. Tag 0 compresses bytes directly. Other tags use byte lanes with stride `1 << (tag & 7)`. Tags 1–5 reorder bytes, 8–13 also apply differences modulo 256, and 16–21 apply XOR with the previous byte in the lane. Each lane starts with zero.

[lib.rs](src/lib.rs) handles packing, indexing and verification. [select.rs](src/select.rs) compares reversible transforms. [codec.rs](src/codec.rs) chooses direct byte coding or LZ matches with separate command, literal, distance and extra-bit streams. It can use rANS entropy coding. [reader.rs](src/reader.rs) decodes ranges.

### Saved changes

For `Game.gva`, [changes.rs](src/changes.rs) stores a separate verified GVA1 at `Game.gva.changes/session.gva` when needed. It holds a cumulative set of changes. `session.json` contains revision 1, the base index identifier and a set of deleted paths. Entries under `data` contain complete new or modified files. After the volume stops, a candidate is checked before it replaces the previous session archive.

Use `GameCompress.exe --vault verify Game.gva` for the base and `GameCompress.exe --vault unpack-game Game.gva Restored` to extract the combined state into a new directory. Plain `unpack` extracts only the base. If `pending.txt` remains, preserve the working directory it names and both archives. See [recovery instructions](DRIVER.md#en).

Hashes help detect damage. GVA1 has no encryption or digital signature. Open only trusted files. Empty directories, NTFS permissions, timestamps and alternate streams are outside the format. Keep independent backups.

<a id="ru"></a>
## Формат и игровые сеансы

GameCompress 0.10.0-dev использует GVA1 для базового архива игры и отдельного архива изменений. Кнопка «Сжать папку» работает через Windows WOF и не создаёт GVA1. Для запуска игр из GVA через лаунчер требуется Dokan. Просмотр, проверка и распаковка архива работают без драйвера.

## Как опознать архив

Первые четыре байта равны `47 56 41 31` (ASCII `GVA1`). Расширение `.gva` служит подсказкой при выборе файла. Проверка читает содержимое. У [сохранений Unreal Engine в формате GVAS](https://docs.rs/gvas/latest/gvas/) четвёртый байт равен `53` (буква S). GameVault отклоняет такую сигнатуру до разбора индекса.

В PowerShell из папки со сборкой можно проверить свой архив без извлечения файлов.

~~~powershell
.\GameCompress.exe --vault verify ".\Sample.gva"
~~~

## Устройство контейнера

Все целые поля контейнера записаны младшим байтом вперёд. Смещения отсчитываются от начала файла.

| Порядок | Содержимое | Размер |
|---|---|---|
| 1 | Сигнатура GVA1 | 4 байта |
| 2 | Независимые блоки данных | Переменный |
| 3 | Индекс файлов | N байт |
| 4 | BLAKE3 от байтов индекса | 32 байта |
| 5 | N в формате u64 | 8 байт |

Чтение начинается с проверки сигнатуры. Последние 40 байт позволяют найти индекс по формуле `длина архива − 40 − N`. Ограничение читателя на размер индекса составляет 256 МиБ.

Каждая запись индекса содержит длину пути в байтах (u32), относительный путь в UTF-8 с разделителем `\`, исходную длину файла (u64) и описания блоков по 49 байт. Сумма исходных длин блоков должна совпасть с длиной файла. Пустой файл обходится без блоков. Записи идут подряд до конца индекса.

| Поле описания блока | Формат |
|---|---|
| Смещение в архиве | u64 |
| Длина до сжатия, от 1 байта до 256 КиБ | u32 |
| Длина в архиве | u32 |
| Вид преобразования | u8 |
| BLAKE3 от восстановленного блока | 32 байта |

Одинаковые блоки могут ссылаться на одни и те же байты архива. Код 255 означает хранение исходных байтов, код 0 — сжатие без перестановки. Для остальных поддерживаемых кодов читатель после декодирования восстанавливает чередование байтов с шагом `1 << (код & 7)`. Коды 1–5 задают перестановку, 8–13 дополнительно используют разности по модулю 256, 16–21 используют XOR с предыдущим байтом в том же ряду. Начальное значение для каждого ряда равно нулю.

## Реализация на Rust

[Упаковщик и читатель](src/lib.rs) задают границы блоков и проверяют повторения. [select.rs](src/select.rs) сравнивает обратимые преобразования. [Кодек](src/codec.rs) сравнивает варианты с прямым кодированием байтов и с поиском повторяющихся последовательностей. Во втором случае он отдельно записывает команды, буквальные байты, коды расстояний и дополнительные данные. Для сжатия потоков применяется известный метод rANS. Реализация и структура записей принадлежат проекту. [Чтение диапазонов](src/reader.rs) позволяет получить нужный участок одного файла.

## Сохранённые изменения

Для `Game.gva` модуль [changes.rs](src/changes.rs) при необходимости создаёт проверенный архив GVA1 в `Game.gva.changes/session.gva`. Он хранит накопленные изменения. В `session.json` записаны версия структуры 1, идентификатор базового индекса и список удалённых путей. В каталоге `data` находятся новые и изменённые файлы целиком. После отключения тома программа проверяет новый архив изменений перед заменой предыдущего.

Команда `GameCompress.exe --vault unpack-game Game.gva Restored` извлекает игру с изменениями в новую папку. Обычная команда `unpack` извлекает только базовый архив. Если остался `pending.txt`, сохраните указанный в нём рабочий каталог и оба архива. [Инструкция по восстановлению](DRIVER.md#ru).

Хеши предназначены для обнаружения повреждений. Шифрования и цифровой подписи в GVA1 нет. Открывайте только доверенные архивы. Формат хранит относительные пути и содержимое обычных файлов. Он не сохраняет пустые каталоги, права NTFS, метки времени и дополнительные потоки. Не используйте его как единственную копию установки.
