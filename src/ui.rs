//! Native single-pass UI. Only invalidated controls and state changes trigger a frame.
use crate::{
    app::{
        Action::{self, *},
        App, Hotspot, SETTINGS,
    },
    engine::bytes,
    icons::Icon as I,
    library::Game,
    monitor::Stats,
    paint::{Align, Box2, Surface},
};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*};
pub const W: i32 = 1140;
pub const H: i32 = 758;
const BG: u32 = 0x0d1016;
const SIDE: u32 = 0x12161e;
const PANEL: u32 = 0x171c25;
const EDGE: u32 = 0x282f3b;
const BTN: u32 = 0x202733;
const HOVER: u32 = 0x2a3444;
const FG: u32 = 0xf2f5fc;
const MUT: u32 = 0xa2adbf;
const DIM: u32 = 0x79879d;
const ACC: u32 = 0x55eac3;
const TINT: u32 = 0x173330;
const BLUE: u32 = 0x95b5ff;
const GOLD: u32 = 0xffc57b;
const X: i32 = 330;
const R: i32 = 1114;
const N: i32 = R - X;
const DOKAN_REQUIREMENT: &str =
    "Для запуска игр из GVA требуется драйвер Dokan 2.x x64 версии 2.3.1.1000 или новее.";

struct Ui {
    s: Surface,
    hits: Vec<Hotspot>,
    mouse: (i32, i32),
    focus: Option<usize>,
}
impl Ui {
    fn hit(&mut self, [x, y, w, h]: Box2, a: Action) -> bool {
        let hot = self.focus == Some(self.hits.len())
            || self.mouse.0 >= x
                && self.mouse.0 < x + w
                && self.mouse.1 >= y
                && self.mouse.1 < y + h;
        self.hits.push(Hotspot(
            RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            },
            a,
        ));
        hot
    }
    fn button(&mut self, b: Box2, ic: I, msg: &str, a: Action, primary: bool, enabled: bool) {
        let [x, y, w, h] = b;
        let hot = enabled && self.hit(b, a);
        let (bg, line, fg) = if !enabled {
            (0x161b23, 0x222936, 0x778195)
        } else if primary {
            let col = if hot { 0x86ffdb } else { ACC };
            (col, col, 0x09261f)
        } else if hot {
            (HOVER, 0x465469, FG)
        } else {
            (BTN, 0x343d4c, FG)
        };
        self.s.panel(b, if h >= 40 { 10 } else { 8 }, bg, line);
        let sz = if h >= 40 { 18 } else { 16 };
        if msg.is_empty() {
            self.s.icon(ic, x + (w - sz) / 2, y + (h - sz) / 2, sz, fg);
            return;
        }
        let px = if h >= 40 { 15 } else { 14 };
        let pad = ((w - self.s.width(msg, px, true) - sz - 8) / 2).max(7);
        self.s.icon(ic, x + pad, y + (h - sz) / 2, sz, fg);
        self.s.left(
            [x + pad + sz + 8, y - 1, w - pad - sz - 11, h],
            px,
            fg,
            true,
            msg,
        );
    }
    fn ghost(&mut self, b: Box2, i: I, a: Action) {
        let hot = self.hit(b, a);
        let [x, y, w, h] = b;
        if hot {
            self.s.rect(b, 8, if a == Hide { 0xb83c4f } else { HOVER })
        }
        self.s.icon(
            i,
            x + (w - 20) / 2,
            y + (h - 20) / 2,
            20,
            if hot { FG } else { MUT },
        );
    }
    fn toggle(&mut self, x: i32, y: i32, on: bool, a: Action, enabled: bool) {
        let hot = enabled && self.hit([x - 6, y - 6, 52, 34], a);
        self.s.rect(
            [x, y, 40, 22],
            11,
            if on {
                ACC
            } else if hot {
                0x5c6e86
            } else {
                0x394556
            },
        );
        self.s.rect(
            [x + if on { 21 } else { 3 }, y + 3, 16, 16],
            8,
            if on { 0x112f2b } else { FG },
        );
    }
    fn radio(&self, x: i32, y: i32, on: bool) {
        self.s
            .rect([x, y, 16, 16], 8, if on { ACC } else { 0x647189 });
        self.s
            .rect([x + 2, y + 2, 12, 12], 6, if on { TINT } else { PANEL });
        if on {
            self.s.rect([x + 4, y + 4, 8, 8], 4, ACC)
        }
    }
    fn heading(&self, x: i32, y: i32, ic: I, name: &str) {
        self.s.icon(ic, x, y + 3, 20, ACC);
        self.s.left([x + 29, y, 230, 25], 17, FG, true, name)
    }
    fn header(&mut self, a: &App) {
        self.s.rect([0, 0, W, 68], 0, SIDE);
        self.s.rect([0, 67, W, 1], 0, EDGE);
        self.s.mark(21, 16, 36);
        self.s.left([66, 0, 200, 65], 22, FG, true, "GameCompress");
        for (id, x, w, ic, label) in [
            (0, 237, 96, I::Grid, "Обзор"),
            (1, 338, 132, I::Chart, "До и после"),
            (2, 475, 137, I::Cpu, "Компьютер"),
            (3, 617, 108, I::Cube, "Архивы"),
            (SETTINGS, 730, 127, I::Settings, "Настройки"),
        ] {
            let b = [x, 10, w, 48];
            let hot = self.hit(b, Tab(id));
            let sel = if a.tab == 4 { id == 0 } else { a.tab == id };
            if hot {
                self.s.rect(b, 9, BTN)
            }
            let fg = if sel {
                ACC
            } else if hot {
                FG
            } else {
                MUT
            };
            if sel {
                self.s.rect([x + 7, 65, w - 14, 3], 1, ACC)
            }
            self.s.icon(ic, x + 11, 24, 19, fg);
            self.s.left([x + 39, 0, w - 39, 66], 15, fg, true, label);
        }
        let status = if a.busy {
            "В работе"
        } else if a.active.is_some() {
            "В игре"
        } else {
            "Тихий режим"
        };
        self.s
            .rect([873, 30, 7, 7], 4, if a.busy { GOLD } else { ACC });
        self.s.left([889, 0, 98, 66], 13, MUT, false, status);
        self.ghost([990, 14, 40, 40], I::Help, Help);
        self.s.rect([1040, 24, 1, 20], 0, EDGE);
        self.ghost([1050, 14, 38, 40], I::Minus, Minimize);
        self.ghost([1090, 14, 38, 40], I::Close, Hide);
    }
    fn sidebar(&mut self, a: &App) {
        self.s.rect([0, 68, 304, H - 68], 0, SIDE);
        self.s.rect([303, 68, 1, H - 68], 0, EDGE);
        self.s.left([21, 86, 125, 40], 19, FG, true, "Библиотека");
        self.s.rect([141, 96, 29, 21], 7, EDGE);
        self.s.text(
            [141, 95, 29, 22],
            13,
            MUT,
            true,
            Align::Mid,
            &a.games.len().to_string(),
        );
        self.button(
            [181, 89, 108, 35],
            I::Reload,
            "Обновить",
            Rescan,
            false,
            !a.busy,
        );
        for (i, g) in a.games.iter().enumerate().skip(a.page * 8).take(8) {
            let y = 140 + (i % 8) as i32 * 61;
            let sel = i == a.idx;
            let hot = self.hit([13, y, 237, 57], Select(i));
            let guarded = g.protection().is_some() || g.workshop_owner.is_some();
            let over = !a.busy
                && self.hit(
                    [250, y, 41, 57],
                    if guarded { Select(i) } else { Toggle(i) },
                );
            let b = [13, y, 278, 57];
            if sel {
                self.s
                    .panel(b, 11, if hot { 0x20413d } else { 0x19312f }, 0x2b5750)
            } else if hot || over {
                self.s.rect(b, 11, BTN)
            }
            let cover = [23, y + 7, 34, 43];
            if !self.s.photo(&a.art, g.steam, cover, 6) {
                self.s.gradient(cover, 6, 0xff225052, 0xff24314b, 1.);
                self.s.text(
                    cover,
                    19,
                    ACC,
                    true,
                    Align::Mid,
                    &g.name.chars().take(1).collect::<String>(),
                );
            }
            self.s.left(
                [69, y + 5, 181, 25],
                15,
                FG,
                true,
                &g.name.replace("Grand Theft Auto V ", "GTA V "),
            );
            let sub = if a.active == Some(i) {
                "В игре"
            } else if a.armed == Some(i) {
                "Ожидание игры"
            } else if g.watch {
                "Наблюдение"
            } else {
                &g.source
            };
            self.s.left(
                [69, y + 29, 177, 22],
                13,
                if sel || g.watch { ACC } else { MUT },
                false,
                sub,
            );
            if guarded {
                self.s.icon(
                    I::Shield,
                    260,
                    y + 19,
                    19,
                    if sel || over { ACC } else { MUT },
                )
            } else {
                self.s.panel(
                    [261, y + 20, 17, 17],
                    5,
                    if g.watch { ACC } else { SIDE },
                    if g.watch || over { ACC } else { 0x69758a },
                );
                if g.watch {
                    self.s.icon(I::Check, 263, y + 22, 13, SIDE)
                }
            }
        }
        if a.games.len() > 8 {
            self.ghost([18, 626, 35, 32], I::Left, Prev);
            self.ghost([249, 626, 35, 32], I::Right, Next);
            self.s.text(
                [65, 626, 172, 32],
                14,
                MUT,
                false,
                Align::Mid,
                &format!("{}  /  {}", a.page + 1, a.games.len().div_ceil(8)),
            );
        }
        self.s.rect([19, 662, 264, 1], 0, EDGE);
        self.button(
            [13, 678, 82, 38],
            I::Plus,
            "Игра",
            Folder(true),
            false,
            !a.busy,
        );
        self.button(
            [101, 678, 92, 38],
            I::Folder,
            "Папка",
            Folder(false),
            false,
            !a.busy,
        );
        self.button(
            [199, 678, 92, 38],
            I::Play,
            "Ярлык",
            Shortcut,
            false,
            !a.busy && a.chain.is_none(),
        );
        self.s.text(
            [15, 722, 274, 28],
            12,
            DIM,
            false,
            Align::Mid,
            "Добавьте игру, папку или лаунчер",
        );
    }
    fn overview(&mut self, a: &App, g: &Game, changed: bool) {
        let b = [X, 90, N, 179];
        self.s.gradient(b, 16, 0xff172332, 0xff1a514b, 1.);
        if self.s.photo(&a.art, g.steam, b, 16) {
            self.s.gradient(b, 16, 0xff0a101a, 0x00091017, 0.93);
            self.s.gradient(b, 16, 0xeb101521, 0x000d131c, 0.79);
        } else {
            self.s.mark(955, 116, 124);
        }
        self.s.rect([356, 116, 7, 7], 4, ACC);
        self.s.left([372, 105, 400, 27], 14, FG, true, &g.source);
        self.s
            .left([354, 130, 570, 45], 34, 0xffffff, true, &g.name);
        self.s.left(
            [356, 175, 450, 24],
            14,
            0xd1d8e6,
            false,
            &g.root.to_string_lossy(),
        );
        self.button(
            [356, 211, 138, 39],
            if g.steam.is_some() {
                I::Play
            } else {
                I::Folder
            },
            if crate::storage::exists(g) && !crate::storage::updating(g) {
                "Играть · GVA"
            } else if g.steam.is_some() {
                "Играть"
            } else {
                "К папке"
            },
            Launch,
            true,
            !a.busy,
        );
        self.button(
            [504, 211, 124, 39],
            I::Shield,
            g.protection().or(g.guard.as_deref()).unwrap_or("Защита"),
            Protection,
            false,
            !a.busy,
        );
        if g.maps().is_some() {
            self.button(
                [638, 211, 133, 39],
                I::Folder,
                "Мастерская",
                Workshop,
                false,
                !a.busy,
            );
            self.button(
                [781, 211, 39, 39],
                I::Remove,
                "",
                Forget,
                false,
                !a.busy && !changed,
            );
        } else {
            self.button(
                [638, 211, 39, 39],
                I::Remove,
                "",
                Forget,
                false,
                !a.busy && !changed,
            );
        }
        let p = g.plan.as_ref();
        let choice = p.and_then(|v| v.choice());
        let full = p.and_then(|v| v.deep.as_ref());
        let archive = crate::storage::sizes(g);
        let size = if let Some((_, packed)) = archive {
            Some(packed)
        } else if changed {
            g.size_after
        } else {
            p.map(|v| v.size)
        };
        let saved = if let Some((before, after)) = archive {
            Some(bytes(before.saturating_sub(after)))
        } else if changed {
            g.size_before
                .zip(g.size_after)
                .map(|(x, y)| bytes(x.saturating_sub(y)))
        } else if let Some(d) = full {
            Some(bytes(d.target))
        } else {
            choice
                .or_else(|| p?.trials.iter().max_by(|a, b| a.saved.total_cmp(&b.saved)))
                .map(|v| format!("{:.1} %", v.saved * 100.))
        };
        self.s.panel([X, 284, N, 94], 13, PANEL, EDGE);
        for (i, (ic, col, tint, label, val)) in [
            (
                I::Drive,
                BLUE,
                0x222e48,
                if archive.is_some() {
                    "Архив GVA"
                } else {
                    "На диске"
                },
                size.map(bytes).unwrap_or_else(|| "—".into()),
            ),
            (
                I::Down,
                ACC,
                TINT,
                if archive.is_some() {
                    "Разница"
                } else if changed {
                    "Освобождено"
                } else if full.is_some() {
                    "После подбора"
                } else if choice.is_none() {
                    "Макс. на пробе"
                } else {
                    "Экономия на пробе"
                },
                saved.unwrap_or_else(|| "—".into()),
            ),
            (
                I::Sliders,
                GOLD,
                0x382e26,
                if archive.is_some() {
                    "Запуск"
                } else if changed {
                    "Состояние"
                } else if g.protection().is_some() {
                    "Защитный режим"
                } else if p.is_some_and(|v| v.manual.is_some()) {
                    "Выбор вручную"
                } else {
                    "Рекомендация"
                },
                if archive.is_some() {
                    "Dokan"
                } else if changed {
                    "Есть журнал"
                } else if g.protection().is_some() {
                    "Только анализ"
                } else if full.is_some() {
                    "По файлам"
                } else if p.is_none() {
                    "Нет анализа"
                } else {
                    choice.map(|v| v.name.as_str()).unwrap_or("Не сжимать")
                }
                .into(),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let x = X + 21 + i as i32 * 259;
            if i > 0 {
                self.s.rect([x - 21, 306, 1, 50], 0, 0x303743)
            }
            self.s.rect([x, 310, 42, 42], 12, tint);
            self.s.icon(ic, x + 10, 320, 22, col);
            self.s.left([x + 56, 301, 172, 26], 14, MUT, false, label);
            self.s.left(
                [x + 56, 326, 176, 35],
                if i == 2 { 21 } else { 24 },
                if i == 1 { ACC } else { FG },
                true,
                &val,
            );
        }
        self.s.panel([X, 393, 375, 206], 13, PANEL, EDGE);
        if let Some(reason) = g.protection() {
            self.heading(350, 411, I::Shield, "Совместимость");
            self.s.rect([581, 410, 106, 27], 8, TINT);
            self.s
                .text([581, 409, 106, 28], 13, ACC, true, Align::Mid, reason);
            for (i, (msg, on)) in [
                ("Анализ закрытой игры", true),
                ("Сбор FPS и чтений файлов", false),
                ("Новое сжатие игры", false),
            ]
            .into_iter()
            .enumerate()
            {
                let y = 453 + i as i32 * 31;
                self.s.icon(
                    if on { I::Check } else { I::Minus },
                    350,
                    y + 4,
                    17,
                    if on { ACC } else { DIM },
                );
                self.s.left([376, y, 218, 25], 14, FG, false, msg);
                self.s.text(
                    [589, y, 95, 25],
                    14,
                    if on { ACC } else { MUT },
                    true,
                    Align::Right,
                    if on {
                        "Доступен"
                    } else {
                        "Отключено"
                    },
                );
            }
            self.s.rect([350, 554, 335, 1], 0, EDGE);
            self.s.left(
                [350, 560, 335, 30],
                13,
                MUT,
                false,
                if g.fault.is_some() {
                    "Нажмите «Сбой» для просмотра причины"
                } else {
                    "Настройки античита остаются без изменений"
                },
            );
        } else {
            self.heading(350, 411, I::Pulse, "Наблюдение");
            if g.workshop_owner.is_none() {
                self.toggle(644, 413, g.watch, Toggle(a.idx), !a.busy)
            }
            for (i, (name, n, total)) in [
                ("Запись файлов, мин", g.coverage / 60, 120),
                ("Запуски с записью", g.passes as u64, 3),
            ]
            .into_iter()
            .enumerate()
            {
                let y = 449 + i as i32 * 45;
                self.s.left([350, y, 207, 24], 14, MUT, false, name);
                self.s.text(
                    [564, y, 120, 24],
                    14,
                    FG,
                    true,
                    Align::Right,
                    &format!("{n} / {total}"),
                );
                self.s.rect([350, y + 29, 335, 5], 3, 0x303a49);
                self.s.rect(
                    [350, y + 29, (335 * n.min(total) / total) as i32, 5],
                    3,
                    ACC,
                );
            }
            self.s.left(
                [350, 550, 335, 32],
                14,
                BLUE,
                false,
                &format!(
                    "{}   ·   Файлов замечено  {}",
                    if g.limited {
                        "Запись неполная"
                    } else if g.cold() {
                        "Только незамеченные"
                    } else {
                        "Баланс"
                    },
                    g.observed
                ),
            );
        }
        self.s.panel([720, 393, 394, 206], 13, PANEL, EDGE);
        self.heading(739, 411, I::Screen, "Игровой монитор");
        let auto = g.screen_id.is_none();
        let hot = !a.busy && self.hit([1029, 408, 66, 30], Screen(None));
        self.s.panel(
            [1029, 409, 66, 28],
            9,
            if auto {
                TINT
            } else if hot {
                HOVER
            } else {
                BTN
            },
            if auto || hot { 0x358e7c } else { EDGE },
        );
        self.s.text(
            [1029, 408, 66, 28],
            14,
            if auto { ACC } else { MUT },
            true,
            Align::Mid,
            "Авто",
        );
        if a.screens.len() > 2 {
            self.ghost([982, 405, 36, 35], I::Right, NextScreens)
        }
        let start = a.screen_page * 2;
        for (i, d) in a.screens.iter().enumerate().skip(start).take(2) {
            let y = 447 + (i % 2) as i32 * 54;
            let on = g.screen_id.as_ref() == Some(&d.id);
            let b = [737, y, 360, 48];
            let hot = !a.busy && self.hit(b, Screen(Some(i)));
            self.s.panel(
                b,
                9,
                if on {
                    TINT
                } else if hot {
                    BTN
                } else {
                    0x121720
                },
                if on {
                    0x318e7d
                } else if hot {
                    0x536273
                } else {
                    EDGE
                },
            );
            self.radio(750, y + 16, on);
            self.s.left([778, y, 138, 47], 15, FG, true, &d.model);
            self.s.text(
                [913, y, 106, 47],
                13,
                MUT,
                false,
                Align::Mid,
                &format!("{} × {}", d.width, d.height),
            );
            self.s.text(
                [1017, y, 67, 47],
                14,
                if on { ACC } else { BLUE },
                true,
                Align::Right,
                &format!("{:.0} Гц", d.hz),
            );
        }
        if a.screens.is_empty() {
            self.s.left(
                [740, 463, 340, 36],
                15,
                MUT,
                false,
                "Нет подключённых дисплеев",
            )
        }
        let (msg, col) = if !auto
            && !a
                .screens
                .iter()
                .any(|d| g.screen_id.as_ref() == Some(&d.id))
        {
            ("Монитор отключён. Выберите другой или «Авто».".into(), GOLD)
        } else if let Some(d) = &a.config {
            (
                format!(
                    "В игре   {} × {}   ·   {:.0} Гц   ·   {}",
                    d.width, d.height, d.hz, d.detail
                ),
                MUT,
            )
        } else if auto {
            ("Автовыбор по окну игры во время замера".into(), MUT)
        } else {
            ("Этот монитор выбран для текущей игры".into(), MUT)
        };
        self.s.left([739, 556, 357, 35], 13, col, false, &msg);
        self.s.icon(I::File, 332, 615, 17, DIM);
        self.s.left(
            [358, 607, 748, 32],
            14,
            MUT,
            false,
            &p.map(|p| {
                format!(
                    "Кандидаты   {}      /      Проба   {}      /      Время кадра   {:.2} мс",
                    bytes(p.candidates),
                    bytes(p.sample as u64),
                    p.budget
                )
            })
            .unwrap_or_else(|| "Выполните анализ после закрытия игры".into()),
        );
    }
    fn actions(&mut self, a: &App, g: &Game, changed: bool) {
        let free = !a.busy;
        if crate::storage::exists(g) {
            self.button(
                [X, 651, 230, 44],
                I::Cube,
                "Управлять GVA",
                Tab(3),
                true,
                free,
            );
            if crate::storage::updating(g) {
                self.s.left(
                    [587, 650, 510, 45],
                    14,
                    MUT,
                    false,
                    "После обновления нажмите «Сжать заново» в «Архивах».",
                );
            } else {
                self.button(
                    [572, 651, 182, 44],
                    I::Clock,
                    if a.armed == Some(a.idx) {
                        "Не ждать"
                    } else {
                        "Замер 90 с"
                    },
                    Test,
                    false,
                    free && g.protection().is_none() && g.guard.is_none(),
                );
                self.button(
                    [766, 651, 348, 44],
                    I::Play,
                    "Запустить из GVA",
                    PlayArchive,
                    false,
                    free && g.protection().is_none() && g.guard.is_none(),
                );
            }
            return;
        }
        let allow = g.protection().is_none();
        let offer_full = !changed
            && g.plan.as_ref().is_some_and(|p| {
                p.deep.is_none() && !p.waiting && !p.applicable() && p.candidates > 0
            });
        self.button(
            [X, 651, 170, 44],
            I::Clock,
            if a.armed == Some(a.idx) {
                "Не ждать"
            } else {
                "Замер 90 с"
            },
            Test,
            false,
            free && allow && g.workshop_owner.is_none(),
        );
        self.button(
            [512, 651, 161, 44],
            I::Search,
            "Анализ",
            Analyse,
            !changed && g.plan.is_none(),
            free && !changed,
        );
        self.button(
            [685, 651, 187, 44],
            if a.tab == 4 { I::Left } else { I::Sliders },
            if a.tab == 4 {
                "К обзору"
            } else {
                "Подробности"
            },
            More,
            false,
            free && g.plan.is_some(),
        );
        self.button(
            [884, 651, 230, 44],
            if changed { I::Undo } else { I::Compress },
            if changed {
                "Распаковать"
            } else if offer_full {
                "Полный подбор"
            } else {
                "Сжать папку"
            },
            if offer_full { Deep } else { Change },
            true,
            free && (changed
                || allow && (offer_full || g.plan.as_ref().is_some_and(|v| v.applicable()))),
        );
    }
    fn page_title(&self, title: &str, sub: &str) {
        self.s.left([X, 89, N, 43], 29, FG, true, title);
        self.s.left([X, 136, N, 27], 15, MUT, false, sub);
    }
    fn compare(&mut self, app: &App, g: &Game) {
        self.s.left([X, 89, 287, 43], 29, FG, true, "До и после");
        self.s.left([X, 136, 331, 27], 15, MUT, false, &g.name);
        let free = !app.busy && app.armed != Some(app.idx);
        let (full_a, full_b) = (g.before.as_ref(), g.after.as_ref());
        let tail_a = full_a.and_then(|t| t.from_65.as_deref());
        let tail_b = full_b.and_then(|t| t.from_65.as_deref());
        let can_trim = tail_a.is_some() || tail_b.is_some();
        let trimmed = can_trim && app.tail_fps;
        if can_trim {
            self.button(
                [557, 90, 187, 39],
                I::Chart,
                if trimmed {
                    "С 65-й секунды"
                } else {
                    "Все 90 секунд"
                },
                TailFps,
                trimmed,
                true,
            );
        }
        self.button(
            [757, 90, 149, 39],
            I::Pulse,
            "Rust FPS",
            NativeFps(true),
            !g.fps_presentmon,
            free,
        );
        self.button(
            [918, 90, 196, 39],
            I::Chart,
            "PresentMon",
            NativeFps(false),
            g.fps_presentmon,
            free,
        );
        if !g.fps_presentmon {
            self.s.text(
                [664, 134, 384, 30],
                14,
                MUT,
                false,
                Align::Right,
                "Автозамер при первом запуске до и после",
            );
            self.toggle(1060, 139, !g.fps_auto_off, AutoFps, !app.busy);
        } else {
            self.s.text(
                [664, 134, 450, 30],
                14,
                MUT,
                false,
                Align::Right,
                "Ручной замер FPS и доступных задержек",
            );
        }
        let sizes = crate::storage::sizes(g);
        self.s.panel([X, 182, N, 393], 14, PANEL, EDGE);
        for (x, l) in [
            (352, "Показатель"),
            (650, "До сжатия"),
            (875, "После сжатия"),
        ] {
            self.s.left([x, 188, 220, 36], 15, MUT, true, l)
        }
        let (a, b) = if trimmed {
            (tail_a, tail_b)
        } else {
            (full_a, full_b)
        };
        let trial = full_b.and_then(|t| t.trial_bytes);
        for (i, key) in [
            if trial.is_some() {
                "Оригинал / копия GVA"
            } else {
                "Размер на диске"
            },
            "Средний FPS",
            "1% low, FPS",
            "Минимум / максимум FPS",
            "Среднее время кадра, мс",
            "Кадр p95 / p99, мс",
            "До вывода на экран, мс",
            "От клика до вывода, мс",
            "Кадры и длительность",
            "Монитор",
        ]
        .iter()
        .enumerate()
        {
            let y = 229 + i as i32 * 34;
            if i % 2 == 0 {
                self.s.rect([338, y, N - 16, 34], 6, 0x1d2430)
            }
            self.s.left([352, y, 278, 33], 15, MUT, false, key);
            for (x, t, sz) in [
                (
                    650,
                    a,
                    sizes
                        .map(|p| p.0)
                        .or(g.size_before)
                        .or_else(|| g.plan.as_ref().map(|p| p.size)),
                ),
                (875, b, trial.or(sizes.map(|p| p.1)).or(g.size_after)),
            ] {
                let v = if i == 0 {
                    sz.map(bytes).unwrap_or_else(|| "—".into())
                } else {
                    metric(t, i - 1)
                };
                self.s.left(
                    [x, y, 211, 33],
                    15,
                    if v == "—" {
                        DIM
                    } else if x == 875 {
                        ACC
                    } else {
                        FG
                    },
                    true,
                    &v,
                );
            }
        }
        let note=match (a,b){
        (None,_)|(_,None) if trimmed=>"С 65-й секунды показаны только новые замеры. Для пустого столбца нужен повторный замер.".into(),
        (Some(a),Some(b)) if a.native!=b.native=>"Выбраны разные способы записи FPS. Для сравнения повторите замер одним способом.".into(),
        (Some(a),Some(b)) if a.exe!=b.exe||a.screen.label()!=b.screen.label()=>"Разные процессы или настройки монитора. Повторите замер.".into(),
        (Some(a),Some(_)) if a.p99*a.avg>4000.=>"До сжатия были сильные просадки. Повторите одну сцену для надёжного сравнения.".into(),
        (Some(_),Some(b)) if b.p99*b.avg>4000.=>"После сжатия были сильные просадки. Повторите замер или распакуйте папку.".into(),
        (Some(a),Some(b))=>format!("FPS   {:+.1}%     ·     1% low   {:+.1}%     ·     p99   {:+.2} мс",(b.avg/a.avg-1.)*100.,(b.low/a.low-1.)*100.,b.p99-a.p99),
        _ if g.protection().is_some()=>"В защитном режиме сбор FPS и обращений к файлам отключён.".into(),
        _ if !g.fps_presentmon=>"Rust измеряет интервалы Present в DirectX. Для замера задержек выберите PresentMon.".into(),
        _=>"Сравнивайте одну и ту же сцену. Данные о кликах зависят от поддержки игры.".into()
    };
        self.s.icon(I::Info, X + 2, 601, 18, BLUE);
        self.s
            .left([X + 31, 587, N - 31, 44], 14, BLUE, false, &note);
    }
    fn details(&mut self, a: &App, g: &Game, changed: bool) {
        let p = g.plan.as_ref().unwrap();
        self.page_title(
            "Анализ  ·  Windows",
            &format!(
                "{}     ·     {} файлов     ·     Проба {}     ·     L3 {}",
                g.name,
                p.files,
                bytes(p.sample as u64),
                bytes(p.l3 as u64)
            ),
        );
        self.button([766, 93, 129, 42], I::File, "Отчёт", Report, false, !a.busy);
        self.button(
            [906, 93, 208, 42],
            I::Search,
            "Полный подбор",
            Deep,
            false,
            !a.busy && !changed,
        );
        self.s.panel([X, 181, N, 305], 14, PANEL, EDGE);
        let deep = p.deep.as_ref();
        let editable =
            !a.busy && !changed && g.protection().is_none() && deep.is_none() && p.adaptive;
        let counts = p.distribution();
        for (x, l) in [
            (351, "Алгоритм"),
            (
                539,
                if deep.is_some() {
                    "Итог папки"
                } else {
                    "Проба"
                },
            ),
            (697, "МиБ/с"),
            (806, "p95, мкс"),
            (915, "ЦП, мкс/МиБ"),
            (1041, "Файлы"),
        ] {
            self.s.left(
                [x, 186, if x == 1041 { 69 } else { 126 }, 38],
                13,
                MUT,
                true,
                l,
            );
        }
        for (i, t) in p.trials.iter().enumerate().take(5) {
            let y = 230 + i as i32 * 49;
            let b = [339, y, 766, 46];
            let hot = editable && self.hit(b, Algorithm(t.code));
            let on = editable && t.code == p.manual;
            if on || hot || i % 2 == 0 {
                self.s.rect(
                    b,
                    8,
                    if on {
                        TINT
                    } else if hot {
                        HOVER
                    } else {
                        BTN
                    },
                )
            }
            if editable {
                self.radio(352, y + 15, on)
            }
            self.s.left(
                [if editable { 380 } else { 352 }, y, 157, 45],
                15,
                if on { ACC } else { FG },
                true,
                if i == 0 {
                    if editable {
                        "Авто / без сжатия"
                    } else {
                        "Без сжатия"
                    }
                } else {
                    &t.name
                },
            );
            if let Some(d) = deep {
                self.s
                    .left([539, y, 149, 45], 15, FG, true, &bytes(d.uniform[i]))
            } else {
                self.s.left(
                    [539, y, 79, 45],
                    15,
                    if i == 0 { DIM } else { ACC },
                    true,
                    &format!("{:.1} %", 100. * t.saved),
                );
                self.s.rect([606, y + 20, 67, 6], 3, 0x303a49);
                self.s.rect(
                    [606, y + 20, (67. * t.saved.clamp(0., 1.)) as i32, 6],
                    3,
                    ACC,
                );
            }
            for (x, v) in [(697, t.speed), (806, t.p95), (915, t.cpu)] {
                self.s
                    .left([x, y, 104, 45], 15, FG, false, &format!("{v:.1}"))
            }
            self.s.left(
                [1041, y, 60, 45],
                15,
                BLUE,
                true,
                &if p.adaptive {
                    counts[i].to_string()
                } else {
                    "—".into()
                },
            );
        }
        if p.trials.is_empty() {
            self.s.left(
                [351, 268, 708, 58],
                18,
                MUT,
                true,
                "Не найдено подходящих для пробы файлов",
            )
        }
        let summary = if let Some(d) = deep {
            format!(
                "Подбор по файлам    {}     ·     Минимум без ограничений чтения    {}",
                bytes(d.target),
                bytes(d.best)
            )
        } else {
            format!(
                "Автоподбор    {}     ·     Время кадра    {:.2} мс",
                p.trials
                    .iter()
                    .find(|t| t.code == p.selected && t.code.is_some())
                    .map(|v| v.name.as_str())
                    .unwrap_or("Не сжимать"),
                p.budget
            )
        };
        self.s.left([X + 2, 495, N - 3, 36], 17, FG, true, &summary);
        self.s.left([X+2,534,N-3,30],14,MUT,false,&if p.adaptive{format!("Без данных  {}    ·    Редкие  {}    ·    Обычные  {}    ·    Частые  {}    ·    Исключено по активности  {}",p.classes[0],p.classes[1],p.classes[2],p.classes[3],p.protected)}else{"Для распределения по файлам повторите анализ в новой версии.".into()});
        self.s.left([X+2,568,N-3,28],14,MUT,false,&format!("Пропущено  {}    ·    Ошибок  {}    ·    Скорость и задержки измерены на пробе, без запуска игры",p.skipped,p.errors));
        self.button(
            [X, 601, 221, 36],
            I::Shield,
            "Только незамеченные",
            Strategy(true),
            g.cold() && deep.is_none(),
            !a.busy && !changed,
        );
        self.button(
            [563, 601, 155, 36],
            I::Sliders,
            "Баланс",
            Strategy(false),
            !g.cold() && deep.is_none(),
            !a.busy && !changed,
        );
        self.s.left(
            [735, 598, 378, 40],
            14,
            BLUE,
            false,
            if p.waiting || g.cold() && !g.enough() {
                "Нужно 3 запуска и 120 минут записи"
            } else if deep.is_some() {
                "Выбран приоритет размера"
            } else {
                "Полный подбор даёт приоритет размеру"
            },
        );
    }
    fn hardware(&mut self, a: &App) {
        self.page_title(
            "Компьютер",
            if a.admin {
                "Параметры Windows   ·   Повышенные права"
            } else {
                "Параметры Windows   ·   Обычный запуск"
            },
        );
        self.button(
            [960, 95, 154, 42],
            I::Reload,
            "Обновить",
            Refresh,
            false,
            !a.busy,
        );
        self.s.panel([X, 181, N, 421], 14, PANEL, EDGE);
        if a.system.is_empty() {
            self.s.left(
                [352, 220, 690, 60],
                17,
                MUT,
                false,
                "Загрузка параметров системы…",
            )
        }
        for (i, (k, v)) in a.system.iter().take(12).enumerate() {
            let y = 192 + i as i32 * 33;
            if i % 2 == 0 {
                self.s.rect([339, y, 766, 33], 6, 0x1e2531)
            }
            self.s.icon(
                match i {
                    1..=3 => I::Cpu,
                    4 => I::Screen,
                    5..=8 => I::Memory,
                    9.. => I::Drive,
                    _ => I::Grid,
                },
                353,
                y + 8,
                17,
                if i == 1 || i == 3 || i == 5 { ACC } else { DIM },
            );
            self.s.left([384, y, 199, 32], 15, MUT, false, k);
            self.s.left([594, y, 500, 32], 15, FG, true, v);
        }
        self.s.panel([X, 618, N, 77], 12, PANEL, EDGE);
        self.heading(353, 630, I::Settings, "Автозапуск");
        self.s.left(
            [353, 660, 617, 24],
            14,
            MUT,
            false,
            "Запускать GameCompress в трее при входе в Windows",
        );
        self.toggle(1048, 645, a.auto, Auto, !a.busy);
    }
    fn settings(&mut self, a: &App) {
        self.page_title(
            "Настройки",
            "Проверка обновлений и скачивание выполняются только по вашей команде.",
        );
        self.s.text(
            [751, 95, 293, 32],
            14,
            MUT,
            false,
            Align::Right,
            "Запускать в трее вместе с Windows",
        );
        self.toggle(1060, 100, a.auto, Auto, !a.busy);

        self.s.panel([X, 178, N, 125], 14, PANEL, EDGE);
        self.heading(353, 192, I::Pulse, "Счётчик в игре");
        self.s.text(
            [623, 190, 405, 28],
            14,
            MUT,
            false,
            Align::Right,
            "FPS и 1% low  ·  замер Rust в оконном режиме",
        );
        self.toggle(1048, 193, a.hud.0, HudCorner(0), !a.busy);
        for (i, label) in [
            "Слева сверху",
            "Справа сверху",
            "Слева снизу",
            "Справа снизу",
        ]
        .iter()
        .enumerate()
        {
            let corner = i as u8 + 1;
            let x = 353 + i as i32 * 187;
            let b = [x, 240, 175, 42];
            let hot = !a.busy && self.hit(b, HudCorner(corner));
            let sel = a.hud.0 && a.hud.1 == corner;
            self.s.panel(
                b,
                9,
                if sel {
                    TINT
                } else if hot {
                    HOVER
                } else {
                    BTN
                },
                if sel { ACC } else { EDGE },
            );
            let col = if sel { ACC } else { FG };
            self.s.panel([x + 13, 253, 21, 15], 3, PANEL, col);
            self.s.rect(
                [
                    x + if i % 2 == 0 { 16 } else { 24 },
                    if i < 2 { 256 } else { 262 },
                    7,
                    3,
                ],
                1,
                col,
            );
            self.s.left([x + 44, 240, 130, 42], 14, col, true, label);
        }
        self.s.panel([X, 315, N, 112], 14, PANEL, EDGE);
        self.heading(353, 329, I::Cube, "GameCompress");
        self.s.text(
            [752, 329, 338, 25],
            15,
            ACC,
            true,
            Align::Right,
            concat!("Версия ", env!("CARGO_PKG_VERSION")),
        );
        self.button(
            [353, 368, 235, 40],
            I::Reload,
            "Проверить обновления",
            CheckLauncher,
            false,
            !a.busy,
        );
        self.button(
            [600, 368, 222, 40],
            I::Down,
            "Скачать обновление",
            UpdateLauncher,
            false,
            !a.busy,
        );
        self.s.text(
            [828, 371, 204, 33],
            14,
            MUT,
            false,
            Align::Right,
            "Разрешить UAC для FPS",
        );
        self.toggle(1048, 377, a.fps_uac, FpsUac, !a.busy);
        self.s.panel([X, 439, N, 169], 14, PANEL, EDGE);
        self.heading(353, 453, I::Drive, "Dokan · запуск игр");
        if let Some(s) = &a.dokan {
            let installed = s.installed.is_some();
            let mut state = match &s.installed {
                Some(v) if s.running => format!("Версия {v} · запущен"),
                Some(v) => format!("Версия {v} · остановлен"),
                None if s.can_install => "Не установлен".into(),
                None => "Статус неизвестен".into(),
            };
            if let Some(v) = &s.available {
                state.push_str(&format!("  ·  Доступна версия {v}"));
            }
            self.s.text(
                [618, 453, 472, 25],
                15,
                if s.running { ACC } else { MUT },
                true,
                Align::Right,
                &state,
            );
            self.s
                .left([353, 485, 737, 25], 15, FG, false, DOKAN_REQUIREMENT);
            self.s.left([353,511,737,25],14,MUT,false,if installed{"Тест сверит три диапазона с данными архива без запуска игры."}else{"Установите драйвер один раз с подтверждением Windows. Упаковка доступна без него."});
            self.button(
                [353, 550, 235, 40],
                I::Reload,
                "Проверить обновления",
                CheckDokan,
                false,
                !a.busy,
            );
            let install = a.can_install_dokan();
            if install {
                self.button(
                    [600, 550, 222, 40],
                    I::Shield,
                    if installed {
                        "Обновить Dokan"
                    } else {
                        "Установить Dokan"
                    },
                    InstallDokan,
                    true,
                    !a.busy,
                );
            }
            if installed {
                self.button(
                    [if install { 834 } else { 600 }, 550, 180, 40],
                    I::Pulse,
                    "Тест чтения",
                    ProbeDokan,
                    false,
                    !a.busy,
                );
            }
        }

        self.s.panel([X, 620, N, 75], 14, PANEL, EDGE);
        self.s.icon(I::Info, 353, 647, 19, ACC);
        self.button(
            [945, 638, 145, 37],
            I::Expand,
            "Подробнее",
            Diagnostics,
            false,
            !a.diagnostic.is_empty(),
        );
        self.s.text(
            [386, 632, 540, 51],
            15,
            MUT,
            false,
            Align::Paragraph,
            &a.diagnostic,
        );
    }
    fn archives(&mut self, a: &App) {
        let b = [X, 92, N, 171];
        self.s.gradient(b, 16, 0xff192838, 0xff184842, 1.);
        let steam = a
            .games
            .get(a.idx)
            .filter(|g| g.steam.is_some() && g.link.is_none() && g.workshop_owner.is_none());
        let managed = steam.is_some_and(crate::storage::exists);
        let updating = managed && steam.is_some_and(crate::storage::updating);
        if let Some(g) = steam {
            let enabled = !a.busy && a.chain.is_none();
            let safe = g.guard.is_none()
                && g.protection().is_none()
                && crate::protection::detected(g).is_none()
                && !g.changed();
            self.s.left([351, 103, 733, 40], 24, FG, true, &g.name);
            let detail = if updating {
                "Папка восстановлена. После обновления в Steam проверьте игру и сожмите её заново."
            } else if managed {
                "Запуск из GVA через Dokan. Перед обновлением верните файлы для Steam."
            } else if !safe {
                "Режим недоступен для защищённых игр или при активном сжатии Windows."
            } else {
                "После проверки заменим файлы игры архивом GVA. Для запуска понадобится Dokan."
            };
            self.s.left([351, 148, 742, 31], 15, FG, false, detail);
            if !managed || updating {
                self.button(
                    [351, 193, 221, 45],
                    I::Cube,
                    if updating {
                        "Сжать заново"
                    } else {
                        "Перенести в GVA"
                    },
                    StoreSteam,
                    true,
                    enabled && safe,
                );
                self.s.left(
                    [594, 197, 494, 35],
                    14,
                    MUT,
                    false,
                    if updating {
                        "Старый архив сохранён до проверки нового."
                    } else {
                        "Экспериментально · сделайте резервную копию."
                    },
                );
            } else {
                self.button(
                    [351, 193, 198, 45],
                    I::Play,
                    "Играть",
                    PlayArchive,
                    true,
                    enabled && safe,
                );
                self.button(
                    [561, 193, 228, 45],
                    I::Reload,
                    "Для обновления",
                    UpdateSteam,
                    false,
                    enabled,
                );
                self.button(
                    [801, 193, 284, 45],
                    I::Expand,
                    "Вернуть обычную папку",
                    RestoreSteam,
                    false,
                    enabled,
                );
            }
        } else {
            for (i, col) in [0x1e827c, 0x36b5a2, 0x74f4d0].into_iter().enumerate() {
                let y = 200. - i as f32 * 28.;
                self.s.polygon(
                    &[(917., y), (986., y - 32.), (1055., y), (986., y + 33.)],
                    col,
                );
                self.s.polygon(
                    &[(917., y), (986., y + 33.), (986., y + 45.), (917., y + 12.)],
                    0x269186,
                );
                self.s.polygon(
                    &[
                        (1055., y),
                        (986., y + 33.),
                        (986., y + 45.),
                        (1055., y + 12.),
                    ],
                    0x13796f,
                );
            }
            self.s
                .left([358, 114, 420, 48], 32, FG, true, "GameVault  +  GamePack");
            self.s.left(
                [358, 163, 491, 31],
                16,
                FG,
                false,
                "Собственные форматы GameCompress на Rust",
            );
            self.s.left(
                [358, 204, 482, 32],
                15,
                ACC,
                true,
                &a.games
                    .get(a.idx)
                    .map(|g| g.name.clone())
                    .unwrap_or_else(|| "Выберите игру в библиотеке".into()),
            );
        }
        self.s.panel([X, 280, N, 200], 14, PANEL, EDGE);
        self.heading(351, 299, I::Cube, "GameVault  ·  .gva");
        let selected = a.games.get(a.idx);
        let playable = selected.is_some_and(|g| {
            g.link.is_none()
                && g.workshop_owner.is_none()
                && g.guard.is_none()
                && g.protection().is_none()
        });
        self.button(
            [609, 294, 190, 36],
            I::Settings,
            "Настройки Dokan",
            Tab(SETTINGS),
            false,
            true,
        );
        if let Some(game) = selected {
            self.s.text(
                [840, 295, 193, 34],
                14,
                if game.dense { ACC } else { MUT },
                true,
                Align::Right,
                if game.dense {
                    "Только максимум"
                } else {
                    "По частоте чтения"
                },
            );
            self.toggle(1048, 301, game.dense, Dense, !a.busy);
        }
        self.s.left(
            [351, 338, 737, 26],
            15,
            MUT,
            false,
            if selected.is_some_and(|g| g.dense) {
                "Все данные сжимаются блоками до 256 КиБ. Профиль чтений не применяется."
            } else {
                "Часто читаемые участки — по 32 КиБ. Остальные — до 256 КиБ с полным поиском."
            },
        );
        self.s
            .left([351, 367, 737, 26], 15, MUT, false, DOKAN_REQUIREMENT);
        self.s.panel([X, 498, N, 197], 14, PANEL, EDGE);
        self.heading(351, 518, I::File, "GamePack  ·  .gpk");
        self.s.left(
            [351, 559, 738, 25],
            15,
            MUT,
            false,
            "Для одного файла. Подбирает размер блока и глубину поиска под процессор и память.",
        );
        self.s.left(
            [351, 588, 738, 25],
            15,
            MUT,
            false,
            "Проверка распаковывает данные в памяти и сверяет контрольную сумму.",
        );
        self.button(
            [918, 411, 174, 44],
            I::Play,
            "Играть из GVA",
            PlayArchive,
            true,
            !a.busy && playable && a.chain.is_none() && !managed,
        );
        for (y, all) in [(411, true), (627, false)] {
            for (i, (ic, l, cmd)) in [
                (
                    I::Cube,
                    if all {
                        "Упаковать игру"
                    } else {
                        "Упаковать файл"
                    },
                    "pack",
                ),
                (I::Shield, "Проверить", "verify"),
                (I::Expand, "Восстановить", "unpack"),
            ]
            .into_iter()
            .enumerate()
            {
                let action = if all { Vault(cmd) } else { Archive(cmd) };
                self.button(
                    if all {
                        [350 + i as i32 * 189, y, 178, 44]
                    } else {
                        [350 + i as i32 * 252, y, 238, 44]
                    },
                    ic,
                    l,
                    action,
                    i == 0,
                    !a.busy
                        && (!all
                            || i != 0
                            || (!managed && a.games.get(a.idx).is_some_and(|g| g.link.is_none()))),
                );
            }
        }
    }
    fn shortcut(&mut self, a: &App, g: &Game, l: &crate::chain::Link) {
        let session = a.chain.as_ref().filter(|v| v.owner == l.shortcut);
        let busy = a.busy;
        let managed = crate::resources::active(g);
        self.s
            .gradient([X, 92, N, 156], 16, 0xff192838, 0xff184842, 1.);
        self.s.left([354, 110, 475, 42], 30, FG, true, &g.name);
        self.s.left(
            [356, 160, 717, 26],
            15,
            MUT,
            false,
            &l.target.to_string_lossy(),
        );
        let label = if session.is_some() && l.download.pending() {
            format!(
                "Загрузка · {} из {} · {} файлов",
                bytes(l.download.done),
                bytes(l.download.total),
                l.download.needed
            )
        } else if let Some(c) = session {
            if c.game.is_some() {
                "Игра запущена".to_string()
            } else if managed && c.exited {
                if c.resource_watch.as_ref().is_some_and(|w| w.waiting()) {
                    "Ждём 30 секунд покоя перед повторной упаковкой".into()
                } else {
                    "Ждём закрытия лаунчера и завершения обновлений".into()
                }
            } else if c.resource_watch.as_ref().is_some_and(|w| w.updating) {
                "Обновление · после него ждём игру ещё 5 минут".into()
            } else {
                format!(
                    "Поиск игры  ·  {} мин {:02} с",
                    c.left() / 60,
                    c.left() % 60
                )
            }
        } else {
            crate::resources::summary(g)
                .unwrap_or_else(|| "После запуска ищем игру в течение 5 минут".to_owned())
        };
        self.s.left([356, 198, 550, 26], 15, ACC, true, &label);
        if session.is_some() {
            self.button(
                [862, 111, 225, 42],
                I::Stop,
                "Завершить сеанс",
                StopLink,
                false,
                !busy,
            )
        } else {
            self.button(
                [871, 111, 218, 42],
                I::Play,
                "Запустить ярлык",
                RunLink,
                true,
                !busy && a.chain.is_none(),
            )
        }
        self.s.panel([X, 264, N, 185], 14, PANEL, EDGE);
        self.heading(351, 284, I::Grid, "Связанная игра");
        let target = l.pending.as_ref().or(l.linked.as_ref());
        let title = target
            .and_then(|p| p.file_name())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "Игра пока не выбрана".into());
        self.s.left(
            [354, 328, 720, 28],
            19,
            if l.pending.is_some() { GOLD } else { FG },
            true,
            &title,
        );
        self.s.left(
            [354, 362, 728, 26],
            14,
            MUT,
            false,
            if l.evidence.is_empty() {
                "В первый раз подтвердите игру. При следующем запуске узнаем её по пути к EXE."
            } else {
                &l.evidence
            },
        );
        if l.pending.is_some() {
            self.button(
                [354, 396, 207, 37],
                I::Check,
                "Проверить связь",
                ConfirmLink,
                true,
                !busy,
            );
            self.button(
                [573, 396, 164, 37],
                I::Close,
                "Другая игра",
                DismissLink,
                false,
                !busy,
            );
        } else {
            self.button(
                [354, 396, 207, 37],
                I::Right,
                "Карточка игры",
                OpenLinked,
                false,
                !busy && l.linked.is_some(),
            );
        }
        self.button(
            [906, 396, 181, 37],
            I::Remove,
            "Убрать ярлык",
            Forget,
            false,
            !busy && a.chain.is_none() && !managed,
        );
        self.s.panel([X, 465, N, 230], 14, PANEL, EDGE);
        self.heading(351, 485, I::Pulse, "Папки ресурсов");
        self.s.text(
            [750, 482, 278, 34],
            14,
            if g.watch { ACC } else { MUT },
            true,
            Align::Right,
            "Наблюдать за файлами",
        );
        self.toggle(1048, 488, g.watch, Toggle(a.idx), !busy);
        self.s.left(
            [354, 525, 732, 25],
            14,
            MUT,
            false,
            if l.trace_note.is_empty() {
                "Учитываем открытия файлов лаунчером и подтверждённой игрой. Нужен доступ к ETW."
            } else {
                &l.trace_note
            },
        );
        let folder = l
            .folders
            .first()
            .map(|p| format!("{}  ·  {}", l.folders.len(), p.display()))
            .unwrap_or_else(|| {
                "Добавьте папку вручную или включите наблюдение перед запуском".to_owned()
            });
        self.s.left([354, 562, 731, 30], 16, FG, true, &folder);
        self.button(
            [354, 606, 202, 39],
            I::Folder,
            "Добавить папку",
            FindAssets,
            false,
            !busy && !managed,
        );
        self.button(
            [567, 606, 158, 39],
            I::Right,
            "Следующая",
            NextAsset,
            false,
            !busy && l.folders.len() > 1 && !managed,
        );
        self.button(
            [736, 606, 135, 39],
            I::Search,
            "Анализ",
            Sample,
            false,
            !busy && a.chain.is_none() && !l.folders.is_empty() && !managed,
        );
        self.button(
            [882, 606, 206, 39],
            if managed { I::Undo } else { I::Cube },
            if managed {
                "Вернуть файлы"
            } else {
                "Автосжатие GVA"
            },
            if managed {
                ReturnAssets
            } else {
                CompressAssets
            },
            true,
            !busy && a.chain.is_none() && (managed || crate::discovery::candidate(l)),
        );
        let detail = if let Some(s) = &l.scan {
            let mut t = format!("Найдено {} файлов · {}", s.count, bytes(s.bytes));
            if l.download.total > 0 {
                t += &format!(
                    "  /  Обновление · {} из {} · {} файлов",
                    bytes(l.download.done),
                    bytes(l.download.total),
                    l.download.needed
                );
            }
            t
        } else if managed {
            "Ресурсы будут восстановлены до открытия лаунчера.".into()
        } else {
            "Запустите ярлык. Сначала проверим процессы и папки, затем станет доступно сжатие."
                .into()
        };
        self.s.left([354, 655, 724, 26], 13, MUT, false, &detail);
    }
    fn draw(&mut self, a: &App) {
        self.header(a);
        self.sidebar(a);
        if a.tab == 2 {
            self.hardware(a)
        } else if a.tab == 3 {
            self.archives(a)
        } else if a.tab == SETTINGS {
            self.settings(a)
        } else if let Some(g) = a.games.get(a.idx).filter(|g| g.link.is_some()) {
            self.shortcut(a, g, g.link.as_ref().unwrap())
        } else if let Some(g) = a.games.get(a.idx) {
            let changed = g.changed();
            match a.tab {
                1 => self.compare(a, g),
                4 if g.plan.is_some() => self.details(a, g, changed),
                _ => self.overview(a, g, changed),
            }
            self.actions(a, g, changed);
        } else {
            self.s.mark(680, 216, 84);
            self.s.text(
                [X, 338, N, 56],
                30,
                FG,
                true,
                Align::Mid,
                "Добавьте первую игру",
            );
            self.s.text(
                [X, 403, N, 40],
                16,
                MUT,
                false,
                Align::Mid,
                "Выберите папку одной игры или добавьте всю библиотеку",
            );
            self.button(
                [615, 477, 214, 44],
                I::Folder,
                "Выбрать папку",
                Folder(true),
                true,
                !a.busy,
            );
        }
        self.s.rect([X, 713, N, 1], 0, EDGE);
        self.s
            .rect([X + 2, 733, 7, 7], 4, if a.busy { GOLD } else { ACC });
        let stop = a.busy && !a.packing;
        self.s.left(
            [X + 20, 716, if stop { 647 } else { 760 }, 39],
            14,
            MUT,
            false,
            &a.status,
        );
        if stop {
            self.button([1017, 719, 97, 32], I::Stop, "Стоп", Cancel, false, true)
        }
    }
}
fn metric(t: Option<&Stats>, i: usize) -> String {
    let Some(s) = t else { return "—".into() };
    match i {
        0 => format!("{:.1}", s.avg),
        1 => format!("{:.1}", s.low),
        2 => format!("{:.1}  /  {:.1}", s.min, s.max),
        3 => format!("{:.2}", 1000. / s.avg),
        4 => format!("{:.2}  /  {:.2}", s.p95, s.p99),
        5 => s
            .display
            .map(|v| format!("{v:.2}"))
            .unwrap_or("нет данных".into()),
        6 => s
            .input
            .map(|v| format!("{v:.2}  ·  {} кликов", s.clicks))
            .unwrap_or("нет данных".into()),
        7 => format!("{}  ·  {:.1} с", s.n, s.seconds),
        _ => format!(
            "{} × {} · {:.0} Гц",
            s.screen.width, s.screen.height, s.screen.hz
        ),
    }
}
unsafe fn render(dc: HDC, a: &mut App) {
    let ids: Vec<_> = a
        .games
        .iter()
        .skip(a.page * 8)
        .take(8)
        .filter_map(|g| g.steam)
        .collect();
    a.art.retain(
        &ids,
        if a.tab == 0 {
            a.games.get(a.idx).and_then(|g| g.steam)
        } else {
            None
        },
    );
    let mut ui = Ui {
        s: Surface::new(dc, a.scale, BG),
        hits: vec![],
        mouse: a.pointer,
        focus: a.focus,
    };
    ui.draw(a);
    a.hits = ui.hits;
    ui.s.finish(dc);
}
pub unsafe fn paint(hwnd: HWND, a: &mut App) {
    let mut ps = PAINTSTRUCT::default();
    let output = BeginPaint(hwnd, &mut ps);
    let dc = CreateCompatibleDC(output);
    let (w, h) = (
        (W as f32 * a.scale).round() as i32,
        (H as f32 * a.scale).round() as i32,
    );
    let bmp = CreateCompatibleBitmap(output, w, h);
    let prev = SelectObject(dc, bmp);
    render(dc, a);
    BitBlt(output, 0, 0, w, h, dc, 0, 0, SRCCOPY);
    SelectObject(dc, prev);
    DeleteObject(bmp);
    DeleteDC(dc);
    EndPaint(hwnd, &ps);
}
#[cfg(test)]
#[test]
#[ignore = "Render the launcher with a synthetic library for the README"]
fn preview() {
    unsafe {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::Graphics::GdiPlus as gp;
        let _runtime = crate::paint::Runtime::start().unwrap();
        let mut a = App::new(null_mut(), 1.).unwrap();
        a.screens = vec![crate::display::Screen {
            model: "Display 1".into(),
            width: 2560,
            height: 1440,
            hz: 144.,
            ..Default::default()
        }];
        a.auto = false;
        a.admin = false;
        a.config = None;
        a.games = [
            "Northwind Rally",
            "Orbit Station",
            "Ember Coast",
            "Silent Ridge",
            "Cloud Harbor",
            "Beyond the Valley",
        ]
        .iter()
        .enumerate()
        .map(|(i, name)| crate::library::Game {
            name: name.to_string(),
            root: std::path::PathBuf::from(r"D:\Games").join(name),
            source: if i % 2 == 0 { "Steam" } else { "Папка" }.into(),
            watch: matches!(i, 0 | 2),
            ..Default::default()
        })
        .collect();
        let g = &mut a.games[0];
        g.observed = 1682;
        g.coverage = 96 * 60;
        g.passes = 2;
        g.first_seen = 1;
        g.plan = Some(crate::engine::Plan {
            size: 28_400_000_000,
            files: 2814,
            candidates: 18_060_000_000,
            sample: 100_663_296,
            budget: 6.94,
            selected: Some(0),
            trials: vec![crate::engine::Trial {
                name: "XPRESS 4K".into(),
                code: Some(0),
                saved: 0.215,
                ..Default::default()
            }],
            ..Default::default()
        });
        a.status = "Демонстрационная библиотека  ·  Пример анализа игры".into();
        let folder = std::env::current_dir().unwrap().join("docs");
        std::fs::create_dir_all(&folder).unwrap();
        let out = GetDC(null_mut());
        a.dokan = Some(crate::drivers::status());
        a.diagnostic = a.dokan.as_ref().unwrap().message.clone();
        a.hud = (true, 1);
        for (name, tab, scale) in [
            ("launcher", 0, 1.0),
            ("settings", SETTINGS, 1.),
            ("comparison", 1, 1.),
        ] {
            a.tab = tab;
            a.scale = scale;
            let dc = CreateCompatibleDC(out);
            let bmp = CreateCompatibleBitmap(
                out,
                (W as f32 * scale).round() as i32,
                (H as f32 * scale).round() as i32,
            );
            let old = SelectObject(dc, bmp);
            render(dc, &mut a);
            SelectObject(dc, old);
            for h in &a.hits {
                assert!(h.0.left >= 0 && h.0.right <= W && h.0.bottom <= H);
            }
            let mut p = null_mut();
            assert_eq!(
                gp::GdipCreateBitmapFromHBITMAP(bmp, null_mut(), &mut p),
                gp::Ok
            );
            let cls = windows_sys::core::GUID::from_u128(0x557cf406_1a04_11d3_9a73_0000f81ef32e);
            let dest = folder.join(format!("{name}.png"));
            assert_eq!(
                gp::GdipSaveImageToFile(p.cast(), crate::wide(dest).as_ptr(), &cls, null()),
                gp::Ok
            );
            gp::GdipDisposeImage(p.cast());
            DeleteObject(bmp);
            DeleteDC(dc);
        }
        ReleaseDC(null_mut(), out);
    }
}
