//! CPU-side BGRA image and the pixel operations the editor exports with.
use crate::win::Rect;

/// Straight-alpha BGRA, top-down, tightly packed.
#[derive(Clone, PartialEq)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Image {
    pub fn new(w: u32, h: u32) -> Image {
        Image { w, h, px: vec![0; w as usize * h as usize * 4] }
    }
    pub fn stride(&self) -> usize {
        self.w as usize * 4
    }
    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.w as i32, self.h as i32)
    }
    pub fn pixel(&self, x: i32, y: i32) -> Option<[u8; 4]> {
        if !self.bounds().contains((x, y)) {
            return None;
        }
        let i = y as usize * self.stride() + x as usize * 4;
        self.px[i..i + 4].try_into().ok()
    }
    pub fn is_opaque(&self) -> bool {
        self.px.chunks_exact(4).all(|p| p[3] == 255)
    }
    pub fn crop(&self, r: Rect) -> Image {
        let r = r.intersect(&self.bounds());
        let mut px = Vec::with_capacity(r.w as usize * r.h as usize * 4);
        for y in r.y..r.bottom() {
            let i = y as usize * self.stride() + r.x as usize * 4;
            px.extend_from_slice(&self.px[i..i + r.w as usize * 4]);
        }
        Image { w: r.w as u32, h: r.h as u32, px }
    }
    pub fn blit(&mut self, src: &Image, x: i32, y: i32) {
        let d = Rect::new(x, y, src.w as i32, src.h as i32).intersect(&self.bounds());
        let st = self.stride();
        for row in d.y..d.bottom() {
            let s = (row - y) as usize * src.stride() + (d.x - x) as usize * 4;
            let t = row as usize * st + d.x as usize * 4;
            self.px[t..t + d.w as usize * 4].copy_from_slice(&src.px[s..s + d.w as usize * 4]);
        }
    }
    /// Overwrites pixels. Nothing of the original survives, which is what makes redaction permanent.
    pub fn fill(&mut self, r: Rect, bgra: [u8; 4]) {
        let r = r.intersect(&self.bounds());
        let st = self.stride();
        for y in r.y..r.bottom() {
            let i = y as usize * st + r.x as usize * 4;
            for p in self.px[i..i + r.w as usize * 4].chunks_exact_mut(4) {
                p.copy_from_slice(&bgra);
            }
        }
    }
    pub fn rotate_cw(&self) -> Image {
        let (w, h) = (self.w as usize, self.h as usize);
        let mut o = Image::new(self.h, self.w);
        for y in 0..h {
            for x in 0..w {
                let s = (y * w + x) * 4;
                let d = (x * h + (h - 1 - y)) * 4;
                o.px[d..d + 4].copy_from_slice(&self.px[s..s + 4]);
            }
        }
        o
    }
    pub fn flip_h(&self) -> Image {
        let mut o = self.clone();
        let st = o.stride();
        for (d, s) in o.px.chunks_exact_mut(st).zip(self.px.chunks_exact(st)) {
            for (a, b) in d.chunks_exact_mut(4).zip(s.chunks_exact(4).rev()) {
                a.copy_from_slice(b);
            }
        }
        o
    }
    pub fn flip_v(&self) -> Image {
        let mut px = Vec::with_capacity(self.px.len());
        for r in self.px.chunks_exact(self.stride()).rev() {
            px.extend_from_slice(r);
        }
        Image { px, ..*self }
    }
    /// Separable resampling: area average when shrinking, bilinear when enlarging.
    pub fn resize(&self, nw: u32, nh: u32) -> Image {
        let (nw, nh) = (nw.max(1), nh.max(1));
        if (nw, nh) == (self.w, self.h) {
            return self.clone();
        }
        let wx = weights(self.w as usize, nw as usize);
        let wy = weights(self.h as usize, nh as usize);
        let mut mid = vec![0f32; nw as usize * self.h as usize * 4];
        for (src, dst) in self.px.chunks_exact(self.stride()).zip(mid.chunks_exact_mut(nw as usize * 4)) {
            for ((start, ws), d) in wx.iter().zip(dst.chunks_exact_mut(4)) {
                for (k, w) in ws.iter().enumerate() {
                    let s = &src[(start + k) * 4..];
                    // Premultiply so transparent pixels do not bleed their colour.
                    let a = s[3] as f32 / 255.0 * w;
                    d[0] += s[0] as f32 * a;
                    d[1] += s[1] as f32 * a;
                    d[2] += s[2] as f32 * a;
                    d[3] += a;
                }
            }
        }
        let mut o = Image::new(nw, nh);
        let ms = nw as usize * 4;
        let mut acc = vec![0f32; ms];
        for ((start, ws), out) in wy.iter().zip(o.px.chunks_exact_mut(ms)) {
            acc.fill(0.0);
            for (k, w) in ws.iter().enumerate() {
                for (a, s) in acc.iter_mut().zip(&mid[(start + k) * ms..]) {
                    *a += s * w;
                }
            }
            for (o, a) in out.chunks_exact_mut(4).zip(acc.chunks_exact(4)) {
                let al = a[3].max(1e-6);
                for c in 0..3 {
                    o[c] = (a[c] / al + 0.5) as u8;
                }
                o[3] = (a[3] * 255.0 + 0.5) as u8;
            }
        }
        o
    }
    pub fn pixelate(&mut self, r: Rect, block: i32) {
        let r = r.intersect(&self.bounds());
        let block = block.max(2);
        let mut y = r.y;
        while y < r.bottom() {
            let mut x = r.x;
            while x < r.right() {
                let c = Rect::new(x, y, block, block).intersect(&r);
                let mut s = [0u32; 4];
                for yy in c.y..c.bottom() {
                    let i = yy as usize * self.stride() + c.x as usize * 4;
                    for p in self.px[i..i + c.w as usize * 4].chunks_exact(4) {
                        for k in 0..4 {
                            s[k] += p[k] as u32;
                        }
                    }
                }
                let n = (c.w * c.h).max(1) as u32;
                self.fill(c, s.map(|v| (v / n) as u8));
                x += block;
            }
            y += block;
        }
    }
    /// Three box passes approximate a Gaussian. Samples stay inside `r`.
    pub fn blur(&mut self, r: Rect, radius: i32) {
        let r = r.intersect(&self.bounds());
        if r.is_empty() {
            return;
        }
        let mut t = self.crop(r);
        for _ in 0..3 {
            t = t.box_h(radius).transpose();
            t = t.box_h(radius).transpose();
        }
        self.blit(&t, r.x, r.y);
    }
    fn transpose(&self) -> Image {
        let (w, h) = (self.w as usize, self.h as usize);
        let mut o = Image::new(self.h, self.w);
        // Tiled to stay cache friendly on large regions.
        for ty in (0..h).step_by(32) {
            for tx in (0..w).step_by(32) {
                for y in ty..(ty + 32).min(h) {
                    for x in tx..(tx + 32).min(w) {
                        let (s, d) = ((y * w + x) * 4, (x * h + y) * 4);
                        o.px[d..d + 4].copy_from_slice(&self.px[s..s + 4]);
                    }
                }
            }
        }
        o
    }
    fn box_h(&self, radius: i32) -> Image {
        let w = self.w as i32;
        let rad = radius.clamp(1, (w - 1).max(1));
        let n = (2 * rad + 1) as u32;
        let mut o = Image::new(self.w, self.h);
        let st = self.stride();
        let at = |x: i32| x.clamp(0, w - 1) as usize * 4;
        for (s, d) in self.px.chunks_exact(st).zip(o.px.chunks_exact_mut(st)) {
            let mut sum = [0u32; 4];
            for x in -rad..=rad {
                for k in 0..4 {
                    sum[k] += s[at(x) + k] as u32;
                }
            }
            for x in 0..w {
                let i = x as usize * 4;
                for k in 0..4 {
                    d[i + k] = ((sum[k] + n / 2) / n) as u8;
                    sum[k] = sum[k] + s[at(x + rad + 1) + k] as u32 - s[at(x - rad) + k] as u32;
                }
            }
        }
        o
    }
    /// Keeps the inside of a polygon (even-odd rule). Outside becomes transparent white, so
    /// applications that ignore alpha show white instead of black.
    pub fn mask_polygon(&mut self, pts: &[(i32, i32)]) {
        let st = self.stride();
        let w = self.w as f32;
        let mut xs: Vec<f32> = Vec::new();
        for y in 0..self.h as usize {
            let fy = y as f32 + 0.5;
            xs.clear();
            for i in 0..pts.len() {
                let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
                let (ay, by) = (a.1 as f32, b.1 as f32);
                if (ay <= fy) != (by <= fy) {
                    xs.push(a.0 as f32 + (fy - ay) / (by - ay) * (b.0 - a.0) as f32);
                }
            }
            xs.sort_by(f32::total_cmp);
            let row = &mut self.px[y * st..(y + 1) * st];
            let mut from = 0usize;
            for s in xs.chunks_exact(2) {
                let a = s[0].round().clamp(0.0, w) as usize;
                let b = s[1].round().clamp(0.0, w) as usize;
                clear(&mut row[from * 4..a.max(from) * 4]);
                from = from.max(b);
            }
            clear(&mut row[from * 4..]);
        }
        fn clear(r: &mut [u8]) {
            r.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[255, 255, 255, 0]));
        }
    }
}

/// For each output sample: first input index and normalised weights.
fn weights(src: usize, dst: usize) -> Vec<(usize, Vec<f32>)> {
    let ratio = src as f32 / dst as f32;
    let sup = ratio.max(1.0);
    (0..dst)
        .map(|i| {
            let c = (i as f32 + 0.5) * ratio;
            let lo = ((c - sup).floor().max(0.0) as usize).min(src - 1);
            let hi = ((c + sup).ceil() as usize).clamp(lo + 1, src);
            let mut ws: Vec<f32> =
                (lo..hi).map(|j| (1.0 - ((j as f32 + 0.5 - c) / sup).abs()).max(0.0)).collect();
            let s: f32 = ws.iter().sum();
            if s <= 0.0 {
                ws.fill(1.0 / (hi - lo) as f32);
            } else {
                ws.iter_mut().for_each(|w| *w /= s);
            }
            (lo, ws)
        })
        .collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    pub fn noise(w: u32, h: u32, seed: u32) -> Image {
        let mut s = seed | 1;
        let mut i = Image::new(w, h);
        for p in i.px.chunks_exact_mut(4) {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            p.copy_from_slice(&[s as u8, (s >> 8) as u8, (s >> 16) as u8, 255]);
        }
        i
    }
    #[test]
    fn geometry_round_trips() {
        let a = noise(37, 21, 9);
        assert!(a.rotate_cw().rotate_cw().rotate_cw().rotate_cw() == a);
        assert!(a.flip_h().flip_h() == a && a.flip_v().flip_v() == a);
        assert!(a.transpose().transpose() == a);
        assert_eq!(a.rotate_cw().pixel(20, 0), a.pixel(0, 0));
    }
    #[test]
    fn resize_keeps_flat_colour() {
        let mut a = Image::new(50, 40);
        a.fill(a.bounds(), [10, 200, 30, 255]);
        for (w, h) in [(7, 5), (131, 90), (1, 1)] {
            let b = a.resize(w, h);
            assert!(b.px.chunks_exact(4).all(|p| p == [10, 200, 30, 255]));
        }
    }
    #[test]
    fn effects_stay_inside_their_region() {
        let a = noise(64, 64, 3);
        let r = Rect::new(10, 12, 20, 9);
        for mode in 0..3 {
            let mut b = a.clone();
            match mode {
                0 => b.blur(r, 6),
                1 => b.pixelate(r, 5),
                _ => b.fill(r, [0, 0, 0, 255]),
            }
            for y in 0..64 {
                for x in 0..64 {
                    if !r.contains((x, y)) {
                        assert_eq!(a.pixel(x, y), b.pixel(x, y));
                    }
                }
            }
            assert!(a != b);
        }
    }
    #[test]
    fn crop_clamps_and_polygon_masks() {
        let mut a = noise(20, 20, 5);
        assert_eq!(a.crop(Rect::new(-5, 15, 10, 50)).w, 5);
        a.mask_polygon(&[(5, 5), (15, 5), (15, 15), (5, 15)]);
        assert_eq!(a.pixel(4, 10), Some([255, 255, 255, 0]));
        assert_eq!(a.pixel(5, 10).unwrap()[3], 255);
        assert_eq!(a.pixel(15, 10), Some([255, 255, 255, 0]));
        assert_eq!(a.pixel(10, 4), Some([255, 255, 255, 0]));
    }
}
