# Selected development measurements

[English](#en) · [Русский](#ru) · [README](../README.md)

<a id="en"></a>
## English

These are historical single-machine observations from development. The game files, raw traces, personal paths and system identifiers are excluded. Results were transcribed from the saved test summaries. They cannot be independently recomputed from this repository alone.

### File size

| Input | Original bytes | Packed or stored bytes | Change |
| --- | ---: | ---: | ---: |
| How to Fish · Windows LZX, CompactGUI-style selection | 680,800,047 | 409,574,980 | −39.84% |
| How to Fish · GVA Adaptive | 680,800,047 | 391,209,653 | −42.54% |
| How to Fish · GVA Dense | 680,800,047 | 378,774,133 | −44.36% |
| Majestic RP cache · GVA | 61,802,509,717 | 47,297,243,078 | −23.47% |

For the 346-file How to Fish installation, we reproduced the file selection rules from [CompactGUI](https://github.com/IridiumIO/CompactGUI) and applied Windows LZX. GVA Dense was 30,800,847 bytes smaller, or **7.52% of the LZX result**. Relative to the original, the savings differed by 4.52 percentage points. GVA is a separate container. The standard GameCompress folder mode used 446.3 MiB in an earlier, more conservative trial. Do not apply the GVA figure to that mode.

### Frame rate

How to Fish ran once from its Steam installation and once from GVA Dense with the experimental 0.6 launcher. PresentMon captured frame times. Loading hitches fell at different points. After inspecting the captures, we used the same middle 30 seconds in both 60-second samples, corresponding to seconds 21–51 in the underlying recordings. No individual frames were dropped within those windows.

| Selected gameplay interval | Ordinary folder | GVA Dense |
| --- | ---: | ---: |
| Average FPS | 482.86 | 476.15 |

The difference was −1.39%. The selection excludes startup and does not describe performance throughout the full session. Manual gameplay, cache state and the absence of repeated runs limit the comparison.

### Multiplayer cache

The 4,828 Majestic RP cache files were verified against the archive. The GTA installation, launcher and anti-cheat were outside this data set. The size difference was 14,505,266,639 bytes. Keeping the original and the archive together consumes extra storage.

The original folder and a Cloud Files test both reached the server. In a separate WinFsp trial, the client mounted 1,092 resources in 26.95 seconds versus 300.28 seconds through Cloud Files and 1.07 seconds with the ordinary folder. **That WinFsp session crashed before server entry.** No cause was confirmed. This is a measurement of one loading stage, not of successful gameplay or FPS. The subsequent hybrid design has only been checked on synthetic data.

<a id="ru"></a>
## Русский

Это промежуточные измерения на одном ПК. Данные перенесены из сводок испытаний. Игр, исходных записей, личных путей и идентификаторов компьютера в репозитории нет. По одному репозиторию полностью повторить расчёты нельзя.

### Размер

В таблице выше значения приведены в байтах. Для 346 файлов How to Fish воспроизвели правила отбора [CompactGUI](https://github.com/IridiumIO/CompactGUI) и применили LZX из Windows. Итоговый размер составил 390,60 МиБ. Архив GVA Dense занял 361,23 МиБ, то есть на 30 800 847 байт или **7,52% меньше результата LZX**. Разница в экономии относительно исходной папки составила 4,52 процентного пункта. Обычный режим сжатия папки GameCompress в более раннем тесте с консервативным отбором дал 446,3 МиБ. Это другой режим.

### Частота кадров

How to Fish запускали по одному разу из папки Steam и из GVA Dense в экспериментальном лаунчере 0.6. PresentMon фиксировал интервалы между кадрами. Задержка при загрузке попала в разные части записей. После просмотра выбрали одинаковый центральный участок длиной 30 секунд из каждой минутной выборки. В исходных записях это интервал с 21-й по 51-ю секунду. Внутри интервала отдельные кадры не отбрасывали.

| Игровой отрезок | Обычная папка | GVA Dense |
| --- | ---: | ---: |
| Средний FPS | 482,86 | 476,15 |

Разница составила −1,39%. Выборка не описывает запуск и весь игровой сеанс. Действия игрока и состояние кэша могли различаться. Для надёжной оценки нужны повторные замеры.

### Сетевой клиент

Проверили 4 828 файлов кэша Majestic RP. В выборку не входили GTA, лаунчер и античит. Разница между кэшем и архивом составила 14 505 266 639 байт. При одновременном хранении обеих копий место на диске не освобождается.

С обычной папкой и через Cloud Files удалось войти на сервер. В отдельном тесте через WinFsp подключение 1 092 ресурсов заняло 26,95 секунды. Через Cloud Files было 300,28 секунды, с обычной папкой — 1,07 секунды. **В тесте WinFsp клиент аварийно завершился до входа на сервер.** Причина не установлена. Здесь измеряли один этап загрузки. FPS не измеряли. Следующий вариант с отдельным каталогом для записи проверен только на искусственных данных.
