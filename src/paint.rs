//! Windows renderer for the launcher. Geometry is in 96-dpi units. Text is
//! rasterized at the final device size, with a single GDI pass over the vectors.
#![allow(unsafe_op_in_unsafe_fn)]
use crate::{library, wide};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::{Gdi::*, GdiPlus as gp},
};

pub struct Runtime(usize);
impl Runtime {
    pub fn start() -> anyhow::Result<Self> {
        unsafe {
            let mut token = 0;
            let config = gp::GdiplusStartupInput {
                GdiplusVersion: 1,
                SuppressExternalCodecs: 1,
                ..Default::default()
            };
            anyhow::ensure!(
                gp::GdiplusStartup(&mut token, &config, null_mut()) == gp::Ok,
                "GDI+ недоступен"
            );
            Ok(Self(token))
        }
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { gp::GdiplusShutdown(self.0) }
    }
}

struct Picture(*mut gp::GpImage);
impl Drop for Picture {
    fn drop(&mut self) {
        unsafe {
            gp::GdipDisposeImage(self.0);
        }
    }
}
impl Picture {
    // Load only Steam's local cache. Keep a scaled in-memory copy, never the source file handle.
    fn read(path: &Path, w: i32, h: i32) -> Option<Self> {
        unsafe {
            let mut raw = null_mut();
            if gp::GdipCreateBitmapFromFile(wide(path).as_ptr(), &mut raw) != gp::Ok {
                return None;
            }
            let src = Self(raw.cast());
            let (mut sw, mut sh) = (0, 0);
            gp::GdipGetImageWidth(src.0, &mut sw);
            gp::GdipGetImageHeight(src.0, &mut sh);
            if sw == 0 || sh == 0 || sw > 8192 || sh > 8192 {
                return None;
            }
            let mut bmp = null_mut();
            if gp::GdipCreateBitmapFromScan0(w, h, 0, 0x26200A, null(), &mut bmp) != gp::Ok {
                return None;
            }
            let dst = Self(bmp.cast());
            let mut g = null_mut();
            if gp::GdipGetImageGraphicsContext(dst.0, &mut g) != gp::Ok {
                return None;
            }
            gp::GdipSetInterpolationMode(g, gp::InterpolationModeHighQualityBicubic);
            gp::GdipSetPixelOffsetMode(g, gp::PixelOffsetModeHalf);
            let zoom = (w as f32 / sw as f32).max(h as f32 / sh as f32);
            let (a, b) = (w as f32 / zoom, h as f32 / zoom);
            let y = (sh as f32 - b) * if w > h * 2 { 0.33 } else { 0.38 };
            let rc = gp::GdipDrawImageRectRect(
                g,
                src.0,
                0.,
                0.,
                w as f32,
                h as f32,
                (sw as f32 - a) / 2.,
                y,
                a,
                b,
                gp::UnitPixel,
                null(),
                0,
                null_mut(),
            );
            gp::GdipDeleteGraphics(g);
            (rc == gp::Ok).then_some(dst)
        }
    }
}
#[derive(Default)]
pub struct Art {
    // id, raster size; only current banner and visible library page survive between frames.
    cache: RefCell<HashMap<(u32, i32, i32), Option<Picture>>>,
}
impl Art {
    pub fn clear(&self) {
        self.cache.borrow_mut().clear()
    }
    pub fn retain(&self, ids: &[u32], selected: Option<u32>) {
        self.cache.borrow_mut().retain(|&(id, w, _), _| {
            if w > 160 {
                selected == Some(id)
            } else {
                ids.contains(&id)
            }
        });
    }
    fn find(id: u32, w: i32, h: i32) -> Option<Picture> {
        let dir = PathBuf::from(library::reg(
            winreg::enums::HKEY_CURRENT_USER,
            r"Software\Valve\Steam",
            "SteamPath",
        )?)
        .join(r"appcache\librarycache");
        let base = dir.join(id.to_string());
        let mut subs = vec![base.clone()];
        subs.extend(
            std::fs::read_dir(&base)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|v| v.file_type().is_ok_and(|t| t.is_dir()))
                .take(12)
                .map(|d| d.path()),
        );
        let names = if w > 160 {
            ["library_hero", "library_header", "header"]
        } else {
            ["library_600x900", "library_capsule", "header"]
        };
        for name in names {
            for p in subs
                .iter()
                .map(|s| s.join(format!("{name}.jpg")))
                .chain([dir.join(format!("{id}_{name}.jpg"))])
            {
                if p.is_file() {
                    if let Some(im) = Picture::read(&p, w, h) {
                        return Some(im);
                    }
                }
            }
        }
        None
    }
}
const fn op(c: u32) -> u32 {
    0xff000000 | c
}
fn bgr(c: u32) -> u32 {
    (c & 255) << 16 | (c & 0xff00) | c >> 16
}
pub type Box2 = [i32; 4];
struct Shape(*mut gp::GpPath);
impl Drop for Shape {
    fn drop(&mut self) {
        unsafe {
            gp::GdipDeletePath(self.0);
        }
    }
}
impl Shape {
    fn round([x, y, w, h]: Box2, r: i32) -> Self {
        unsafe {
            let mut p = null_mut();
            gp::GdipCreatePath(gp::FillModeWinding, &mut p);
            let d = (r * 2).min(w).min(h);
            if d < 1 {
                gp::GdipAddPathRectangleI(p, x, y, w, h);
            } else {
                for (px, py, a) in [
                    (x, y, 180.),
                    (x + w - d, y, 270.),
                    (x + w - d, y + h - d, 0.),
                    (x, y + h - d, 90.),
                ] {
                    gp::GdipAddPathArc(p, px as f32, py as f32, d as f32, d as f32, a, 90.);
                }
                gp::GdipClosePathFigure(p);
            }
            Self(p)
        }
    }
}
struct Brush(*mut gp::GpBrush);
impl Brush {
    fn solid(c: u32) -> Self {
        unsafe {
            let mut p = null_mut();
            gp::GdipCreateSolidFill(op(c), &mut p);
            Self(p.cast())
        }
    }
}
impl Drop for Brush {
    fn drop(&mut self) {
        unsafe {
            gp::GdipDeleteBrush(self.0);
        }
    }
}
struct Pen(*mut gp::GpPen);
impl Pen {
    fn new(c: u32, weight: f32) -> Self {
        unsafe {
            let mut p = null_mut();
            gp::GdipCreatePen1(op(c), weight, gp::UnitPixel, &mut p);
            gp::GdipSetPenStartCap(p, gp::LineCapRound);
            gp::GdipSetPenEndCap(p, gp::LineCapRound);
            gp::GdipSetPenLineJoin(p, gp::LineJoinRound);
            Self(p)
        }
    }
}
impl Drop for Pen {
    fn drop(&mut self) {
        unsafe {
            gp::GdipDeletePen(self.0);
        }
    }
}

#[derive(Clone, Copy)]
pub enum Align {
    Left,
    Mid,
    Right,
    Paragraph,
}
struct Label {
    bounds: Box2,
    px: i32,
    color: u32,
    bold: bool,
    align: Align,
    msg: String,
}
pub struct Surface {
    g: *mut gp::GpGraphics,
    scale: f32,
    labels: RefCell<Vec<Label>>,
}
impl Surface {
    pub unsafe fn new(dc: HDC, scale: f32, bg: u32) -> Self {
        let mut g = null_mut();
        gp::GdipCreateFromHDC(dc, &mut g);
        gp::GdipSetPageUnit(g, gp::UnitPixel);
        gp::GdipSetSmoothingMode(g, gp::SmoothingModeAntiAlias8x8);
        gp::GdipSetPixelOffsetMode(g, gp::PixelOffsetModeHalf);
        gp::GdipScaleWorldTransform(g, scale, scale, gp::MatrixOrderAppend);
        gp::GdipGraphicsClear(g, op(bg));
        Self {
            g,
            scale,
            labels: RefCell::new(vec![]),
        }
    }
    pub fn rect(&self, b: Box2, r: i32, c: u32) {
        unsafe {
            if b[2] <= 0 || b[3] <= 0 {
                return;
            }
            let shape = Shape::round(b, r);
            let brush = Brush::solid(c);
            gp::GdipFillPath(self.g, brush.0, shape.0);
        }
    }
    pub fn panel(&self, b: Box2, r: i32, fill: u32, stroke: u32) {
        self.rect(b, r, stroke);
        self.rect([b[0] + 1, b[1] + 1, b[2] - 2, b[3] - 2], r - 1, fill);
    }
    pub fn gradient(&self, b: Box2, r: i32, start: u32, end: u32, span: f32) {
        unsafe {
            let from = gp::PointF {
                X: b[0] as f32,
                Y: b[1] as f32,
            };
            let to = gp::PointF {
                X: from.X + b[2] as f32 * span,
                Y: from.Y,
            };
            let mut p = null_mut();
            gp::GdipCreateLineBrush(&from, &to, start, end, gp::WrapModeTileFlipXY, &mut p);
            let brush = Brush(p.cast());
            let s = Shape::round(b, r);
            gp::GdipFillPath(self.g, brush.0, s.0);
        }
    }
    pub fn photo(&self, art: &Art, id: Option<u32>, bounds: Box2, r: i32) -> bool {
        unsafe {
            let Some(id) = id else { return false };
            let [x, y, w, h] = bounds;
            let (rw, rh) = (
                (w as f32 * self.scale).round() as i32,
                (h as f32 * self.scale).round() as i32,
            );
            let mut refs = art.cache.borrow_mut();
            let Some(image) = refs
                .entry((id, rw, rh))
                .or_insert_with(|| Art::find(id, rw, rh))
            else {
                return false;
            };
            let mut brush = null_mut();
            if gp::GdipCreateTexture(image.0, gp::WrapModeTileFlipXY, &mut brush) != gp::Ok {
                return false;
            }
            let owned = Brush(brush.cast());
            let mut mat = null_mut();
            gp::GdipCreateMatrix2(
                w as f32 / rw as f32,
                0.,
                0.,
                h as f32 / rh as f32,
                x as f32,
                y as f32,
                &mut mat,
            );
            gp::GdipSetTextureTransform(brush, mat);
            gp::GdipDeleteMatrix(mat);
            let shape = Shape::round(bounds, r);
            gp::GdipFillPath(self.g, owned.0, shape.0) == gp::Ok
        }
    }
    pub fn line(&self, points: &[(f32, f32)], color: u32, width: f32) {
        unsafe {
            let points: Vec<_> = points
                .iter()
                .map(|&(x, y)| gp::PointF { X: x, Y: y })
                .collect();
            let pen = Pen::new(color, width);
            gp::GdipDrawLines(self.g, pen.0, points.as_ptr(), points.len() as i32);
        }
    }
    pub fn polygon(&self, points: &[(f32, f32)], color: u32) {
        unsafe {
            let points: Vec<_> = points
                .iter()
                .map(|&(x, y)| gp::PointF { X: x, Y: y })
                .collect();
            let brush = Brush::solid(color);
            gp::GdipFillPolygon(
                self.g,
                brush.0,
                points.as_ptr(),
                points.len() as i32,
                gp::FillModeWinding,
            );
        }
    }
    pub fn arc(&self, x: f32, y: f32, r: f32, start: f32, sweep: f32, color: u32, width: f32) {
        unsafe {
            let p = Pen::new(color, width);
            gp::GdipDrawArc(self.g, p.0, x - r, y - r, 2. * r, 2. * r, start, sweep);
        }
    }
    pub fn text(&self, bounds: Box2, px: i32, color: u32, bold: bool, align: Align, msg: &str) {
        self.labels.borrow_mut().push(Label {
            bounds,
            px,
            color,
            bold,
            align,
            msg: msg.to_string(),
        });
    }
    pub fn left(&self, bounds: Box2, px: i32, color: u32, bold: bool, msg: &str) {
        self.text(bounds, px, color, bold, Align::Left, msg)
    }
    pub fn width(&self, msg: &str, px: i32, bold: bool) -> i32 {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let f = CreateFontW(
                -(px as f32 * self.scale).round() as i32,
                0,
                0,
                0,
                if bold { 600 } else { 400 },
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                wide("Segoe UI").as_ptr(),
            );
            let prev = SelectObject(dc, f);
            let data = wide(msg);
            let mut size = windows_sys::Win32::Foundation::SIZE::default();
            GetTextExtentPoint32W(dc, data.as_ptr(), (data.len() - 1) as i32, &mut size);
            SelectObject(dc, prev);
            DeleteObject(f);
            DeleteDC(dc);
            (size.cx as f32 / self.scale).round() as i32
        }
    }
    pub fn finish(self, dc: HDC) {
        unsafe {
            let scale = self.scale;
            let labels = self.labels.take();
            drop(self);
            let mut fonts = HashMap::new();
            SetBkMode(dc, TRANSPARENT as i32);
            let pos = |n: i32| (n as f32 * scale).round() as i32;
            for l in labels {
                let [x, y, w, h] = l.bounds;
                let mut r = RECT {
                    left: pos(x),
                    top: pos(y),
                    right: pos(x + w),
                    bottom: pos(y + h),
                };
                let align = match l.align {
                    Align::Left | Align::Paragraph => DT_LEFT,
                    Align::Right => DT_RIGHT,
                    Align::Mid => DT_CENTER,
                };
                let weight = if l.bold && l.px > 24 {
                    700
                } else if l.bold {
                    600
                } else {
                    400
                };
                let msg = wide(&l.msg);
                let mut size = pos(l.px);
                let min = if l.px >= 18 {
                    pos(l.px - 3)
                } else {
                    pos(l.px - 1)
                };
                loop {
                    let font = *fonts.entry((size, weight)).or_insert_with(|| {
                        CreateFontW(
                            -size,
                            0,
                            0,
                            0,
                            weight,
                            0,
                            0,
                            0,
                            1,
                            0,
                            0,
                            5,
                            0,
                            wide("Segoe UI").as_ptr(),
                        )
                    });
                    let old = SelectObject(dc, font);
                    let mut ext = windows_sys::Win32::Foundation::SIZE::default();
                    GetTextExtentPoint32W(dc, msg.as_ptr(), (msg.len() - 1) as i32, &mut ext);
                    if matches!(l.align, Align::Paragraph)
                        || size <= min
                        || ext.cx <= r.right - r.left
                    {
                        SetTextColor(dc, bgr(l.color));
                        let layout = if matches!(l.align, Align::Paragraph) {
                            DT_WORDBREAK | DT_EDITCONTROL
                        } else {
                            DT_SINGLELINE | DT_VCENTER
                        };
                        DrawTextW(
                            dc,
                            msg.as_ptr(),
                            -1,
                            &mut r,
                            align | layout | DT_END_ELLIPSIS | DT_NOPREFIX,
                        );
                        SelectObject(dc, old);
                        break;
                    }
                    SelectObject(dc, old);
                    size -= 1;
                }
            }
            for f in fonts.into_values() {
                DeleteObject(f);
            }
            GdiFlush();
        }
    }
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            gp::GdipDeleteGraphics(self.g);
        }
    }
}
