//! Small, consistent single-stroke icons. No dependency on an installed icon font.
use crate::paint::Surface;
#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    Grid,
    Chart,
    Cpu,
    Cube,
    Help,
    Minus,
    Close,
    Reload,
    Plus,
    Folder,
    Play,
    Drive,
    Down,
    Pulse,
    Screen,
    Check,
    Left,
    Right,
    Clock,
    Search,
    Compress,
    Undo,
    Info,
    Sliders,
    Remove,
    Memory,
    Shield,
    Stop,
    File,
    Expand,
    Settings,
}
impl Surface {
    pub fn mark(&self, x: i32, y: i32, size: i32) {
        let k = size as f32 / 32.;
        let face = |points: &[(i32, i32)], col| {
            self.polygon(
                &points
                    .iter()
                    .map(|(u, v)| (x as f32 + *u as f32 * k, y as f32 + *v as f32 * k))
                    .collect::<Vec<_>>(),
                col,
            )
        };
        face(
            &[
                (2, 8),
                (16, 0),
                (30, 8),
                (24, 12),
                (16, 7),
                (8, 12),
                (2, 15),
            ],
            0x76fbe0,
        );
        face(
            &[(2, 8), (8, 12), (8, 20), (16, 25), (16, 32), (2, 24)],
            0x32d4b8,
        );
        face(
            &[
                (16, 25),
                (24, 20),
                (24, 18),
                (15, 18),
                (15, 13),
                (30, 13),
                (30, 24),
                (16, 32),
            ],
            0x45ebc4,
        );
        face(&[(16, 25), (30, 17), (30, 24), (16, 32)], 0x17b3ba);
    }
    pub fn icon(&self, which: Icon, x: i32, y: i32, size: i32, color: u32) {
        use Icon::*;
        let k = size as f32 / 24.;
        let weight = (1.9 * k).max(1.25);
        let xy = |&(u, v): &(i32, i32)| (x as f32 + u as f32 * k, y as f32 + v as f32 * k);
        let line =
            |pts: &[(i32, i32)]| self.line(&pts.iter().map(xy).collect::<Vec<_>>(), color, weight);
        let fill =
            |pts: &[(i32, i32)]| self.polygon(&pts.iter().map(xy).collect::<Vec<_>>(), color);
        let arc = |u, v, r: i32, a, b| {
            let (px, py) = xy(&(u, v));
            self.arc(px, py, k * r as f32, a, b, color, weight)
        };
        let circle = |u, v, r| arc(u, v, r, 0., 360.);
        let boxy = |u: i32, v: i32, w: i32, h: i32| {
            line(&[
                (u + 1, v),
                (u + w - 1, v),
                (u + w, v + 1),
                (u + w, v + h - 1),
                (u + w - 1, v + h),
                (u + 1, v + h),
                (u, v + h - 1),
                (u, v + 1),
                (u + 1, v),
            ]);
        };
        match which {
            Grid => {
                for a in [3, 14] {
                    for b in [3, 14] {
                        boxy(a, b, 7, 7)
                    }
                }
            }
            Chart => {
                line(&[(3, 3), (3, 21), (22, 21)]);
                for (u, v) in [(8, 13), (13, 6), (18, 10)] {
                    line(&[(u, 17), (u, v)])
                }
            }
            Cpu => {
                boxy(5, 5, 14, 14);
                boxy(9, 9, 6, 6);
                for a in [9, 15] {
                    line(&[(a, 2), (a, 5)]);
                    line(&[(a, 19), (a, 22)]);
                    line(&[(2, a), (5, a)]);
                    line(&[(19, a), (22, a)]);
                }
            }
            Cube => {
                line(&[
                    (2, 7),
                    (12, 2),
                    (22, 7),
                    (22, 17),
                    (12, 22),
                    (2, 17),
                    (2, 7),
                    (12, 12),
                    (22, 7),
                ]);
                line(&[(12, 12), (12, 22)]);
                line(&[(7, 5), (17, 10)])
            }
            Help => {
                circle(12, 12, 10);
                arc(12, 10, 3, 200., 248.);
                line(&[(12, 13), (12, 14)]);
                line(&[(12, 17), (12, 17)])
            }
            Minus => line(&[(5, 12), (19, 12)]),
            Close => {
                line(&[(5, 5), (19, 19)]);
                line(&[(5, 19), (19, 5)])
            }
            Reload => {
                arc(12, 12, 8, -40., 267.);
                line(&[(20, 3), (20, 8), (15, 8)]);
                line(&[(4, 21), (4, 16), (9, 16)]);
                arc(12, 12, 8, 140., 128.)
            }
            Plus => {
                line(&[(4, 12), (20, 12)]);
                line(&[(12, 4), (12, 20)])
            }
            Folder => {
                line(&[
                    (2, 6),
                    (3, 4),
                    (10, 4),
                    (13, 7),
                    (21, 7),
                    (22, 8),
                    (22, 19),
                    (21, 20),
                    (3, 20),
                    (2, 19),
                    (2, 6),
                ]);
                line(&[(2, 10), (22, 10)])
            }
            Play => fill(&[(5, 3), (6, 2), (22, 12), (6, 22), (5, 21)]),
            Drive => {
                line(&[(2, 13), (6, 4), (18, 4), (22, 13)]);
                boxy(2, 13, 20, 7);
                line(&[(15, 16), (15, 17)]);
                line(&[(18, 16), (18, 17)])
            }
            Down => {
                line(&[(5, 8), (12, 15), (19, 8)]);
                line(&[(5, 15), (12, 22), (19, 15)]);
            }
            Pulse => line(&[(1, 12), (6, 12), (9, 4), (14, 20), (17, 12), (23, 12)]),
            Screen => {
                boxy(2, 3, 20, 14);
                line(&[(12, 17), (12, 21)]);
                line(&[(8, 21), (16, 21)])
            }
            Check => line(&[(4, 12), (10, 18), (21, 6)]),
            Left => line(&[(15, 5), (8, 12), (15, 19)]),
            Right => line(&[(9, 5), (16, 12), (9, 19)]),
            Clock => {
                circle(12, 13, 8);
                line(&[(12, 13), (12, 8)]);
                line(&[(9, 2), (15, 2)]);
                line(&[(18, 7), (20, 5)])
            }
            Search => {
                circle(10, 10, 7);
                line(&[(15, 15), (21, 21)])
            }
            Compress => {
                line(&[(3, 3), (9, 9), (3, 9)]);
                line(&[(9, 9), (9, 3)]);
                line(&[(21, 21), (15, 15), (21, 15)]);
                line(&[(15, 15), (15, 21)]);
            }
            Undo => {
                line(&[(9, 5), (3, 11), (9, 17)]);
                line(&[(3, 11), (15, 11)]);
                arc(15, 17, 6, -90., 110.)
            }
            Info => {
                circle(12, 12, 10);
                line(&[(12, 11), (12, 17)]);
                line(&[(12, 7), (12, 7)])
            }
            Sliders => {
                for (a, b) in [(6, 8), (12, 16), (18, 9)] {
                    line(&[(3, a), (b - 2, a)]);
                    circle(b, a, 2);
                    line(&[(b + 2, a), (21, a)])
                }
            }
            Remove => {
                line(&[(3, 6), (21, 6)]);
                line(&[(6, 6), (7, 21), (17, 21), (18, 6)]);
                line(&[(9, 6), (9, 3), (15, 3), (15, 6)]);
                line(&[(10, 10), (10, 17)]);
                line(&[(14, 10), (14, 17)])
            }
            Memory => {
                boxy(2, 6, 20, 12);
                for u in [6, 10, 14, 18] {
                    line(&[(u, 10), (u, 14)]);
                    line(&[(u, 18), (u, 20)])
                }
            }
            Shield => {
                line(&[
                    (12, 2),
                    (21, 6),
                    (20, 15),
                    (17, 19),
                    (12, 22),
                    (7, 19),
                    (4, 15),
                    (3, 6),
                    (12, 2),
                ]);
                line(&[(8, 12), (11, 15), (16, 9)])
            }
            Stop => fill(&[(5, 5), (19, 5), (19, 19), (5, 19)]),
            File => {
                line(&[(5, 2), (14, 2), (20, 8), (20, 22), (5, 22), (5, 2)]);
                line(&[(14, 2), (14, 8), (20, 8)]);
                line(&[(9, 13), (16, 13)]);
                line(&[(9, 17), (14, 17)])
            }
            Expand => {
                line(&[(10, 4), (4, 4), (4, 10)]);
                line(&[(4, 4), (10, 10)]);
                line(&[(14, 20), (20, 20), (20, 14)]);
                line(&[(20, 20), (14, 14)])
            }
            Settings => {
                circle(12, 12, 4);
                circle(12, 12, 8);
                for a in 0..8 {
                    let t = std::f32::consts::FRAC_PI_4 * a as f32;
                    let p = |v: f32| {
                        (
                            (12. + v * t.cos()).round() as i32,
                            (12. + v * t.sin()).round() as i32,
                        )
                    };
                    line(&[p(8.), p(10.)])
                }
            }
        }
    }
}
