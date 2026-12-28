GameCompress 0.10.0-dev  |  Windows x64  |  MIT
https://github.com/1mperivm/GameCompress

ENGLISH
Run GameCompress.exe. The interface is Russian.
Select Обновить to discover games, then Анализ to estimate savings with the
game closed. Back up files first. Сжать папку applies NTFS folder compression.
Распаковать restores compressed files. Ctrl+Q quits the tray application.
GamePack.exe handles individual files.

Rust FPS is the default for eligible games launched through GameCompress
or marked for observation. It tries once before compression and once after.
Each 90-second recording starts after 15 seconds in focus. Under До и после,
you can disable automatic tests or choose PresentMon for a manual test.
Keep PresentMon.exe beside the launcher for that mode. Both modes require
Windows ETW permissions. If Windows denies access, open Настройки and enable
Разрешить UAC для FPS. Only the Rust FPS worker requests elevation on demand.
Return to the game after approval. Use Замер 90 с to retry.
Настройки > Счётчик в игре
shows recent FPS and 1% low in a chosen corner during windowed Rust tests.
For new Rust tests, click Все 90 секунд to compare seconds 65–90 when available.

По частоте чтения uses the latest Dokan map for this Steam build or ETW.
Four reads of a 32 KiB page make it a separate block. Prefetches do not
count. Other data uses Dense blocks up to 256 KiB. Только максимум uses
Dense throughout and skips loading or recording a Dokan map.

GameVault is built into GameCompress.exe. GameVault.exe is an optional CLI.
Playing from GVA, including Steam and the cache experiment, requires
Dokan 2.x x64 from 2.3.1.1000. Open Настройки > Установить Dokan and approve the
one-time driver installation in Windows (UAC). No fallback is used. Packing,
checking and restoring archives work without Dokan. Тест чтения checks
three ranges in a chosen archive without starting a game. Only How to Fish
was tested through this adapter in 0.10.0-dev. Avoid protected and online games.
Проверить обновления checks the selected component on request. Use Обновить
Dokan for a supported driver update. Скачать обновление downloads the
launcher installer. You run it manually.

From the first 45 seconds of past reads, GameVault preloads up to 128 distinct
records within 8 MiB. It skips unrelated neighbors on the same 64 KiB page.
The first write copies the archived file into a working directory.
Allow space for large files.
Keep an independent backup and restore the installation before updating.
Keep Game.gva together with Game.gva.changes. After unmount, GameVault saves
and verifies changes and deletions in Game.gva.changes/session.gva. The
dokan-game worker reads both archives. Extract them to a new folder
with GameCompress.exe --vault unpack-game Game.gva Restored
Plain unpack extracts the base only. After an interruption keep RECOVERY.txt,
both archives and all original and modified folders. If pending.txt remains,
preserve the working folder it names until you have verified recovery.
Review local paths before sharing reports. GameCompress itself is unsigned.

РУССКИЙ
Запустите GameCompress.exe. Интерфейс на русском языке.
Нажмите «Обновить», закройте игру и выберите «Анализ». Сначала сделайте
резервную копию. «Сжать папку» применяет сжатие на NTFS, «Распаковать»
возвращает файлы в обычное состояние. Для выхода из трея нажмите Ctrl+Q.
GamePack.exe сжимает отдельные файлы.

Rust FPS включён по умолчанию для поддерживаемых игр, запущенных через
GameCompress или отмеченных для наблюдения. Автоматически выполняется
по одной попытке до и после сжатия. Через 15 секунд в фокусе начинается
запись на 90 секунд. В разделе «До и после» можно выключить автозамер
или выбрать PresentMon для ручного теста. Для этого режима оставьте
PresentMon.exe рядом с лаунчером. Оба режима требуют разрешений Windows
на запись ETW. Если Windows запретила доступ, включите «Настройки» →
«Разрешить UAC для FPS». Только для Rust FPS запрос прав получит отдельный
модуль замера. После подтверждения вернитесь к игре.
Для повтора нажмите «Замер 90 с». В «Настройках» можно
включить «Счётчик в игре» и выбрать угол для FPS и 1% low во время
замера Rust в оконном режиме.
Для новых замеров Rust кнопка «Все 90 секунд» переключает сравнение
на отрезок 65–90 секунд, если данных достаточно.

«По частоте чтения» использует последнюю карту Dokan для этой сборки
Steam или историю ETW. Страницы в 32 КиБ с четырьмя и более чтениями
без учёта прогрева выделяются в отдельные блоки. Остальные данные
сжимаются Dense блоками до 256 КиБ. «Только максимум» применяет Dense
везде и отключает загрузку карты и запись новой карты через Dokan.

GameVault встроен в GameCompress.exe. Отдельная утилита GameVault.exe
необязательна. Для запуска игр из GVA, в том числе через Steam, и теста
кэша требуется Dokan 2.x x64 от 2.3.1.1000. В «Настройках» выберите «Установить
Dokan» и подтвердите однократную установку драйвера в Windows (UAC).
Запасного режима запуска нет. Упаковка, проверка и восстановление работают
без драйвера. «Тест чтения» проверяет три диапазона в выбранном архиве
без запуска игры. В 0.10.0-dev с этим адаптером испытали только How to Fish.
Избегайте сетевых игр и игр с античитом. В настройках «Проверить обновления»
проверяет выбранный компонент. «Обновить Dokan» устанавливает доступное
обновление драйвера. «Скачать обновление» загружает установщик лаунчера
по вашей команде. Запустите его самостоятельно.

По истории чтений за первые 45 секунд GameVault заранее загружает до 128
уникальных блоков общим объёмом до 8 МиБ. Незапрошенные соседние блоки
на той же странице в 64 КиБ пропускаются. При первой записи в файл из архива
движок копирует этот файл в рабочую папку. Оставьте место для крупных файлов.
Храните отдельную резервную копию. Перед обновлением восстановите игру.
Храните Game.gva вместе с папкой Game.gva.changes. После отключения тома
GameVault сохраняет и проверяет изменения и удаления в файле
Game.gva.changes/session.gva. При запуске dokan-game читает оба архива.
Чтобы извлечь игру с изменениями в новую папку, выполните команду
GameCompress.exe --vault unpack-game Game.gva Restored
Обычная команда unpack извлекает только базовый архив. При сбое сохраните
RECOVERY.txt, оба архива, исходную папку и изменённые файлы. Если остался
pending.txt, сохраните указанный в нём рабочий каталог до проверки данных.
Уберите личные пути перед отправкой отчётов. Сам лаунчер не подписан.

https://github.com/1mperivm/GameCompress/blob/main/README.ru.md
