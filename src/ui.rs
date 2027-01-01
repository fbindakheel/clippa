//! Immediate-mode widgets on top of [`Painter`]. Frames run only in response to input or a short
//! animation; there is no render loop.
use crate::config::{Hotkey, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN, Value};
use crate::gfx::*;
use crate::theme::Theme;
use std::collections::HashMap;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

pub type Id = u64;
pub fn id(s: &str) -> Id {
    s.bytes().fold(0xcbf29ce484222325, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3)) | 1
}

pub mod glyph {
    pub const CLOSE: char = '\u{E711}';
    pub const COPY: char = '\u{E8C8}';
    pub const SAVE: char = '\u{E74E}';
    pub const EDIT: char = '\u{E70F}';
    pub const PIN: char = '\u{E718}';
    pub const DELETE: char = '\u{E74D}';
    pub const SETTINGS: char = '\u{E713}';
    pub const UNDO: char = '\u{E7A7}';
    pub const REDO: char = '\u{E7A6}';
    pub const CHECK: char = '\u{E73E}';
    pub const INFO: char = '\u{E946}';
    pub const HISTORY: char = '\u{E81C}';
    pub const KEYBOARD: char = '\u{E765}';
    pub const PALETTE: char = '\u{E790}';
    pub const PULSE: char = '\u{E9D9}';
    pub const SPEED: char = '\u{EC4A}';
    pub const CLIPBOARD: char = '\u{F0E3}';
    pub const FOLDER: char = '\u{E838}';
    pub const ROTATE: char = '\u{E7AD}';
    pub const CROP: char = '\u{E7A8}';
    pub const TEXT: char = '\u{E8D2}';
    pub const OCR: char = '\u{E8E9}';
    pub const WARNING: char = '\u{E7BA}';
    pub const RETRY: char = '\u{E72C}';
    pub const CAMERA: char = '\u{E722}';
    pub const LEFT: char = '\u{E76B}';
    pub const RIGHT: char = '\u{E76C}';
    pub const FIT: char = '\u{E9A6}';
}

#[derive(Default, Clone)]
pub struct Input {
    pub mouse: (f32, f32),
    pub down: bool,
    pub pressed: bool,
    pub released: bool,
    pub double: bool,
    pub right_pressed: bool,
    pub wheel: f32,
    pub keys: Vec<VIRTUAL_KEY>,
    pub chars: Vec<char>,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}
impl Input {
    pub fn end_frame(&mut self) {
        self.pressed = false;
        self.released = false;
        self.double = false;
        self.right_pressed = false;
        self.wheel = 0.0;
        self.keys.clear();
        self.chars.clear();
    }
    pub fn take_key(&mut self, k: VIRTUAL_KEY) -> bool {
        match self.keys.iter().position(|x| *x == k) {
            Some(i) => {
                self.keys.remove(i);
                true
            }
            None => false,
        }
    }
    /// Ctrl shortcut, consumed so it fires once.
    pub fn ctrl_key(&mut self, c: char) -> bool {
        self.ctrl && !self.alt && self.take_key(VIRTUAL_KEY(c.to_ascii_uppercase() as u16))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Button,
    Toggle,
    Radio,
    Slider,
    Edit,
    Text,
}
/// What assistive technology sees. Rebuilt every frame.
#[derive(Clone, Debug)]
pub struct Node {
    pub id: Id,
    pub role: Role,
    pub name: String,
    pub value: String,
    pub on: bool,
    pub focused: bool,
    pub rect: RectF,
}

#[derive(Default)]
pub struct UiState {
    pub input: Input,
    pub active: Id,
    pub focus: Id,
    /// Focus rings appear only once the keyboard is used.
    pub show_focus: bool,
    order: Vec<Id>,
    anim: HashMap<Id, f32>,
    pub animating: bool,
    pub repaint: bool,
    pub nodes: Vec<Node>,
    /// Widget activated through UI Automation.
    pub invoke: Id,
    scroll: HashMap<Id, f32>,
    clip: Option<RectF>,
    hover: Id,
    hover_since: u64,
    tip: Option<(RectF, String)>,
    caret: usize,
    select_all: bool,
    pub recording: bool,
    pub cursor: Cursor,
    pub animations: bool,
}
impl UiState {
    pub fn new(animations: bool) -> UiState {
        let mut s = UiState { animations, ..Default::default() };
        // Nowhere, until Windows says otherwise. The origin would count as hovering whatever is
        // drawn there, and a hovered preview never closes.
        s.input.mouse = (-1e4, -1e4);
        s
    }
}
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Cursor {
    #[default]
    Arrow,
    Hand,
    Text,
    Cross,
    Move,
    SizeWe,
    SizeNs,
    SizeNwse,
    SizeNesw,
}

pub struct Ui<'a> {
    pub p: &'a Painter,
    pub t: Theme,
    pub st: &'a mut UiState,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Primary,
    Normal,
    Ghost,
    Danger,
}

impl<'a> Ui<'a> {
    pub fn begin(p: &'a Painter, t: Theme, st: &'a mut UiState) -> Ui<'a> {
        st.order.clear();
        st.nodes.clear();
        st.animating = false;
        st.repaint = false;
        st.tip = None;
        st.clip = None;
        st.cursor = Cursor::Arrow;
        st.recording = false;
        if st.input.pressed {
            st.show_focus = false;
            st.focus = 0;
        }
        Ui { p, t, st }
    }
    pub fn end(self) {
        let st = self.st;
        let tab = st.input.take_key(VK_TAB);
        if tab && !st.order.is_empty() {
            st.show_focus = true;
            let n = st.order.len();
            let cur = st.order.iter().position(|i| *i == st.focus);
            let next = match (cur, st.input.shift) {
                (None, false) => 0,
                (None, true) => n - 1,
                (Some(i), false) => (i + 1) % n,
                (Some(i), true) => (i + n - 1) % n,
            };
            st.focus = st.order[next];
            st.caret = usize::MAX;
            st.select_all = false;
            st.repaint = true;
        }
        if st.input.released || !st.input.down {
            st.active = 0;
        }
        st.invoke = 0;
        if let Some((r, s)) = st.tip.take() {
            let (w, _) = fx().measure(&s, 12.0, REGULAR, 1e4);
            // Keep the tip on the surface. SAFETY: plain getter on a live target.
            let max = unsafe { self.p.rt.GetSize() };
            let x = (r.x + r.w / 2.0 - w / 2.0 - 8.0).clamp(4.0, (max.width - w - 20.0).max(4.0));
            let y = if r.b() + 34.0 > max.height { r.y - 32.0 } else { r.b() + 6.0 };
            let b = rf(x, y, w + 16.0, 26.0);
            self.p.rrect(b, 5.0, if self.t.dark { self.t.press } else { self.t.card });
            self.p.outline(b, 5.0, self.t.border, 1.0);
            self.p.text(&s, b, 12.0, REGULAR, self.t.text, Align::Center);
        }
    }
    pub fn mouse_in(&self, r: RectF) -> bool {
        r.has(self.st.input.mouse) && self.st.clip.is_none_or(|c| c.has(self.st.input.mouse))
    }
    /// Eases towards `target`; requests further frames only while moving.
    pub fn ease(&mut self, i: Id, target: f32) -> f32 {
        let on = self.st.animations;
        let v = self.st.anim.entry(i).or_insert(target);
        if !on || (*v - target).abs() < 0.02 {
            *v = target;
        } else {
            *v += (target - *v) * 0.35;
            self.st.animating = true;
        }
        *v
    }
    fn node(&mut self, mut id: Id, role: Role, name: &str, value: &str, on: bool, rect: RectF) {
        // Ids must be unique: screen readers walk from sibling to sibling by id, and a repeated one
        // would send them round in circles. Captions never take the id of the control they name.
        if role == Role::Text {
            id ^= 0x5445_5854_0000_0000;
        }
        while self.st.nodes.iter().any(|n| n.id == id) {
            id = id.wrapping_add(2);
        }
        let focused = self.st.focus == id;
        self.st.nodes.push(Node { id, role, name: name.into(), value: value.into(), on, focused, rect });
    }
    /// Shared behaviour: hover, press, keyboard focus, tooltip. Returns (clicked, hovered, held).
    pub fn behave(&mut self, i: Id, r: RectF, tip: Option<&str>) -> (bool, bool, bool) {
        let over = self.mouse_in(r);
        self.st.order.push(i);
        if over && self.st.input.pressed {
            self.st.active = i;
            self.st.focus = i;
        }
        let held = self.st.active == i;
        let mut click = held && over && self.st.input.released;
        if self.st.focus == i
            && !self.st.input.ctrl
            && (self.st.input.take_key(VK_SPACE) || self.st.input.take_key(VK_RETURN))
        {
            click = true;
        }
        if self.st.invoke == i {
            self.st.invoke = 0;
            click = true;
        }
        let hover = over && (self.st.active == 0 || held);
        if hover {
            self.st.cursor = Cursor::Hand;
            if let Some(t) = tip {
                let now = crate::win::now_us();
                if self.st.hover != i {
                    self.st.hover = i;
                    self.st.hover_since = now;
                }
                if now - self.st.hover_since > 450_000 {
                    self.st.tip = Some((r, t.into()));
                } else {
                    self.st.animating = true;
                }
            }
        } else if self.st.hover == i {
            self.st.hover = 0;
        }
        if click {
            self.st.repaint = true;
        }
        (click, hover, held && over)
    }
    fn focus_ring(&self, i: Id, r: RectF, rad: f32) {
        if self.st.focus == i && self.st.show_focus {
            self.p.outline(r.inset(-3.0), rad + 3.0, self.t.text, 1.5);
        }
    }
    pub fn button(&mut self, name: &str, r: RectF, icon: Option<char>, k: Kind) -> bool {
        let i = id(name) ^ ((r.x as u64) << 40) ^ ((r.y as u64) << 20);
        let (click, hover, held) = self.behave(i, r, None);
        self.node(i, Role::Button, name, "", false, r);
        let h = self.ease(
            i,
            if held {
                1.5
            } else if hover {
                1.0
            } else {
                0.0
            },
        );
        let t = self.t;
        let (bg, fg) = match k {
            Kind::Primary => (t.fill.mix(t.text, 0.10 * h), t.on_accent),
            Kind::Normal => (t.card.mix(t.press, (h * 0.7).min(1.0)), t.text),
            Kind::Ghost => (t.hover.a((h * 0.8).min(1.0)), t.text),
            Kind::Danger => (t.card.mix(t.press, (h * 0.7).min(1.0)), t.accent),
        };
        self.p.rrect(r, 6.0, bg);
        if matches!(k, Kind::Normal | Kind::Danger) {
            self.p.outline(r, 6.0, t.border, 1.0);
        }
        self.focus_ring(i, r, 6.0);
        match icon {
            Some(g) => {
                let (w, _) = fx().measure(name, 13.0, REGULAR, 1e4);
                let x = r.x + ((r.w - w - 22.0) / 2.0).max(8.0);
                self.p.icon(g, rf(x, r.y, 16.0, r.h), 14.0, fg);
                self.p.text(name, rf(x + 22.0, r.y, r.r() - x - 24.0, r.h), 13.0, REGULAR, fg, Align::Left);
            }
            None => self.p.text(name, r, 13.0, if k == Kind::Primary { SEMIBOLD } else { REGULAR }, fg, Align::Center),
        }
        click
    }
    pub fn icon_button(&mut self, name: &str, r: RectF, g: char, on: bool) -> bool {
        self.tool_button(name, r, on, |p, r, c| p.icon(g, r, (r.h * 0.47).round(), c))
    }
    /// Square button whose picture is drawn by `f`.
    pub fn tool_button(&mut self, name: &str, r: RectF, on: bool, f: impl FnOnce(&Painter, RectF, Color)) -> bool {
        let i = id(name) ^ ((r.x as u64) << 40);
        let (click, hover, held) = self.behave(i, r, Some(name));
        self.node(i, Role::Button, name, "", on, r);
        let h = self.ease(
            i,
            if held {
                1.4
            } else if hover {
                1.0
            } else {
                0.0
            },
        );
        let t = self.t;
        if on {
            self.p.rrect(r, 6.0, t.fill);
        } else if h > 0.0 {
            self.p.rrect(r, 6.0, t.press.a((h * 0.75).min(1.0)));
        }
        self.focus_ring(i, r, 6.0);
        f(self.p, r, if on { t.on_accent } else { t.text });
        click
    }
    pub fn toggle(&mut self, name: &str, r: RectF, v: &mut bool) -> bool {
        let i = id(name);
        let b = rf(r.r() - 40.0, r.y + r.h / 2.0 - 10.0, 40.0, 20.0);
        let (click, hover, _) = self.behave(i, b.inset(-4.0), None);
        if click {
            *v = !*v;
        }
        self.node(i, Role::Toggle, name, "", *v, b);
        let k = self.ease(i, *v as u8 as f32);
        let t = self.t;
        let track = t.press.mix(t.fill, k);
        self.p.rrect(b, 10.0, if hover { track.mix(t.text, 0.08) } else { track });
        if k < 1.0 {
            self.p.outline(b, 10.0, t.dim.a(0.6 * (1.0 - k)), 1.0);
        }
        self.p.circle((b.x + 10.0 + 20.0 * k, b.y + 10.0), 6.5, t.dim.mix(t.on_accent, k));
        self.focus_ring(i, b, 10.0);
        click
    }
    pub fn segmented(&mut self, name: &str, r: RectF, items: &[&str], v: &mut usize) -> bool {
        let t = self.t;
        self.p.rrect(r, 7.0, if t.dark { t.bg } else { t.hover });
        self.p.outline(r, 7.0, t.border, 1.0);
        let w = (r.w - 4.0) / items.len() as f32;
        let mut changed = false;
        let x = self.ease(id(name), *v as f32);
        self.p.rrect(rf(r.x + 2.0 + x * w, r.y + 2.0, w, r.h - 4.0), 5.0, if t.dark { t.press } else { t.card });
        for (n, s) in items.iter().enumerate() {
            let c = rf(r.x + 2.0 + n as f32 * w, r.y + 2.0, w, r.h - 4.0);
            let i = id(name) ^ id(s);
            let (click, hover, _) = self.behave(i, c, None);
            if click && *v != n {
                *v = n;
                changed = true;
            }
            let on = *v == n;
            self.node(i, Role::Radio, &format!("{name}: {s}"), "", on, c);
            self.p.text(
                s,
                c,
                12.5,
                if on { SEMIBOLD } else { REGULAR },
                if on || hover { t.text } else { t.dim },
                Align::Center,
            );
            self.focus_ring(i, c.inset(2.0), 5.0);
        }
        changed
    }
    /// Returns true while the value changes.
    pub fn slider(&mut self, name: &str, r: RectF, v: &mut i32, lo: i32, hi: i32) -> bool {
        let i = id(name);
        let (_, hover, _) = self.behave(i, r, None);
        let held = self.st.active == i;
        let old = *v;
        let (x0, w) = (r.x + 8.0, r.w - 16.0);
        if held {
            let k = ((self.st.input.mouse.0 - x0) / w).clamp(0.0, 1.0);
            *v = lo + (k * (hi - lo) as f32).round() as i32;
        }
        if self.st.focus == i {
            if self.st.input.take_key(VK_LEFT) || self.st.input.take_key(VK_DOWN) {
                *v -= 1;
            }
            if self.st.input.take_key(VK_RIGHT) || self.st.input.take_key(VK_UP) {
                *v += 1;
            }
        }
        *v = (*v).clamp(lo, hi);
        self.node(i, Role::Slider, name, &v.to_string(), false, r);
        let t = self.t;
        let x = x0 + w * (*v - lo) as f32 / (hi - lo).max(1) as f32;
        let y = r.y + r.h / 2.0;
        self.p.rrect(rf(x0, y - 2.0, w, 4.0), 2.0, t.press);
        self.p.rrect(rf(x0, y - 2.0, x - x0, 4.0), 2.0, t.fill);
        let h = self.ease(
            i,
            if held {
                1.0
            } else if hover {
                0.6
            } else {
                0.0
            },
        );
        self.p.circle((x, y), 7.5 + h, t.fill);
        self.p.circle((x, y), 3.5 + h * 0.5, t.on_accent);
        self.focus_ring(i, r, 6.0);
        old != *v
    }
    /// Single-line field. Returns true when the text changes.
    pub fn text_field(&mut self, name: &str, r: RectF, s: &mut String, hint: &str) -> bool {
        let i = id(name);
        let over = self.mouse_in(r);
        self.st.order.push(i);
        if over {
            self.st.cursor = Cursor::Text;
        }
        let pad = 10.0;
        let layout = fx().layout(s, 13.0, REGULAR, 1e5);
        if over && self.st.input.pressed {
            self.st.focus = i;
            self.st.select_all = false;
            let (mut tr, mut ins) = (Default::default(), Default::default());
            let mut m = Default::default();
            // SAFETY: out pointers are valid locals.
            unsafe { _ = layout.HitTestPoint(self.st.input.mouse.0 - r.x - pad, 8.0, &mut tr, &mut ins, &mut m) };
            self.st.caret = utf16_to_char(s, m.textPosition as usize + tr.as_bool() as usize);
        }
        if over && self.st.input.double {
            self.st.select_all = true;
        }
        let focused = self.st.focus == i;
        let before = s.clone();
        if focused {
            self.edit_text(s, false);
        }
        self.node(i, Role::Edit, name, s, false, r);
        let t = self.t;
        self.p.rrect(r, 6.0, if t.dark { t.bg } else { t.card });
        self.p.outline(r, 6.0, if focused { t.accent } else { t.border }, 1.0);
        let inner = rf(r.x + pad, r.y, r.w - 2.0 * pad, r.h);
        let (w, _) = fx().measure(s, 13.0, REGULAR, 1e5);
        let cx = if focused { caret_x(s, self.st.caret) } else { 0.0 };
        let shift = (cx - inner.w).max(0.0);
        self.p.push_clip(inner);
        if focused && self.st.select_all && !s.is_empty() {
            self.p.rect(rf(inner.x, r.y + 5.0, w, r.h - 10.0), t.fill.a(0.45));
        }
        if s.is_empty() {
            self.p.text(hint, inner, 13.0, REGULAR, t.dim, Align::Left);
        } else {
            self.p.text(s, rf(inner.x - shift, r.y, w + 20.0, r.h), 13.0, REGULAR, t.text, Align::Left);
        }
        if focused && !self.st.select_all {
            self.p.rect(rf(inner.x + cx - shift, r.y + 7.0, 1.2, r.h - 14.0), t.text);
        }
        self.p.pop_clip();
        *s != before
    }
    /// Keyboard editing shared by fields and the editor's text tool.
    pub fn edit_text(&mut self, s: &mut String, multiline: bool) {
        let st = &mut *self.st;
        let n = s.chars().count();
        st.caret = st.caret.min(n);
        if st.input.ctrl_key('A') {
            st.select_all = true;
        }
        if st.input.ctrl_key('V') {
            let owner = windows::Win32::Foundation::HWND::default();
            if let Some(t) = crate::clipboard::read_text(owner) {
                st.input.chars.extend(t.chars().filter(|c| !c.is_control() || (multiline && *c == '\n')));
            }
        }
        let byte = |s: &str, c: usize| s.char_indices().nth(c).map_or(s.len(), |x| x.0);
        for k in std::mem::take(&mut st.input.keys) {
            let all = st.select_all;
            match k {
                VK_LEFT => st.caret = if all { 0 } else { st.caret.saturating_sub(1) },
                VK_RIGHT => st.caret = if all { n } else { (st.caret + 1).min(s.chars().count()) },
                VK_HOME => st.caret = 0,
                VK_END => st.caret = s.chars().count(),
                VK_BACK | VK_DELETE if all => {
                    s.clear();
                    st.caret = 0;
                }
                VK_BACK if st.caret > 0 => {
                    st.caret -= 1;
                    s.remove(byte(s, st.caret));
                }
                VK_DELETE if st.caret < s.chars().count() => _ = s.remove(byte(s, st.caret)),
                VK_RETURN if multiline => st.input.chars.push('\n'),
                _ => {
                    st.input.keys.push(k);
                    continue;
                }
            }
            st.select_all = false;
        }
        for c in std::mem::take(&mut st.input.chars) {
            if c.is_control() && !(multiline && c == '\n') {
                continue;
            }
            if st.select_all {
                s.clear();
                st.caret = 0;
                st.select_all = false;
            }
            s.insert(byte(s, st.caret), c);
            st.caret += 1;
        }
    }
    pub fn caret(&self) -> usize {
        self.st.caret
    }
    pub fn set_caret(&mut self, c: usize) {
        self.st.caret = c;
        self.st.select_all = false;
    }
    /// Records a shortcut. Returns true when it changes.
    pub fn hotkey_field(&mut self, name: &str, r: RectF, v: &mut Hotkey) -> bool {
        let i = id(name);
        let over = self.mouse_in(r);
        self.st.order.push(i);
        if over && self.st.input.pressed {
            self.st.focus = i;
        }
        if over {
            self.st.cursor = Cursor::Hand;
        }
        let rec = self.st.focus == i;
        let old = *v;
        if rec {
            self.st.recording = true;
            for k in std::mem::take(&mut self.st.input.keys) {
                match k {
                    VK_ESCAPE | VK_TAB => {
                        self.st.focus = 0;
                        if k == VK_TAB {
                            self.st.input.keys.push(k);
                        }
                    }
                    VK_BACK | VK_DELETE if held_mods() == 0 => {
                        *v = Hotkey::NONE;
                        self.st.focus = 0;
                    }
                    VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_MENU | VK_LMENU
                    | VK_RMENU | VK_LWIN | VK_RWIN => {}
                    k => {
                        let h = Hotkey::new(held_mods(), k.0);
                        if h.is_sensible() && Hotkey::parse(&h.show()) == Some(h) {
                            *v = h;
                            self.st.focus = 0;
                        }
                    }
                }
            }
        }
        self.node(i, Role::Edit, name, &v.show(), false, r);
        let t = self.t;
        self.p.rrect(r, 6.0, if t.dark { t.bg } else { t.card });
        self.p.outline(
            r,
            6.0,
            if rec {
                t.accent
            } else if over {
                t.dim
            } else {
                t.border
            },
            1.0,
        );
        let (s, c) =
            if rec { ("Press keys…".into(), t.accent) } else { (v.show(), if v.is_none() { t.dim } else { t.text }) };
        self.p.text(&s, r, 12.5, REGULAR, c, Align::Center);
        old != *v
    }
    pub fn label(&mut self, s: &str, r: RectF, size: f32, weight: i32, c: Color) {
        self.node(id(s), Role::Text, s, "", false, r);
        self.p.text(s, r, size, weight, c, Align::Left);
    }
    /// Clips to `r` and returns the scroll offset for content of height `h` (known from last frame).
    pub fn begin_scroll(&mut self, name: &str, r: RectF, h: f32) -> f32 {
        let i = id(name);
        let max = (h - r.h).max(0.0);
        let over = self.mouse_in(r);
        let wheel = if over { self.st.input.wheel } else { 0.0 };
        let y = self.st.scroll.entry(i).or_insert(0.0);
        *y = (*y - wheel * 60.0).clamp(0.0, max);
        let y = *y;
        if max > 0.0 {
            let th = (r.h * r.h / h).max(30.0);
            let ty = r.y + (r.h - th) * y / max;
            self.p.rrect(rf(r.r() - 6.0, ty + 2.0, 4.0, th - 4.0), 2.0, self.t.dim.a(0.4));
        }
        self.p.push_clip(r);
        self.st.clip = Some(r);
        y
    }
    pub fn end_scroll(&mut self) {
        self.p.pop_clip();
        self.st.clip = None;
    }
    pub fn reset_scroll(&mut self, name: &str) {
        self.st.scroll.remove(&id(name));
    }
}

pub fn held_mods() -> u8 {
    // SAFETY: no preconditions.
    let d = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    (if d(VK_MENU) { MOD_ALT } else { 0 })
        | (if d(VK_CONTROL) { MOD_CTRL } else { 0 })
        | (if d(VK_SHIFT) { MOD_SHIFT } else { 0 })
        | (if d(VK_LWIN) || d(VK_RWIN) { MOD_WIN } else { 0 })
}
fn utf16_to_char(s: &str, u: usize) -> usize {
    let mut n = 0;
    s.chars()
        .take_while(|c| {
            let ok = n < u;
            n += c.len_utf16();
            ok
        })
        .count()
}
fn caret_x(s: &str, c: usize) -> f32 {
    let head: String = s.chars().take(c).collect();
    fx().measure(&head, 13.0, REGULAR, 1e5).0
}
