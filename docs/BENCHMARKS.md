# How to Fish · GameCompress benchmarks

[English](#en) · [Русский](#ru) · [README](../README.md)

<a id="en"></a>
## English

These are observations from one PC. Only aggregates are published. Game files, raw traces, local paths and system identifiers are excluded. The repository alone cannot reproduce the original play sessions.

### How to Fish · 0.10.0-dev

**The smallest archive was 357.88 MiB. The smallest archive tested in gameplay was 358.48 MiB.** The latter used the previous session's read map. It saved 11.67 MiB over the earlier 32 KiB layout. Both average FPS and 1% low were slightly lower in that comparison. These single runs cannot establish the cause.

#### Storage

Steam build **25604825**, 346 files. The archive indexes each describe 680,800,047 original bytes. Archive sizes include all stored data, index and framing. One MiB is 1,048,576 bytes. Savings are `100 × (original − archive) / original`. These are logical file lengths. Keeping the original folder and GVA together uses additional disk space.

| Layout | Bytes | MiB | Saved | Block records | Metadata bytes |
|---|---:|---:|---:|---:|---:|
| Steam installation | 680,800,047 | 649.26 | — | — | — |
| Earlier profile, 32 KiB cap | 388,132,848 | 370.15 | 42.99% | 20,953 | 1,057,853 |
| Read-frequency layout, 32 / 256 KiB | 375,897,256 | 358.48 | 44.79% | 7,886 | 417,570 |
| Dense throughout, 256 KiB cap | 375,259,888 | 357.88 | 44.88% | 6,512 | 350,244 |

- The earlier layout capped every block at 32 KiB. No read map was available when it was packed.
- **По частоте чтения** used the first run of pair B. Dokan recorded 27,430 reads. At least four reads touched each of 1,882 pages in 45 files, totaling 61,199,534 bytes (58.36 MiB). Each got its own 32 KiB block, shorter at EOF if necessary. The rest used Dense search and content-defined boundaries up to 256 KiB. Of those pages, 1,871 reached the threshold again in the next run. Another 184 qualified only on that run.
- This layout saved 304,902,791 bytes against the folder and 12,235,592 bytes (3.15%) against the 32 KiB archive. **Только максимум** used Dense throughout and saved another 637,368 bytes. No gameplay capture was recorded for that smallest archive.

#### Two separate gameplay comparisons

All four captures used [Rust FPS](../src/native_fps.rs). The collector waits for 15 seconds of game focus, then records for 90 seconds. It measures the intervals between successful DirectX Present calls on the busiest swap chain. Displayed frames and input latency were not measured.

Average FPS is the interval count divided by elapsed seconds. The 1% low is 1,000 divided by the mean duration in milliseconds of the slowest `ceil(N / 100)` intervals. p95 and p99 use nearest ranks. Minimum and maximum FPS are reciprocals of the longest and shortest individual intervals. Differences below use unrounded values, relative to the first run of each pair.

| Pair and run | Intervals | Seconds | Avg FPS | 1% low | Min / max FPS | p95 / p99, ms | Longest, ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| A · Steam folder | 43,381 | 89.99898 | 482.02 | 158.87 | 1.55 / 1,329.96 | 2.8054 / 3.2752 | 645.6536 |
| A · 32 KiB GVA | 42,907 | 89.99732 | 476.76 | 126.24 | 1.10 / 1,435.96 | 2.8407 / 3.3404 | 911.8179 |
| B · 32 KiB GVA, fresh run | 43,337 | 89.99824 | 481.53 | 140.08 | 1.11 / 1,224.44 | 2.7603 / 3.1875 | 901.7641 |
| B · Read-frequency GVA | 43,218 | 89.99924 | 480.20 | 134.24 | 1.02 / 1,380.45 | 2.8113 / 3.2884 | 978.5697 |

**Pair A** compared the original installation with the earlier GVA through Dokan. Average FPS changed by **−1.09%**, 1% low by **−20.54%**. The saved summaries include the entire capture. Only aggregate values survived for these runs, so a 65–90 s comparison cannot be recovered. The longest intervals were derived from the recorded minimum FPS.

**Pair B** compared two GVA layouts through Dokan. The 32 KiB archive was measured again. The launcher started the first run and a test command used the same Steam launch code for the second. Average FPS changed by **−0.28%**, 1% low by **−4.17%**. The longest intervals started at 9.15445 s and 8.18946 s, respectively. All intervals are retained in the full results.

#### Pair B · 65–90 seconds

The two frame CSVs were checked for contiguous intervals and recomputed against the saved summaries. Time starts at the first Present of each recording. The [calculation](../src/monitor.rs) uses 100 ns ticks. Only complete intervals starting at or after 65.0000000 s count. The interval crossing the boundary is excluded. No individual spikes are filtered out.

| Layout | First start, s | Intervals | Seconds | Avg FPS | 1% low | Min / max FPS | p95 / p99, ms | Longest, ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 32 KiB GVA | 65.0024413 | 12,188 | 24.9957956 | 487.60 | 262.22 | 53.01 / 1,194.60 | 2.8073 / 3.2417 | 18.8639 |
| Read-frequency GVA | 65.0010775 | 12,159 | 24.9981621 | 486.40 | 248.76 | 49.91 / 1,257.23 | 2.8695 / 3.3485 | 20.0358 |

In this window average FPS changed by **−0.25%** and 1% low by **−5.14%**. This describes the end of the same two runs. It excludes both early stalls and gives no additional independent samples.

GameVault preloaded zero bytes in both B sessions. The Windows cache was not flushed. The 32 KiB and read-frequency sessions respectively issued 27,430 and 27,723 Dokan reads and fetched 185,622,741 and 201,943,819 archive bytes. Both logs reported zero read errors, zero writes and successful cleanup. These counters span the entire mount. Manual play, fixed run order and the different results from the same 32 KiB archive limit the comparison. Repeated, alternating trials of the same scene are needed before attributing changes in smoothness to compression.

### Historical file sizes

| Input | Original bytes | Packed or stored bytes | Change |
| --- | ---: | ---: | ---: |
| How to Fish · Windows LZX, CompactGUI-style selection | 680,800,047 | 409,574,980 | −39.84% |
| How to Fish · GVA Adaptive | 680,800,047 | 391,209,653 | −42.54% |
| How to Fish · GVA Dense | 680,800,047 | 378,774,133 | −44.36% |

For the 346-file How to Fish installation, we reproduced the file selection rules from [CompactGUI](https://github.com/IridiumIO/CompactGUI) and applied Windows LZX. GVA Dense was 30,800,847 bytes smaller, or **7.52% of the LZX result**. Relative to the original, the savings differed by 4.52 percentage points. GVA is a separate container. The standard GameCompress folder mode used 446.3 MiB in an earlier, more conservative trial. Do not apply the GVA figure to that mode.

### Historical frame rate

How to Fish ran once from its Steam installation and once from GVA Dense with the experimental 0.6 launcher. PresentMon captured frame times. Loading hitches fell at different points. After inspecting the captures, we used the same middle 30 seconds in both 60-second samples, corresponding to seconds 21–51 in the underlying recordings. No individual frames were dropped within those windows.

| Selected gameplay interval | Ordinary folder | GVA Dense |
| --- | ---: | ---: |
| Average FPS | 482.86 | 476.15 |

The difference was −1.39%. The selection excludes startup and does not describe performance throughout the full session. Manual gameplay, cache state and the absence of repeated runs limit the comparison.

<a id="ru"></a>
## Русский

Это промежуточные измерения на одном ПК. Публикуем только сводные показатели. Игр, исходных записей, личных путей и идентификаторов компьютера в репозитории нет. По одному репозиторию полностью повторить расчёты нельзя.

### How to Fish · 0.10.0-dev

**Самый маленький архив занял 357,88 МиБ. Из тех, которые проверили в игре, самым компактным оказался архив на 358,48 МиБ.** Он учитывал карту чтений предыдущего сеанса и занял на 11,67 МиБ меньше прежнего варианта с пределом 32 КиБ. В этом сравнении средний FPS и 1% low немного снизились. По единичным запускам причину установить нельзя.

#### Размеры

Steam, сборка **25604825**, 346 файлов. Индекс каждого архива описывает 680 800 047 исходных байт. В размер GVA включены данные, индекс и служебные поля. Один МиБ равен 1 048 576 байтам. Экономия равна `100 × (исходный размер − архив) / исходный размер`. Приведены логические размеры файлов. При сохранении оригинала архив занимает дополнительное место.

| Вариант | Байт | МиБ | Экономия | Записей блоков | Служебных байт |
|---|---:|---:|---:|---:|---:|
| Папка Steam | 680 800 047 | 649,26 | — | — | — |
| Прежний профиль, предел 32 КиБ | 388 132 848 | 370,15 | 42,99% | 20 953 | 1 057 853 |
| По частоте чтения, 32 / 256 КиБ | 375 897 256 | 358,48 | 44,79% | 7 886 | 417 570 |
| Только максимум, предел 256 КиБ | 375 259 888 | 357,88 | 44,88% | 6 512 | 350 244 |

- В прежнем варианте размер всех блоков ограничивался 32 КиБ. При упаковке карты чтений ещё не было.
- Режим **По частоте чтения** использовал первый запуск пары Б. Dokan зарегистрировал 27 430 чтений. Минимум четыре обращения получили 1 882 страницы в 45 файлах, всего 61 199 534 байта (58,36 МиБ). Каждой выделили отдельный блок размером 32 КиБ или короче в конце файла. Для остальных данных использовали Dense с границами по содержимому до 256 КиБ. В следующем запуске 1 871 из этих страниц снова достигла порога. Ещё 184 достигли его только во втором запуске.
- Экономия составила 304 902 791 байт относительно папки и 12 235 592 байта (3,15%) относительно архива с пределом 32 КиБ. Режим **Только максимум** применил Dense ко всей игре и сэкономил ещё 637 368 байт. Для этого самого компактного архива замера FPS нет.

#### Две отдельные пары игровых запусков

Все четыре записи сделаны в режиме [Rust FPS](../src/native_fps.rs). Программа ждёт 15 секунд в фокусе игры и записывает 90 секунд. Она измеряет интервалы между успешными вызовами Present в DirectX для цепочки вывода с наибольшим числом событий. Число фактически показанных кадров и задержку ввода не измеряли.

Средний FPS равен числу интервалов, делённому на длительность в секундах. Для 1% low программа делит 1 000 на среднюю длительность самых медленных `ceil(N / 100)` интервалов в миллисекундах. Для p95 и p99 берётся элемент отсортированного ряда с округлением номера вверх. Минимальный и максимальный FPS рассчитаны по одному самому длинному и самому короткому интервалу. Процентные изменения вычислены до округления относительно первого запуска каждой пары.

| Пара и запуск | Интервалов | Секунд | Средний FPS | 1% low | Мин. / макс. FPS | p95 / p99, мс | Самый длинный, мс |
|---|---:|---:|---:|---:|---:|---:|---:|
| А · Папка Steam | 43 381 | 89,99898 | 482,02 | 158,87 | 1,55 / 1 329,96 | 2,8054 / 3,2752 | 645,6536 |
| А · GVA 32 КиБ | 42 907 | 89,99732 | 476,76 | 126,24 | 1,10 / 1 435,96 | 2,8407 / 3,3404 | 911,8179 |
| Б · GVA 32 КиБ, новый запуск | 43 337 | 89,99824 | 481,53 | 140,08 | 1,11 / 1 224,44 | 2,7603 / 3,1875 | 901,7641 |
| Б · По частоте чтения | 43 218 | 89,99924 | 480,20 | 134,24 | 1,02 / 1 380,45 | 2,8113 / 3,2884 | 978,5697 |

**Пара А.** Сравнили исходную установку с прежним GVA через Dokan. Средний FPS изменился на **−1,09%**, 1% low на **−20,54%**. Для этих запусков сохранились только итоги за всю запись. Выделить отрезок 65–90 секунд из них нельзя. Самые длинные интервалы вычислены по сохранённому минимальному FPS.

**Пара Б.** Сравнили два варианта GVA через Dokan. Архив с пределом 32 КиБ проверили повторно. Первый запуск выполнен из приложения, второй — тестовой командой с тем же кодом запуска Steam. Средний FPS изменился на **−0,28%**, 1% low на **−4,17%**. Самые длинные интервалы начались через 9,15445 и 8,18946 с соответственно. В полных результатах учтены все интервалы.

#### Пара Б · отрезок 65–90 секунд

Проверили непрерывность интервалов в двух покадровых CSV, пересчитали показатели и сверили со сводками. [Расчёт](../src/monitor.rs) ведётся в тиках по 100 нс от первого Present каждой записи. В выборку входят только полные интервалы, начавшиеся не раньше 65,0000000 с. Пересекающий границу интервал исключён. Отдельные просадки внутри отрезка не удаляли.

| Вариант | Начало, с | Интервалов | Секунд | Средний FPS | 1% low | Мин. / макс. FPS | p95 / p99, мс | Самый длинный, мс |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| GVA 32 КиБ | 65,0024413 | 12 188 | 24,9957956 | 487,60 | 262,22 | 53,01 / 1 194,60 | 2,8073 / 3,2417 | 18,8639 |
| По частоте чтения | 65,0010775 | 12 159 | 24,9981621 | 486,40 | 248,76 | 49,91 / 1 257,23 | 2,8695 / 3,3485 | 20,0358 |

На этом отрезке средний FPS изменился на **−0,25%**, 1% low на **−5,14%**. Здесь показан конец тех же двух запусков. Обе ранние просадки остались за границей выборки. Дополнительных независимых запусков этот срез не даёт.

В обоих сеансах пары Б GameVault предварительно загрузил 0 байт. Кэш Windows не сбрасывали. За всё время подключения Dokan зарегистрировал 27 430 и 27 723 чтения, из архивов прочитано 185 622 741 и 201 943 819 байт соответственно. В обоих журналах нет ошибок чтения и операций записи, временные папки удалены. Порядок испытаний был фиксированным, действия игрока могли отличаться. Даже два запуска одного архива 32 КиБ дали разные результаты. Для выводов о плавности нужны повторные замеры одной сцены с чередованием режимов.

### Прежние замеры размера

| Данные | До, байт | После, байт | Изменение |
|---|---:|---:|---:|
| How to Fish · Windows LZX, отбор по правилам CompactGUI | 680 800 047 | 409 574 980 | −39,84% |
| How to Fish · GVA Adaptive | 680 800 047 | 391 209 653 | −42,54% |
| How to Fish · GVA Dense | 680 800 047 | 378 774 133 | −44,36% |

Для 346 файлов How to Fish воспроизвели правила отбора [CompactGUI](https://github.com/IridiumIO/CompactGUI) и применили LZX из Windows. Итоговый размер составил 390,60 МиБ. Архив GVA Dense занял 361,23 МиБ, то есть на 30 800 847 байт или **7,52% меньше результата LZX**. Разница в экономии относительно исходной папки составила 4,52 процентного пункта. Обычный режим сжатия папки GameCompress в более раннем тесте с консервативным отбором дал 446,3 МиБ. Это другой режим.

### Прежние замеры частоты кадров

How to Fish запускали по одному разу из папки Steam и из GVA Dense в экспериментальном лаунчере 0.6. PresentMon фиксировал интервалы между кадрами. Задержка при загрузке попала в разные части записей. После просмотра выбрали одинаковый центральный участок длиной 30 секунд из каждой минутной выборки. В исходных записях это интервал с 21-й по 51-ю секунду. Внутри интервала отдельные кадры не отбрасывали.

| Игровой отрезок | Обычная папка | GVA Dense |
| --- | ---: | ---: |
| Средний FPS | 482,86 | 476,15 |

Разница составила −1,39%. Выборка не описывает запуск и весь игровой сеанс. Действия игрока и состояние кэша могли различаться. Для надёжной оценки нужны повторные замеры.
