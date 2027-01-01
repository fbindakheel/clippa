//! Annotation editor. Loaded only on request, in its own process.
//!
//! Annotations stay vector objects until export. Export always produces one flat bitmap, and
//! redacted pixels are replaced before any other effect can sample them.
use crate::config::Config;
use crate::gfx::*;
use crate::host::{self, Options, Style, View, WM_TARGET_LOST};
use crate::image::Image;
use crate::overlay;
use crate::ui::{Cursor, Kind, Ui, glyph};
use crate::win::{self, Rect};
use crate::{clipboard, codec, output, system, theme, worker};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

type P = (f32, f32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Select,
    Crop,
    Arrow,
    Rect,
    Ellipse,
    Pen,
    Highlight,
    Text,
    Marker,
    Blur,
    Pixelate,
    Redact,
    Picker,
}
const TOOLS: [(Tool, &str, u8); 12] = [
    (Tool::Select, "Select and move (V)", b'V'),
    (Tool::Crop, "Crop (C)", b'C'),
    (Tool::Arrow, "Arrow (A)", b'A'),
    (Tool::Rect, "Rectangle (R)", b'R'),
    (Tool::Ellipse, "Ellipse (E)", b'E'),
    (Tool::Pen, "Pen (P)", b'P'),
    (Tool::Highlight, "Highlighter (H)", b'H'),
    (Tool::Text, "Text (T)", b'T'),
    (Tool::Marker, "Numbered marker (N)", b'N'),
    (Tool::Blur, "Blur (B)", b'B'),
    (Tool::Pixelate, "Pixelate (X)", b'X'),
    (Tool::Redact, "Redact permanently (K)", b'K'),
];
const SWATCHES: [u32; 8] = [0xE5484D, 0xF5A524, 0xFFD60A, 0x30A46C, 0x3E8BFF, 0x8E4EC6, 0xFFFFFF, 0x111113];

/// One annotation in image pixels. Box-like tools use two corner points.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub tool: Tool,
    pub pts: Vec<P>,
    pub color: Color,
    pub w: f32,
    pub text: String,
    pub num: u32,
}
impl Shape {
    fn boxed(&self) -> RectF {
        let (a, b) = (self.pts[0], *self.pts.last().unwrap());
        rf(a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs())
    }
    /// Whole pixels touched by the box, rounded outwards so no edge pixel shows through.
    fn pixels(&self) -> Rect {
        let r = self.boxed();
        let (x, y) = (r.x.floor() as i32, r.y.floor() as i32);
        Rect::new(x, y, (r.r().ceil() as i32 - x).max(1), (r.b().ceil() as i32 - y).max(1))
    }
    fn font(&self) -> f32 {
        10.0 + self.w * 4.0
    }
    fn radius(&self) -> f32 {
        9.0 + self.w * 2.0
    }
    fn strength(&self) -> i32 {
        (self.w * 2.0).round().max(3.0) as i32
    }
    fn is_effect(&self) -> bool {
        matches!(self.tool, Tool::Blur | Tool::Pixelate)
    }
    fn bounds(&self) -> RectF {
        match self.tool {
            Tool::Text => {
                let (w, h) =
                    fx().measure(if self.text.is_empty() { " " } else { &self.text }, self.font(), SEMIBOLD, 1e5);
                rf(self.pts[0].0, self.pts[0].1, w, h)
            }
            Tool::Marker => {
                let r = self.radius();
                rf(self.pts[0].0 - r, self.pts[0].1 - r, 2.0 * r, 2.0 * r)
            }
            _ => {
                let (mut a, mut b) = (self.pts[0], self.pts[0]);
                for p in &self.pts {
                    a = (a.0.min(p.0), a.1.min(p.1));
                    b = (b.0.max(p.0), b.1.max(p.1));
                }
                rf(a.0, a.1, b.0 - a.0, b.1 - a.1)
            }
        }
    }
    fn hit(&self, p: P, slack: f32) -> bool {
        let s = slack + self.w / 2.0;
        match self.tool {
            Tool::Arrow | Tool::Pen | Tool::Highlight => {
                let s = if self.tool == Tool::Highlight { s + self.w * 2.0 } else { s };
                self.pts.windows(2).any(|w| seg_dist(p, w[0], w[1]) <= s)
            }
            Tool::Rect => {
                let r = self.boxed();
                r.inset(-s).has(p) && !r.inset(s).has(p)
            }
            Tool::Ellipse => {
                let r = self.boxed();
                let (cx, cy) = r.center();
                let d = |k: f32| {
                    let (a, b) = ((r.w / 2.0 + k).max(0.1), (r.h / 2.0 + k).max(0.1));
                    ((p.0 - cx) / a).powi(2) + ((p.1 - cy) / b).powi(2)
                };
                d(s) <= 1.0 && d(-s) >= 1.0
            }
            _ => self.bounds().inset(-slack).has(p),
        }
    }
    fn draw(&self, p: &Painter) {
        match self.tool {
            Tool::Arrow => {
                let (a, b) = (self.pts[0], self.pts[1]);
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let len = dx.hypot(dy).max(0.01);
                let (ux, uy) = (dx / len, dy / len);
                let head = (self.w * 4.0 + 6.0).min(len);
                let half = head * 0.46;
                let base = (b.0 - ux * head, b.1 - uy * head);
                p.line(a, (b.0 - ux * head * 0.8, b.1 - uy * head * 0.8), self.color, self.w);
                p.path(
                    &[b, (base.0 - uy * half, base.1 + ux * half), (base.0 + uy * half, base.1 - ux * half)],
                    self.color,
                    0.0,
                    true,
                );
            }
            Tool::Rect => {
                let r = self.boxed().inset(-self.w / 2.0);
                p.outline(r, (self.w * 0.8).min(6.0), self.color, self.w)
            }
            Tool::Ellipse => p.ellipse_outline(self.boxed(), self.color, self.w),
            Tool::Pen => p.path(&smooth(&self.pts), self.color, self.w, false),
            Tool::Highlight => p.path(&self.pts, self.color.a(0.38), self.w * 5.0, false),
            Tool::Text => p.layout(&fx().layout(&self.text, self.font(), SEMIBOLD, 1e5), self.pts[0], self.color),
            Tool::Marker => {
                let r = self.radius();
                p.circle(self.pts[0], r, self.color);
                let ink = if self.color.luminance() > 0.45 { Color::hex(0x111113) } else { Color::hex(0xFFFFFF) };
                p.text(&self.num.to_string(), self.bounds(), r * 1.05, SEMIBOLD, ink, Align::Center);
            }
            Tool::Redact => p.rect(self.pixels().into(), Color(self.color.0, self.color.1, self.color.2, 1.0)),
            _ => {}
        }
    }
}
fn seg_dist(p: P, a: P, b: P) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy).max(1e-6)).clamp(0.0, 1.0);
    (p.0 - a.0 - t * dx).hypot(p.1 - a.1 - t * dy)
}
/// Two rounds of corner cutting turn sampled pointer positions into a smooth stroke.
fn smooth(p: &[P]) -> Vec<P> {
    let mut v = p.to_vec();
    for _ in 0..2 {
        if v.len() < 3 {
            break;
        }
        let mut o = vec![v[0]];
        for w in v.windows(2) {
            let m = |t: f32| (w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t);
            o.push(m(0.25));
            o.push(m(0.75));
        }
        o.push(*v.last().unwrap());
        v = o;
    }
    v
}

fn bgra(c: Color) -> [u8; 4] {
    let v = c.to_hex();
    [v as u8, (v >> 8) as u8, (v >> 16) as u8, 255]
}
/// Source pixels for a blur or pixelation with every redaction already applied, so an effect that
/// overlaps a redaction can never leak what is under it.
fn effect(base: &Image, shapes: &[Shape], s: &Shape) -> Option<(Image, Rect)> {
    let r = s.pixels().intersect(&base.bounds());
    if r.is_empty() {
        return None;
    }
    let mut i = base.crop(r);
    for d in shapes.iter().filter(|d| d.tool == Tool::Redact) {
        i.fill(d.pixels().offset(-r.x, -r.y), bgra(d.color));
    }
    let b = i.bounds();
    if s.tool == Tool::Blur {
        i.blur(b, s.strength())
    } else {
        i.pixelate(b, s.strength() * 2)
    }
    Some((i, r))
}

/// The one and only export path: flat pixels, no layers, no metadata.
pub fn export(base: &Image, shapes: &[Shape]) -> Result<Image> {
    let mut out = base.clone();
    for d in shapes.iter().filter(|d| d.tool == Tool::Redact) {
        out.fill(d.pixels(), bgra(d.color));
    }
    let mut i = 0;
    while i < shapes.len() {
        let s = &shapes[i];
        if s.is_effect() {
            if let Some((e, r)) = effect(base, shapes, s) {
                out.blit(&e, r.x, r.y);
            }
            i += 1;
        } else if s.tool == Tool::Redact {
            out.fill(s.pixels(), bgra(s.color));
            i += 1;
        } else {
            let n = shapes[i..].iter().take_while(|s| !s.is_effect() && s.tool != Tool::Redact).count();
            out = flatten(&out, |p| shapes[i..i + n].iter().for_each(|s| s.draw(p)))?;
            i += n;
        }
    }
    Ok(out)
}

#[derive(Clone)]
struct State {
    base: Arc<Image>,
    shapes: Vec<Shape>,
}
enum Job {
    Copy,
    Save,
    Color,
    Ocr,
}
enum Drag {
    None,
    New,
    Move { last: P, pushed: bool },
    Handle { x: usize, y: usize, pushed: bool },
    Pan(P),
}
struct TextEdit {
    at: usize,
    fresh: bool,
}
pub struct Editor {
    cfg: Config,
    st: State,
    undo: Vec<State>,
    redo: Vec<State>,
    tool: Tool,
    prev_tool: Tool,
    color: Color,
    w: i32,
    sel: Option<usize>,
    drag: Drag,
    draft: Option<Shape>,
    crop: Option<RectF>,
    text: Option<TextEdit>,
    resize: Option<(String, String)>,
    /// DIPs per image pixel; 0 means "fit on the next frame".
    zoom: f32,
    off: P,
    bmp: Option<ID2D1Bitmap>,
    fx: HashMap<u64, (ID2D1Bitmap, Rect)>,
    jobs: Vec<Job>,
    note: Option<(String, u64)>,
    rx: Option<mpsc::Receiver<clipboard::Report>>,
    dirty: bool,
    pan_from: Option<(P, P)>,
    file: Option<PathBuf>,
}

impl Editor {
    pub fn new(cfg: &Config, img: &Image, file: Option<PathBuf>) -> Editor {
        Editor {
            cfg: cfg.clone(),
            st: State { base: Arc::new(img.clone()), shapes: vec![] },
            undo: vec![],
            redo: vec![],
            tool: Tool::Arrow,
            prev_tool: Tool::Arrow,
            color: Color::hex(cfg.editor_color as u32),
            w: cfg.editor_stroke,
            sel: None,
            drag: Drag::None,
            draft: None,
            crop: None,
            text: None,
            resize: None,
            zoom: 0.0,
            off: (0.0, 0.0),
            bmp: None,
            fx: HashMap::new(),
            jobs: vec![],
            note: None,
            rx: None,
            dirty: false,
            pan_from: None,
            file,
        }
    }
    /// For the QA renderer.
    pub fn demo(mut self, shapes: Vec<Shape>, tool: Tool) -> Editor {
        self.st.shapes = shapes;
        self.tool = tool;
        self
    }
    fn push(&mut self) {
        self.undo.push(self.st.clone());
        self.redo.clear();
        self.dirty = true;
        // Snapshots share the base image; only geometry changes add another one. Bound both.
        let mut seen: Vec<*const Image> = vec![];
        let mut bytes = 0;
        let mut keep = 0;
        for s in self.undo.iter().rev().take(200) {
            let p = Arc::as_ptr(&s.base);
            if !seen.contains(&p) {
                seen.push(p);
                bytes += s.base.px.len();
            }
            if bytes > 400_000_000 && keep > 0 {
                break;
            }
            keep += 1;
        }
        let n = self.undo.len() - keep;
        self.undo.drain(..n);
    }
    fn restore(&mut self, s: State) -> State {
        let refit = (s.base.w, s.base.h) != (self.st.base.w, self.st.base.h);
        if !Arc::ptr_eq(&s.base, &self.st.base) {
            self.bmp = None;
        }
        self.fx.clear();
        self.sel = None;
        self.text = None;
        self.dirty = true;
        if refit {
            self.zoom = 0.0;
        }
        std::mem::replace(&mut self.st, s)
    }
    fn undo(&mut self) {
        self.commit_text();
        if let Some(s) = self.undo.pop() {
            let o = self.restore(s);
            self.redo.push(o);
        }
    }
    fn redo(&mut self) {
        if let Some(s) = self.redo.pop() {
            let o = self.restore(s);
            self.undo.push(o);
        }
    }
    fn flat(&mut self) -> Option<Image> {
        self.commit_text();
        match export(&self.st.base, &self.st.shapes) {
            Ok(i) => Some(i),
            Err(e) => {
                self.say(&format!("Could not render the image: {}", e.message()));
                None
            }
        }
    }
    /// Rotation, mirroring and scaling bake the annotations in first. Undo brings them back.
    fn geometry(&mut self, f: impl FnOnce(&Image) -> Image) {
        let Some(flat) = self.flat() else { return };
        self.push();
        let n = f(&flat);
        let s = State { base: Arc::new(n), shapes: vec![] };
        self.restore(s);
    }
    fn apply_crop(&mut self) {
        let Some(c) = self.crop.take() else { return };
        let (x, y) = (c.x.round() as i32, c.y.round() as i32);
        let r = Rect::new(x, y, c.r().round() as i32 - x, c.b().round() as i32 - y).intersect(&self.st.base.bounds());
        if r.w < 1 || r.h < 1 {
            return;
        }
        self.push();
        let mut shapes = self.st.shapes.clone();
        for p in shapes.iter_mut().flat_map(|s| s.pts.iter_mut()) {
            *p = (p.0 - r.x as f32, p.1 - r.y as f32);
        }
        let s = State { base: Arc::new(self.st.base.crop(r)), shapes };
        self.restore(s);
        self.tool = Tool::Select;
    }
    fn commit_text(&mut self) {
        if let Some(t) = self.text.take() {
            let empty = self.st.shapes.get(t.at).is_none_or(|s| s.text.trim().is_empty());
            if empty && t.at < self.st.shapes.len() {
                self.st.shapes.remove(t.at);
                if t.fresh {
                    self.undo.pop();
                }
                self.sel = None;
            }
        }
    }
    fn say(&mut self, s: &str) {
        self.note = Some((s.into(), win::now_us()));
    }
    fn set_tool(&mut self, t: Tool) {
        self.commit_text();
        if t == Tool::Picker {
            self.prev_tool = self.tool;
        }
        self.tool = t;
        self.crop = None;
        self.resize = None;
        if t != Tool::Select {
            self.sel = None;
        }
    }
    fn to_image(&self, p: P, c: RectF) -> P {
        ((p.0 - c.x - self.off.0) / self.zoom, (p.1 - c.y - self.off.1) / self.zoom)
    }
    fn zoom_at(&mut self, z: f32, at: P, c: RectF) {
        let i = self.to_image(at, c);
        self.zoom = z.clamp(0.02, 32.0);
        self.off = (at.0 - c.x - i.0 * self.zoom, at.1 - c.y - i.1 * self.zoom);
    }
    fn fit(&mut self, c: RectF, one: f32) {
        let (w, h) = (self.st.base.w as f32, self.st.base.h as f32);
        self.zoom = ((c.w - 40.0) / w).min((c.h - 40.0) / h).min(one).max(0.02);
        self.off = ((c.w - w * self.zoom) / 2.0, (c.h - h * self.zoom) / 2.0);
    }
    fn keys(&mut self, ui: &mut Ui) {
        let typing = self.text.is_some();
        let i = &mut ui.st.input;
        if typing {
            if i.take_key(VK_ESCAPE) || (i.ctrl && i.take_key(VK_RETURN)) {
                self.commit_text();
            }
            return;
        }
        if self.resize.is_some() {
            if i.take_key(VK_ESCAPE) {
                self.resize = None;
            }
            if i.take_key(VK_RETURN) {
                self.apply_resize();
            }
            return;
        }
        if i.ctrl_key('Z') {
            if i.shift { self.redo() } else { self.undo() }
        }
        let i = &mut ui.st.input;
        if i.ctrl_key('Y') {
            self.redo();
        }
        let i = &mut ui.st.input;
        if i.ctrl_key('C') {
            self.jobs.push(Job::Copy);
        }
        if i.ctrl_key('S') {
            self.jobs.push(Job::Save);
        }
        if i.ctrl_key('0') {
            self.zoom = 0.0;
        }
        if i.take_key(VK_DELETE)
            && let Some(s) = self.sel.take()
        {
            self.push();
            self.st.shapes.remove(s);
            self.fx.clear();
        }
        let i = &mut ui.st.input;
        if i.take_key(VK_ESCAPE) {
            self.crop = None;
            self.sel = None;
            self.draft = None;
            self.drag = Drag::None;
        }
        if self.crop.is_some() && i.take_key(VK_RETURN) {
            self.apply_crop();
        }
        let i = &mut ui.st.input;
        if let Some(s) = self.sel {
            let k = if i.shift { 10.0 } else { 1.0 };
            for (key, d) in [(VK_LEFT, (-k, 0.0)), (VK_RIGHT, (k, 0.0)), (VK_UP, (0.0, -k)), (VK_DOWN, (0.0, k))] {
                if ui.st.input.take_key(key) {
                    self.push();
                    self.st.shapes[s].pts.iter_mut().for_each(|p| *p = (p.0 + d.0, p.1 + d.1));
                }
            }
        }
        if !ui.st.input.ctrl && !ui.st.input.alt {
            for (t, _, k) in TOOLS {
                if ui.st.input.take_key(VIRTUAL_KEY(k as u16)) {
                    self.set_tool(t);
                }
            }
        }
    }
    fn apply_resize(&mut self) {
        let Some((a, b)) = self.resize.take() else { return };
        match (a.trim().parse::<u32>(), b.trim().parse::<u32>()) {
            (Ok(w), Ok(h)) if (1..=16384).contains(&w) && (1..=16384).contains(&h) => {
                if (w, h) != (self.st.base.w, self.st.base.h) {
                    self.geometry(|i| i.resize(w, h));
                }
            }
            _ => self.say("Sizes must be between 1 and 16384"),
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, w: f32) {
        let t = ui.t;
        ui.p.rect(rf(0.0, 0.0, w, 48.0), t.side);
        let mut x = 10.0;
        for (i, (tool, name, _)) in TOOLS.into_iter().enumerate() {
            if i == 2 || i == 9 {
                ui.p.rect(rf(x + 4.0, 14.0, 1.0, 20.0), t.border);
                x += 9.0;
            }
            let on = self.tool == tool;
            if ui.tool_button(name, rf(x, 7.0, 34.0, 34.0), on, |p, r, c| tool_icon(p, r, tool, c)) {
                self.set_tool(tool);
            }
            x += 36.0;
        }
        ui.p.rect(rf(x + 4.0, 14.0, 1.0, 20.0), t.border);
        x += 9.0;
        if ui.icon_button("Undo (Ctrl+Z)", rf(x, 7.0, 34.0, 34.0), glyph::UNDO, false) {
            self.undo();
        }
        if ui.icon_button("Redo (Ctrl+Y)", rf(x + 36.0, 7.0, 34.0, 34.0), glyph::REDO, false) {
            self.redo();
        }
        if ui.button("Save", rf(w - 196.0, 8.0, 88.0, 32.0), Some(glyph::SAVE), Kind::Normal) {
            self.jobs.push(Job::Save);
        }
        if ui.button("Copy", rf(w - 100.0, 8.0, 88.0, 32.0), Some(glyph::COPY), Kind::Primary) {
            self.jobs.push(Job::Copy);
        }
    }
    fn options(&mut self, ui: &mut Ui, w: f32) {
        let t = ui.t;
        let y = 48.0;
        ui.p.rect(rf(0.0, y, w, 42.0), t.side);
        ui.p.rect(rf(0.0, y + 41.0, w, 1.0), t.border);
        if let Some((mut a, mut b)) = self.resize.take() {
            ui.label("Resize to", rf(16.0, y, 70.0, 41.0), 12.5, REGULAR, t.dim);
            let ratio = self.st.base.w as f32 / self.st.base.h as f32;
            if ui.text_field("Width", rf(84.0, y + 7.0, 72.0, 28.0), &mut a, "")
                && let Ok(v) = a.trim().parse::<f32>()
            {
                b = ((v / ratio).round().max(1.0) as u32).to_string();
            }
            ui.p.text("×", rf(156.0, y, 20.0, 41.0), 13.0, REGULAR, t.dim, Align::Center);
            if ui.text_field("Height", rf(176.0, y + 7.0, 72.0, 28.0), &mut b, "")
                && let Ok(v) = b.trim().parse::<f32>()
            {
                a = ((v * ratio).round().max(1.0) as u32).to_string();
            }
            let (mut x, mut keep) = (258.0, true);
            for k in [50, 75, 200] {
                if ui.button(&format!("{k}%"), rf(x, y + 7.0, 52.0, 28.0), None, Kind::Ghost) {
                    a = (self.st.base.w * k / 100).max(1).to_string();
                    b = (self.st.base.h * k / 100).max(1).to_string();
                }
                x += 54.0;
            }
            let go = ui.button("Apply", rf(x + 8.0, y + 7.0, 72.0, 28.0), None, Kind::Primary);
            if ui.button("Cancel", rf(x + 88.0, y + 7.0, 72.0, 28.0), None, Kind::Normal) {
                keep = false;
            }
            if keep {
                self.resize = Some((a, b));
            }
            if go {
                self.apply_resize();
            }
            return;
        }
        let mut x = 14.0;
        for c in SWATCHES {
            let col = Color::hex(c);
            let r = rf(x, y + 11.0, 20.0, 20.0);
            let on = self.color.to_hex() == c;
            if ui.behave(crate::ui::id("swatch") ^ c as u64, r, Some(&format!("#{c:06X}"))).0 {
                self.set_color(col);
            }
            ui.p.circle(r.center(), if on { 7.0 } else { 9.0 }, col);
            ui.p.ellipse_outline(
                r.inset(if on { 0.5 } else { 1.0 }),
                if on { t.text } else { t.border },
                if on { 1.6 } else { 1.0 },
            );
            x += 25.0;
        }
        if ui.icon_button("More colors", rf(x + 2.0, y + 6.0, 30.0, 30.0), glyph::PALETTE, false) {
            self.jobs.push(Job::Color);
        }
        if ui.icon_button(
            "Pick a color from the image",
            rf(x + 34.0, y + 6.0, 30.0, 30.0),
            '\u{EF3C}',
            self.tool == Tool::Picker,
        ) {
            self.set_tool(Tool::Picker);
        }
        x += 76.0;
        ui.p.circle((x + 8.0, y + 21.0), 7.0, self.color);
        ui.p.ellipse_outline(rf(x + 1.0, y + 14.0, 14.0, 14.0), t.border, 1.0);
        let name = match self.tool {
            Tool::Text | Tool::Marker => "Size",
            Tool::Blur | Tool::Pixelate => "Strength",
            _ => "Thickness",
        };
        ui.label(name, rf(x + 26.0, y, 66.0, 41.0), 12.0, REGULAR, t.dim);
        if ui.slider("Thickness", rf(x + 88.0, y + 8.0, 130.0, 26.0), &mut self.w, 1, 24)
            && let Some(s) = self.sel
        {
            self.st.shapes[s].w = self.w as f32;
            self.dirty = true;
        }
        ui.p.text(&self.w.to_string(), rf(x + 220.0, y, 24.0, 41.0), 12.0, REGULAR, t.dim, Align::Left);
        let mut rx = w - 12.0 - 5.0 * 34.0;
        ui.p.rect(rf(rx - 8.0, y + 11.0, 1.0, 20.0), t.border);
        if ui.icon_button("Rotate right", rf(rx, y + 5.0, 32.0, 32.0), glyph::ROTATE, false) {
            self.geometry(|i| i.rotate_cw());
        }
        rx += 34.0;
        if ui.tool_button("Flip horizontally", rf(rx, y + 5.0, 32.0, 32.0), false, |p, r, c| flip_icon(p, r, c, false))
        {
            self.geometry(|i| i.flip_h());
        }
        rx += 34.0;
        if ui.tool_button("Flip vertically", rf(rx, y + 5.0, 32.0, 32.0), false, |p, r, c| flip_icon(p, r, c, true)) {
            self.geometry(|i| i.flip_v());
        }
        rx += 34.0;
        if ui.tool_button("Resize", rf(rx, y + 5.0, 32.0, 32.0), false, resize_icon) {
            self.commit_text();
            self.resize = Some((self.st.base.w.to_string(), self.st.base.h.to_string()));
        }
        rx += 34.0;
        if ui.icon_button("Copy text (OCR)", rf(rx, y + 5.0, 32.0, 32.0), glyph::OCR, false) {
            self.jobs.push(Job::Ocr);
        }
    }
    fn set_color(&mut self, c: Color) {
        self.color = c;
        if let Some(s) = self.sel {
            self.push();
            self.st.shapes[s].color = c;
            self.fx.clear();
        }
    }
    fn status(&mut self, ui: &mut Ui, w: f32, h: f32, canvas: RectF, one: f32) {
        let t = ui.t;
        let y = h - 32.0;
        ui.p.rect(rf(0.0, y, w, 32.0), t.side);
        ui.p.rect(rf(0.0, y, w, 1.0), t.border);
        let mut s = format!("{} × {}", self.st.base.w, self.st.base.h);
        if let Some(c) = self.crop {
            s = format!("Crop {} × {}", c.w.round(), c.h.round());
        }
        let name = self
            .file
            .as_ref()
            .and_then(|f| f.file_name())
            .map(|f| format!("   {}", f.to_string_lossy()))
            .unwrap_or_default();
        ui.label(&(s + &name), rf(14.0, y, 320.0, 32.0), 12.0, REGULAR, t.dim);
        if let Some((n, at)) = self.note.clone() {
            if win::now_us() - at < 4_000_000 {
                ui.label(&n, rf(w / 2.0 - 220.0, y, 440.0, 32.0), 12.0, SEMIBOLD, t.text);
            } else {
                self.note = None;
            }
        }
        let c = canvas.center();
        if ui.icon_button("Zoom out", rf(w - 168.0, y + 3.0, 26.0, 26.0), '\u{E71F}', false) {
            self.zoom_at(self.zoom / 1.25, c, canvas);
        }
        if ui.button(&format!("{:.0}%", self.zoom / one * 100.0), rf(w - 140.0, y + 4.0, 62.0, 24.0), None, Kind::Ghost)
        {
            self.zoom_at(one, c, canvas);
        }
        if ui.icon_button("Zoom in", rf(w - 76.0, y + 3.0, 26.0, 26.0), '\u{E8A3}', false) {
            self.zoom_at(self.zoom * 1.25, c, canvas);
        }
        if ui.icon_button("Fit (Ctrl+0)", rf(w - 44.0, y + 3.0, 26.0, 26.0), glyph::FIT, false) {
            self.zoom = 0.0;
            ui.st.repaint = true;
        }
    }

    fn draw_shape(&mut self, p: &Painter, i: usize) {
        let s = &self.st.shapes[i];
        if s.is_effect() { self.draw_effect(p, &s.clone()) } else { s.draw(p) }
    }
    fn draw_effect(&mut self, p: &Painter, s: &Shape) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        let key = |r: Rect| [r.x, r.y, r.w, r.h];
        (s.tool, key(s.pixels()), s.strength()).hash(&mut h);
        for d in self.st.shapes.iter().filter(|d| d.tool == Tool::Redact) {
            (key(d.pixels()), d.color.to_hex()).hash(&mut h);
        }
        let k = h.finish();
        if !self.fx.contains_key(&k) {
            if self.fx.len() > 24 {
                self.fx.clear();
            }
            if let Some((i, r)) = effect(&self.st.base, &self.st.shapes, s)
                && let Ok(b) = p.bitmap(&i)
            {
                self.fx.insert(k, (b, r));
            }
        }
        if let Some((b, r)) = self.fx.get(&k) {
            p.image(b, (*r).into(), false);
        }
    }
    fn corners(s: &Shape) -> Vec<(P, usize, usize)> {
        match s.tool {
            Tool::Arrow => vec![(s.pts[0], 0, 0), (s.pts[1], 1, 1)],
            Tool::Rect | Tool::Ellipse | Tool::Blur | Tool::Pixelate | Tool::Redact => {
                let p = &s.pts;
                vec![
                    ((p[0].0, p[0].1), 0, 0),
                    ((p[1].0, p[0].1), 1, 0),
                    ((p[0].0, p[1].1), 0, 1),
                    ((p[1].0, p[1].1), 1, 1),
                ]
            }
            _ => vec![],
        }
    }

    fn canvas(&mut self, ui: &mut Ui, c: RectF, one: f32) {
        let t = ui.t;
        ui.p.push_clip(c);
        ui.p.rect(c, if t.dark { Color::hex(0x080809) } else { Color::hex(0xE4E4E8) });
        if self.bmp.is_none() {
            self.bmp = ui.p.bitmap(&self.st.base).ok().or_else(|| {
                // Larger than the device allows: show a reduced copy, export stays full size.
                let k = 8192.0 / self.st.base.w.max(self.st.base.h) as f32;
                let b = &self.st.base;
                ui.p.bitmap(&b.resize((b.w as f32 * k) as u32, (b.h as f32 * k) as u32)).ok()
            });
        }
        self.input(ui, c);
        let (ox, oy) = (((c.x + self.off.0) / one).round() * one, ((c.y + self.off.1) / one).round() * one);
        ui.p.transform(Matrix3x2 { m11: self.zoom, m12: 0.0, m21: 0.0, m22: self.zoom, m31: ox, m32: oy });
        let full: RectF = self.st.base.bounds().into();
        if !self.st.base.is_opaque() {
            ui.p.rect(full, Color::hex(0xFFFFFF));
        }
        if let Some(b) = &self.bmp {
            ui.p.image(b, full, self.zoom < one * 2.0);
        }
        ui.p.push_clip(full);
        for i in 0..self.st.shapes.len() {
            self.draw_shape(ui.p, i);
        }
        if let Some(d) = self.draft.clone() {
            if d.is_effect() { self.draw_effect(ui.p, &d) } else { d.draw(ui.p) }
        }
        ui.p.pop_clip();
        let px = 1.0 / self.zoom;
        if let Some(te) = &self.text
            && let Some(s) = self.st.shapes.get(te.at)
        {
            let b = s.bounds();
            ui.p.outline(b.inset(-4.0 * px), 3.0 * px, t.accent, px);
            let (mut x, mut y, mut m) = (0.0, 0.0, Default::default());
            let u: usize = s.text.chars().take(ui.caret()).map(|c| c.len_utf16()).sum();
            // SAFETY: out pointers are valid locals.
            unsafe {
                _ = fx()
                    .layout(&s.text, s.font(), SEMIBOLD, 1e5)
                    .HitTestTextPosition(u as u32, false, &mut x, &mut y, &mut m)
            };
            ui.p.rect(rf(b.x + x, b.y + y, 1.5 * px, s.font() * 1.3), s.color);
        } else if let Some(s) = self.sel.and_then(|i| self.st.shapes.get(i)) {
            ui.p.outline(s.bounds().inset(-4.0 * px - s.w / 2.0), 3.0 * px, t.accent, px);
            for (p, ..) in Self::corners(s) {
                ui.p.circle(p, 5.0 * px, t.accent);
                ui.p.circle(p, 3.0 * px, Color::hex(0xFFFFFF));
            }
        }
        if let Some(r) = self.crop {
            let d = Color::hex(0).a(0.55);
            ui.p.rect(rf(0.0, 0.0, full.w, r.y), d);
            ui.p.rect(rf(0.0, r.b(), full.w, full.h - r.b()), d);
            ui.p.rect(rf(0.0, r.y, r.x, r.h), d);
            ui.p.rect(rf(r.r(), r.y, full.w - r.r(), r.h), d);
            ui.p.outline(r.inset(-1.5 * px), 0.0, t.accent, 1.5 * px);
        }
        ui.p.transform(Matrix3x2::identity());
        if let Some(r) = self.crop
            && matches!(self.drag, Drag::None)
        {
            let x = (c.x + self.off.0 + r.r() * self.zoom - 150.0).clamp(c.x + 8.0, (c.r() - 168.0).max(c.x + 8.0));
            let y = (c.y + self.off.1 + r.b() * self.zoom + 10.0).clamp(c.y + 8.0, c.b() - 44.0);
            if ui.button("Crop", rf(x, y, 72.0, 30.0), None, Kind::Primary) {
                self.apply_crop();
            }
            if ui.button("Cancel", rf(x + 78.0, y, 72.0, 30.0), None, Kind::Normal) {
                self.crop = None;
            }
        }
        ui.p.pop_clip();
    }

    fn input(&mut self, ui: &mut Ui, c: RectF) {
        let inp = ui.st.input.clone();
        let over = c.has(inp.mouse);
        let p = self.to_image(inp.mouse, c);
        if over && inp.wheel != 0.0 {
            if inp.ctrl {
                self.zoom_at(self.zoom * 1.2f32.powf(inp.wheel), inp.mouse, c);
            } else if inp.shift {
                self.off.0 += inp.wheel * 60.0;
            } else {
                self.off.1 += inp.wheel * 60.0;
            }
        }
        if let Some((m, o)) = self.pan_from {
            self.off = (o.0 + inp.mouse.0 - m.0, o.1 + inp.mouse.1 - m.1);
            ui.st.cursor = Cursor::Move;
            return;
        }
        // SAFETY: no preconditions.
        let space = self.text.is_none() && unsafe { GetKeyState(VK_SPACE.0 as i32) } < 0;
        let slack = 6.0 / self.zoom;
        // Crop buttons float above the canvas and take precedence.
        if let Some(r) = self.crop.filter(|_| over && matches!(self.drag, Drag::None)) {
            let x = (c.x + self.off.0 + r.r() * self.zoom - 150.0).clamp(c.x + 8.0, (c.r() - 168.0).max(c.x + 8.0));
            let y = (c.y + self.off.1 + r.b() * self.zoom + 10.0).clamp(c.y + 8.0, c.b() - 44.0);
            if rf(x, y, 150.0, 30.0).has(inp.mouse) {
                return;
            }
        }
        if over {
            ui.st.cursor = match self.tool {
                _ if space => Cursor::Move,
                Tool::Select => {
                    if self.st.shapes.iter().any(|s| s.hit(p, slack)) {
                        Cursor::Move
                    } else {
                        Cursor::Arrow
                    }
                }
                Tool::Text => Cursor::Text,
                _ => Cursor::Cross,
            };
        }
        if over && inp.pressed {
            if self.text.is_some() {
                self.commit_text();
                if self.tool == Tool::Text {
                    return;
                }
            }
            if space {
                self.drag = Drag::Pan(inp.mouse);
            } else {
                self.press(ui, p, slack, inp.double);
            }
        }
        if inp.down {
            self.motion(p, inp.shift, inp.mouse);
        }
        if inp.released {
            self.release();
        }
        if let Some(te) = &self.text
            && let Some(s) = self.st.shapes.get_mut(te.at)
        {
            let before = s.text.clone();
            ui.edit_text(&mut s.text, true);
            self.dirty |= before != s.text;
        }
    }
    fn shape(&self, tool: Tool, pts: Vec<P>) -> Shape {
        let color = if tool == Tool::Redact && self.color.to_hex() == SWATCHES[0] { Color::hex(0) } else { self.color };
        Shape { tool, pts, color, w: self.w as f32, text: String::new(), num: 0 }
    }
    fn press(&mut self, ui: &mut Ui, p: P, slack: f32, double: bool) {
        match self.tool {
            Tool::Picker => {
                if let Some(c) = self.st.base.pixel(p.0.floor() as i32, p.1.floor() as i32) {
                    self.color = Color::hex((c[2] as u32) << 16 | (c[1] as u32) << 8 | c[0] as u32);
                }
                self.tool = self.prev_tool;
            }
            Tool::Select => {
                if let Some(i) = self.sel {
                    let s = &self.st.shapes[i];
                    if double && s.tool == Tool::Text {
                        self.push();
                        ui.set_caret(usize::MAX);
                        self.text = Some(TextEdit { at: i, fresh: false });
                        return;
                    }
                    if let Some((_, x, y)) =
                        Self::corners(s).into_iter().find(|(q, ..)| (q.0 - p.0).hypot(q.1 - p.1) < slack * 1.4)
                    {
                        self.drag = Drag::Handle { x, y, pushed: false };
                        return;
                    }
                }
                self.sel = self.st.shapes.iter().rposition(|s| s.hit(p, slack));
                if let Some(i) = self.sel {
                    self.color = self.st.shapes[i].color;
                    self.w = self.st.shapes[i].w as i32;
                    self.drag = Drag::Move { last: p, pushed: false };
                }
            }
            Tool::Text => {
                self.push();
                let mut s = self.shape(Tool::Text, vec![p]);
                s.pts[0].1 -= s.font() * 0.65;
                self.st.shapes.push(s);
                self.text = Some(TextEdit { at: self.st.shapes.len() - 1, fresh: true });
                ui.set_caret(0);
                ui.st.repaint = true;
            }
            Tool::Marker => {
                self.push();
                let mut s = self.shape(Tool::Marker, vec![p]);
                s.num = self.st.shapes.iter().filter(|s| s.tool == Tool::Marker).map(|s| s.num).max().unwrap_or(0) + 1;
                self.st.shapes.push(s);
                self.drag = Drag::Move { last: p, pushed: true };
                self.sel = Some(self.st.shapes.len() - 1);
            }
            Tool::Crop => {
                self.crop = Some(rf(p.0, p.1, 0.0, 0.0));
                self.draft = Some(self.shape(Tool::Crop, vec![p, p]));
                self.drag = Drag::New;
            }
            t => {
                self.draft =
                    Some(self.shape(t, if matches!(t, Tool::Pen | Tool::Highlight) { vec![p] } else { vec![p, p] }));
                self.drag = Drag::New;
            }
        }
    }
    fn motion(&mut self, p: P, shift: bool, mouse: P) {
        let (bw, bh) = (self.st.base.w as f32, self.st.base.h as f32);
        match &mut self.drag {
            Drag::New => {
                let Some(d) = &mut self.draft else { return };
                match d.tool {
                    Tool::Pen | Tool::Highlight => {
                        if shift {
                            d.pts.truncate(1);
                            d.pts.push(p);
                        } else if d.pts.last().is_none_or(|q| (q.0 - p.0).hypot(q.1 - p.1) > 0.7) {
                            d.pts.push(p);
                        }
                    }
                    Tool::Arrow if shift => {
                        let a = d.pts[0];
                        let (dx, dy) = (p.0 - a.0, p.1 - a.1);
                        let step = std::f32::consts::FRAC_PI_4;
                        let g = (dy.atan2(dx) / step).round() * step;
                        let l = dx.hypot(dy);
                        d.pts[1] = (a.0 + l * g.cos(), a.1 + l * g.sin());
                    }
                    Tool::Arrow => d.pts[1] = p,
                    _ => {
                        let a = d.pts[0];
                        let mut q = p;
                        if shift {
                            let m = (p.0 - a.0).abs().max((p.1 - a.1).abs());
                            q = (a.0 + m.copysign(p.0 - a.0), a.1 + m.copysign(p.1 - a.1));
                        }
                        d.pts[1] = q;
                        if d.tool == Tool::Crop {
                            let cl = |v: P| (v.0.clamp(0.0, bw), v.1.clamp(0.0, bh));
                            d.pts = vec![a, q];
                            let (u, v) = (cl(a), cl(q));
                            self.crop = Some(rf(u.0.min(v.0), u.1.min(v.1), (u.0 - v.0).abs(), (u.1 - v.1).abs()));
                        }
                    }
                }
            }
            Drag::Move { last, pushed } => {
                let d = (p.0 - last.0, p.1 - last.1);
                if d == (0.0, 0.0) {
                    return;
                }
                let first = !*pushed;
                *pushed = true;
                *last = p;
                if first {
                    self.push();
                }
                if let Some(s) = self.sel {
                    self.st.shapes[s].pts.iter_mut().for_each(|q| *q = (q.0 + d.0, q.1 + d.1));
                }
            }
            Drag::Handle { x, y, pushed } => {
                let (x, y, first) = (*x, *y, !*pushed);
                *pushed = true;
                if first {
                    self.push();
                }
                if let Some(s) = self.sel {
                    let s = &mut self.st.shapes[s].pts;
                    s[x].0 = p.0;
                    s[y].1 = p.1;
                }
            }
            Drag::Pan(from) => {
                self.off = (self.off.0 + mouse.0 - from.0, self.off.1 + mouse.1 - from.1);
                *from = mouse;
            }
            Drag::None => {}
        }
    }
    fn release(&mut self) {
        if let Drag::New = self.drag
            && let Some(d) = self.draft.take()
        {
            let b = d.bounds();
            if d.tool == Tool::Crop {
                if b.w < 3.0 || b.h < 3.0 {
                    self.crop = None;
                }
            } else if b.w.max(b.h) >= 2.0 || matches!(d.tool, Tool::Pen | Tool::Highlight) {
                self.push();
                self.st.shapes.push(d);
            }
        }
        if self.tool != Tool::Select {
            self.sel = None;
        }
        self.drag = Drag::None;
    }
}

impl View for Editor {
    fn theme(&self) -> Option<theme::Theme> {
        Some(theme::resolve(self.cfg.theme))
    }
    fn frame(&mut self, ui: &mut Ui, (w, h): (f32, f32)) {
        let (mut dx, mut dy) = (0.0, 0.0);
        // SAFETY: plain getter.
        unsafe { ui.p.rt.GetDpi(&mut dx, &mut dy) };
        let one = 96.0 / dx.max(1.0);
        let c = rf(0.0, 90.0, w, (h - 122.0).max(10.0));
        if self.zoom == 0.0 {
            self.fit(c, one);
        }
        if let Some(r) = self.rx.as_ref().and_then(|r| r.try_recv().ok()) {
            self.rx = None;
            let ok = r.status == clipboard::Status::Ok;
            self.say(&if ok { "Copied to clipboard".into() } else { crate::toast::explain(&r).0 });
            if ok {
                self.dirty = false;
            }
        }
        self.keys(ui);
        self.canvas(ui, c, one);
        self.toolbar(ui, w);
        self.options(ui, w);
        self.status(ui, w, h, c, one);
        if self.zoom == 0.0 {
            ui.st.repaint = true;
        }
    }
    fn after(&mut self, h: HWND) {
        for j in std::mem::take(&mut self.jobs) {
            match j {
                Job::Copy => {
                    if let Some(i) = self.flat() {
                        self.rx = Some(worker::copy_async(&self.cfg, Arc::new(i), clipboard::FORCED));
                        self.say("Copying…");
                    }
                }
                Job::Save => {
                    if let Some(i) = self.flat() {
                        match output::save_as(h, &self.cfg, &i, "edited") {
                            Ok(Some(p)) => {
                                self.say(&format!("Saved {}", p.file_name().unwrap_or_default().to_string_lossy()));
                                self.file = Some(p);
                                self.dirty = false;
                            }
                            Ok(None) => {}
                            Err(e) => self.say(&format!("Not saved: {e}")),
                        }
                    }
                }
                Job::Ocr => {
                    let base = clipboard::sequence();
                    if let Some(i) = self.flat() {
                        match system::ocr(&i) {
                            Ok(t) if t.trim().is_empty() => self.say("No text found"),
                            Ok(t) => {
                                let r = clipboard::copy_text(&t, base, self.cfg.privacy());
                                self.say(&if r.status == clipboard::Status::Ok {
                                    "Text copied".into()
                                } else {
                                    crate::toast::explain(&r).0
                                });
                            }
                            Err(e) => self.say(&e),
                        }
                    }
                }
                Job::Color => {
                    let mut custom = [COLORREF(0xFFFFFF); 16];
                    let v = self.color.to_hex();
                    let swap = |v: u32| ((v & 255) << 16) | (v & 0xff00) | (v >> 16 & 255);
                    let mut cc = CHOOSECOLORW {
                        lStructSize: size_of::<CHOOSECOLORW>() as u32,
                        hwndOwner: h,
                        rgbResult: COLORREF(swap(v)),
                        lpCustColors: custom.as_mut_ptr(),
                        Flags: CC_FULLOPEN | CC_RGBINIT,
                        ..Default::default()
                    };
                    // SAFETY: the structure and custom colour array outlive the modal call.
                    if unsafe { ChooseColorW(&mut cc) }.as_bool() {
                        self.set_color(Color::hex(swap(cc.rgbResult.0)));
                    }
                }
            }
            // SAFETY: repaint of our own window.
            unsafe { _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, false) };
        }
        if self.rx.is_some() || self.note.is_some() {
            // Poll only while a result or message is pending.
            // SAFETY: one-shot style timer on our own window.
            unsafe { SetTimer(Some(h), 0x71, 120, None) };
        }
    }
    fn message(&mut self, h: HWND, m: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        let s = win::scale_of(h);
        let pt = || {
            let (x, y) = win::lparam_point(l);
            (x as f32 / s, y as f32 / s)
        };
        match m {
            WM_TARGET_LOST => {
                self.bmp = None;
                self.fx.clear();
            }
            WM_TIMER if w.0 == 0x71 => {
                // SAFETY: our own timer and window.
                unsafe {
                    _ = KillTimer(Some(h), 0x71);
                    _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, false);
                }
                return Some(LRESULT(0));
            }
            WM_MBUTTONDOWN => {
                self.pan_from = Some((pt(), self.off));
                // SAFETY: released on button up.
                unsafe { SetCapture(h) };
            }
            WM_MBUTTONUP => {
                self.pan_from = None;
                // SAFETY: paired with SetCapture.
                unsafe { _ = ReleaseCapture() };
            }
            _ => {}
        }
        None
    }
    fn closing(&mut self, h: HWND) -> bool {
        self.commit_text();
        // Closing right after Copy must not lose it. The wait is bounded by the copy itself.
        if let Some(r) = self.rx.take().and_then(|r| r.recv().ok()) {
            if r.status == clipboard::Status::Ok {
                self.dirty = false;
            } else {
                self.say(&crate::toast::explain(&r).0);
                return false;
            }
        }
        self.cfg = Config::load();
        if (self.cfg.editor_color, self.cfg.editor_stroke) != (self.color.to_hex() as i32, self.w) {
            self.cfg.editor_color = self.color.to_hex() as i32;
            self.cfg.editor_stroke = self.w;
            _ = self.cfg.save();
        }
        if !self.dirty || self.st.shapes.is_empty() && self.undo.is_empty() {
            return true;
        }
        // SAFETY: modal question owned by our window.
        unsafe {
            MessageBoxW(
                Some(h),
                w!("Your edits have not been copied or saved. Close anyway?"),
                w!("Clippa"),
                MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2,
            ) == IDOK
        }
    }
}

fn tool_icon(p: &Painter, r: RectF, t: Tool, c: Color) {
    let (x, y) = r.center();
    let w = 1.5;
    match t {
        Tool::Select => p.path(
            &[
                (x - 4.5, y - 7.0),
                (x - 4.5, y + 6.0),
                (x - 1.3, y + 3.1),
                (x + 0.8, y + 7.3),
                (x + 2.8, y + 6.3),
                (x + 0.8, y + 2.4),
                (x + 5.0, y + 2.0),
                (x - 4.5, y - 7.0),
            ],
            c,
            1.4,
            false,
        ),
        Tool::Crop => p.icon(glyph::CROP, r, 16.0, c),
        Tool::Arrow => {
            p.line((x - 6.0, y + 6.0), (x + 6.0, y - 6.0), c, w);
            p.path(&[(x - 0.5, y - 6.0), (x + 6.0, y - 6.0), (x + 6.0, y + 0.5)], c, w, false);
        }
        Tool::Rect => p.outline(rf(x - 7.5, y - 6.0, 15.0, 12.0), 2.0, c, w),
        Tool::Ellipse => p.ellipse_outline(rf(x - 7.0, y - 6.5, 14.0, 13.0), c, w),
        Tool::Pen => p.icon(glyph::EDIT, r, 16.0, c),
        Tool::Highlight => p.icon('\u{E7E6}', r, 16.0, c),
        Tool::Text => {
            p.line((x - 6.0, y - 6.0), (x + 6.0, y - 6.0), c, w);
            p.line((x - 6.0, y - 6.0), (x - 6.0, y - 3.8), c, w);
            p.line((x + 6.0, y - 6.0), (x + 6.0, y - 3.8), c, w);
            p.line((x, y - 6.0), (x, y + 6.5), c, w);
            p.line((x - 2.2, y + 6.5), (x + 2.2, y + 6.5), c, w);
        }
        Tool::Marker => {
            p.ellipse_outline(rf(x - 7.5, y - 7.5, 15.0, 15.0), c, w);
            p.text("1", r, 10.5, SEMIBOLD, c, Align::Center);
        }
        Tool::Blur => {
            // A drop: circular bottom, straight sides meeting at the tip.
            let mut v = vec![(x, y - 8.0)];
            v.extend((0..=18).map(|i| {
                let a = (-25.0 + i as f32 * 230.0 / 18.0).to_radians();
                (x + 5.4 * a.cos(), y + 2.0 + 5.4 * a.sin())
            }));
            v.push((x, y - 8.0));
            p.path(&v, c, w, false);
        }
        Tool::Pixelate => {
            for i in 0..9 {
                let (a, b) = (i % 3, i / 3);
                p.rect(
                    rf(x - 7.0 + a as f32 * 5.0, y - 7.0 + b as f32 * 5.0, 4.0, 4.0),
                    c.a([1.0, 0.45, 0.8, 0.45, 0.9, 0.3, 0.7, 0.35, 1.0][i]),
                );
            }
        }
        Tool::Redact => {
            p.rrect(rf(x - 8.0, y - 4.0, 16.0, 8.0), 1.5, c);
            p.line((x - 7.0, y - 8.0), (x + 3.0, y - 8.0), c.a(0.5), w);
            p.line((x - 7.0, y + 8.0), (x + 6.0, y + 8.0), c.a(0.5), w);
        }
        Tool::Picker => overlay::mode_icon(p, r, overlay::Mode::Region, c),
    }
}
fn flip_icon(p: &Painter, r: RectF, c: Color, vertical: bool) {
    let (x, y) = r.center();
    let m = |a: f32, b: f32| if vertical { (x + b, y + a) } else { (x + a, y + b) };
    p.path(&[m(-2.5, -6.0), m(-2.5, 5.5), m(-8.0, 5.5), m(-2.5, -6.0)], c, 1.4, false);
    p.path(&[m(2.5, -6.0), m(2.5, 5.5), m(8.0, 5.5)], c, 1.0, true);
}
fn resize_icon(p: &Painter, r: RectF, c: Color) {
    let (x, y) = r.center();
    p.line((x - 6.0, y + 6.0), (x + 6.0, y - 6.0), c, 1.4);
    p.path(&[(x + 1.0, y - 6.0), (x + 6.0, y - 6.0), (x + 6.0, y - 1.0)], c, 1.4, false);
    p.path(&[(x - 1.0, y + 6.0), (x - 6.0, y + 6.0), (x - 6.0, y + 1.0)], c, 1.4, false);
}

pub fn run(cfg: &Config, img: &Image, file: Option<PathBuf>) -> i32 {
    let v = Editor::new(cfg, img, file);
    let o = Options {
        title: "Clippa editor",
        class: w!("ClippaEditor"),
        size: (1120.0, 740.0),
        min: (900.0, 480.0),
        style: Style::Normal,
        at: None,
        gpu: true,
    };
    match host::run(Box::new(v), cfg, o) {
        Ok(()) => 0,
        Err(e) => {
            win::error_box(&format!("The editor could not open.\n{}", e.message()));
            1
        }
    }
}
pub fn open_file(p: &Path) -> i32 {
    match codec::load(p, None) {
        Ok(i) => run(&Config::load(), &i, Some(p.into())),
        Err(e) => {
            win::error_box(&format!("{} could not be opened.\n{}", p.display(), e.message()));
            1
        }
    }
}
pub fn open_dialog() -> i32 {
    output::pick_open(HWND::default(), false).map_or(0, |p| open_file(&p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::tests::noise;
    fn shape(tool: Tool, a: P, b: P) -> Shape {
        Shape { tool, pts: vec![a, b], color: Color::hex(0), w: 4.0, text: String::new(), num: 1 }
    }
    /// Two originals that differ only under the redaction must export identically, whatever else
    /// is drawn over or blurred across it. Then nothing about the secret can be recovered.
    #[test]
    fn redaction_is_information_free() {
        let a = noise(120, 90, 3);
        let mut b = a.clone();
        b.blit(&noise(30, 20, 99), 40, 30);
        assert!(a != b);
        let mut hl = shape(Tool::Highlight, (30.0, 40.0), (90.0, 40.0));
        hl.color = Color::hex(0xFFD60A);
        let secret = shape(Tool::Redact, (40.0, 30.0), (70.0, 50.0));
        let blur = shape(Tool::Blur, (20.0, 20.0), (100.0, 70.0));
        let pix = shape(Tool::Pixelate, (10.0, 10.0), (110.0, 80.0));
        for order in [
            vec![secret.clone()],
            vec![secret.clone(), blur.clone()],
            vec![blur.clone(), secret.clone(), hl.clone()],
            vec![pix, blur, hl, secret],
        ] {
            assert!(export(&a, &order).unwrap() == export(&b, &order).unwrap());
        }
    }
    #[test]
    fn fractional_redaction_covers_edge_pixels() {
        let a = noise(40, 40, 8);
        let o = export(&a, &[shape(Tool::Redact, (10.4, 10.6), (20.2, 20.1))]).unwrap();
        for (x, y) in [(10, 10), (20, 20), (15, 15)] {
            assert_eq!(o.pixel(x, y), Some([0, 0, 0, 255]));
        }
        assert_eq!(o.pixel(9, 15), a.pixel(9, 15));
        assert_eq!(o.pixel(21, 15), a.pixel(21, 15));
    }
    #[test]
    fn untouched_pixels_survive_export_exactly() {
        let a = noise(80, 60, 4);
        let o = export(&a, &[shape(Tool::Arrow, (10.0, 10.0), (30.0, 10.0))]).unwrap();
        assert!((30..60).all(|y| (0..80).all(|x| a.pixel(x, y) == o.pixel(x, y))));
        assert!(a != o);
    }
    #[test]
    fn undo_and_geometry() {
        let c = Config::default();
        let img = noise(50, 30, 6);
        let mut e = Editor::new(&c, &img, None);
        e.push();
        e.st.shapes.push(shape(Tool::Rect, (5.0, 5.0), (20.0, 20.0)));
        e.geometry(|i| i.rotate_cw());
        assert_eq!((e.st.base.w, e.st.base.h, e.st.shapes.len()), (30, 50, 0));
        e.undo();
        assert_eq!((e.st.base.w, e.st.shapes.len()), (50, 1));
        e.crop = Some(rf(5.0, 5.0, 20.0, 10.0));
        e.apply_crop();
        assert_eq!((e.st.base.w, e.st.base.h, e.st.shapes[0].pts[0]), (20, 10, (0.0, 0.0)));
        e.undo();
        e.undo();
        assert!(*e.st.base == img && e.st.shapes.is_empty());
        e.redo();
        assert_eq!(e.st.shapes.len(), 1);
    }
}
