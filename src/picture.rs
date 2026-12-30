//! Pictures in memory: cutting, scaling, comparing and turning them into JPEG.
use windows::core::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, IPropertyBag2, PROPBAG2};
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::*;

/// Top-down, 4 bytes a pixel (blue, green, red, alpha).
#[derive(Clone)]
pub struct Frame {
    pub w: i32,
    pub h: i32,
    pub bgra: Vec<u8>,
}

/// Average brightness of every 8x8 block: enough to tell whether something moved.
#[derive(Clone, PartialEq)]
pub struct Grid {
    cols: usize,
    rows: usize,
    cells: Vec<u8>,
}

impl Grid {
    /// How many blocks look different. A blinking text cursor is about 3.
    pub fn changes(&self, other: &Grid) -> usize {
        self.new_changes(other, &mut vec![])
    }

    /// The same, leaving out blocks that keep changing, like a playing video. `seen` counts them.
    pub fn new_changes(&self, other: &Grid, seen: &mut Vec<u8>) -> usize {
        if (self.cols, self.rows) != (other.cols, other.rows) {
            return self.cells.len().max(other.cells.len());
        }
        seen.resize(self.cells.len(), 0);
        let mut n = 0;
        for ((a, b), s) in self.cells.iter().zip(&other.cells).zip(seen) {
            if a.abs_diff(*b) > 5 {
                *s = s.saturating_add(1);
                n += (*s < 10) as usize;
            }
        }
        n
    }
}

/// For each output pixel, the source pixels it covers and their share.
fn spans(src: i32, dst: i32) -> Vec<(usize, Vec<f32>)> {
    let r = src as f32 / dst as f32;
    (0..dst)
        .map(|i| {
            if r >= 1.0 {
                let (a, b) = (i as f32 * r, ((i + 1) as f32 * r).min(src as f32));
                let first = a.floor() as usize;
                let last = (b.ceil() as usize).clamp(first + 1, src as usize);
                let w: Vec<f32> = (first..last).map(|p| (b.min(p as f32 + 1.0) - a.max(p as f32)).max(0.0)).collect();
                let sum: f32 = w.iter().sum::<f32>().max(1e-6);
                (first, w.iter().map(|x| x / sum).collect())
            } else {
                let c = ((i as f32 + 0.5) * r - 0.5).clamp(0.0, (src - 1) as f32);
                let first = c.floor() as usize;
                let f = c - first as f32;
                if first + 1 < src as usize { (first, vec![1.0 - f, f]) } else { (first, vec![1.0]) }
            }
        })
        .collect()
}

impl Frame {
    pub fn filled(w: i32, h: i32, grey: u8) -> Frame {
        let mut bgra = vec![grey; (w * h * 4) as usize];
        bgra.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        Frame { w, h, bgra }
    }

    pub fn crop(&self, x: i32, y: i32, w: i32, h: i32) -> Frame {
        let mut f = Frame::filled(w, h, 225);
        f.paste(self, -x, -y);
        f
    }

    /// A part of the picture just as it is, transparency included.
    pub fn cut(&self, x: i32, y: i32, w: i32, h: i32) -> Frame {
        let mut f = Frame::filled(w, h, 225);
        let (from, to) = (x.max(0), (x + w).min(self.w));
        for yy in y.max(0)..(y + h).min(self.h) {
            if from < to {
                let src = &self.bgra[((yy * self.w + from) * 4) as usize..((yy * self.w + to) * 4) as usize];
                f.bgra[(((yy - y) * w + from - x) * 4) as usize..][..src.len()].copy_from_slice(src);
            }
        }
        f
    }

    /// Whether the fourth byte really means transparency: then no colour is brighter than it. Old
    /// programs leave junk there.
    fn see_through(&self) -> bool {
        self.bgra.chunks_exact(4).all(|p| p[0].max(p[1]).max(p[2]) <= p[3]) && self.bgra.iter().skip(3).step_by(4).any(|a| *a != 0)
    }

    /// Lays another picture on top, honouring its transparency when it has any.
    pub fn paste(&mut self, top: &Frame, x: i32, y: i32) {
        let see_through = top.see_through();
        let (x0, x1) = (x.max(0), (x + top.w).min(self.w));
        for yy in y.max(0)..(y + top.h).min(self.h) {
            for xx in x0..x1 {
                let s = (((yy - y) * top.w + xx - x) * 4) as usize;
                let d = ((yy * self.w + xx) * 4) as usize;
                let keep = if see_through { 255 - top.bgra[s + 3] as u32 } else { 0 };
                for c in 0..3 {
                    let v = top.bgra[s + c] as u32 + self.bgra[d + c] as u32 * keep / 255;
                    self.bgra[d + c] = v.min(255) as u8;
                }
            }
        }
    }

    /// Cuts off a pure black rim, which is what's left of a menu's see-through shadow, and makes black
    /// round corners and frame lines see-through. Says how much went on the left and at the top.
    pub fn without_rim(&self) -> (Frame, i32, i32) {
        let black = |f: &Frame, x: i32, y: i32| f.bgra[((y * f.w + x) * 4) as usize..][..3] == [0, 0, 0];
        let row = |y: &i32| (0..self.w).any(|x| !black(self, x, *y));
        let column = |x: &i32| (0..self.h).any(|y| !black(self, *x, y));
        let (Some(top), Some(bottom)) = ((0..self.h).find(row), (0..self.h).rev().find(row)) else { return (self.clone(), 0, 0) };
        let (left, right) = ((0..self.w).find(column).unwrap_or(0), (0..self.w).rev().find(column).unwrap_or(self.w - 1));
        let mut f = self.cut(left, top, right - left + 1, bottom - top + 1);
        if !f.see_through() {
            f.bgra.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        }
        for y in 0..f.h {
            // How far a corner with a radius of 16 reaches in, and everywhere at least the frame.
            let up = (16 - y.min(f.h - 1 - y)).max(0) as f32;
            let reach = ((16.0 - (256.0 - up * up).sqrt()) as i32).max(2).min(f.w / 2);
            for side in [0, f.w - 1] {
                for x in (0..reach).map(|n| (side - n).abs()) {
                    if !black(&f, x, y) {
                        break;
                    }
                    f.bgra[((y * f.w + x) * 4 + 3) as usize] = 0;
                }
            }
        }
        (f, left, top)
    }

    pub fn resize(&self, w: i32, h: i32) -> Frame {
        let (w, h) = (w.max(1), h.max(1));
        if (w, h) == (self.w, self.h) {
            return self.clone();
        }
        let (xs, ys) = (spans(self.w, w), spans(self.h, h));
        let row = w as usize * 3;
        let mut mid = vec![0f32; row * self.h as usize];
        for (y, out) in mid.chunks_exact_mut(row).enumerate() {
            let src = &self.bgra[y * self.w as usize * 4..][..self.w as usize * 4];
            for ((first, weights), o) in xs.iter().zip(out.chunks_exact_mut(3)) {
                for (k, p) in weights.iter().zip(src[first * 4..].chunks_exact(4)) {
                    o[0] += k * p[0] as f32;
                    o[1] += k * p[1] as f32;
                    o[2] += k * p[2] as f32;
                }
            }
        }
        let mut f = Frame::filled(w, h, 0);
        let mut line = vec![0f32; row];
        for ((first, weights), out) in ys.iter().zip(f.bgra.chunks_exact_mut(w as usize * 4)) {
            line.fill(0.0);
            for (i, k) in weights.iter().enumerate() {
                let src = &mid[(first + i) * row..][..row];
                line.iter_mut().zip(src).for_each(|(l, s)| *l += k * s);
            }
            for (o, l) in out.chunks_exact_mut(4).zip(line.chunks_exact(3)) {
                o[0] = (l[0] + 0.5) as u8;
                o[1] = (l[1] + 0.5) as u8;
                o[2] = (l[2] + 0.5) as u8;
            }
        }
        f
    }

    pub fn grid(&self) -> Grid {
        let (cols, rows) = ((self.w as usize).div_ceil(8), (self.h as usize).div_ceil(8));
        let (mut sum, mut n) = (vec![0u32; cols * rows], vec![0u32; cols * rows]);
        for y in (0..self.h as usize).step_by(2) {
            let line = &self.bgra[y * self.w as usize * 4..][..self.w as usize * 4];
            let at = y / 8 * cols;
            for (x, p) in line.chunks_exact(8).enumerate() {
                sum[at + x / 4] += (p[0] as u32 + 2 * p[1] as u32 + p[2] as u32) / 4;
                n[at + x / 4] += 1;
            }
        }
        Grid { cols, rows, cells: sum.iter().zip(&n).map(|(s, n)| (s / (*n).max(1)) as u8).collect() }
    }

    /// Marks where Claude's own pointer is: a thin orange ring around the spot.
    pub fn pointer(&mut self, x: i32, y: i32) {
        for yy in (y - 15).max(0)..(y + 16).min(self.h) {
            for xx in (x - 15).max(0)..(x + 16).min(self.w) {
                let d = (((xx - x).pow(2) + (yy - y).pow(2)) as f32).sqrt();
                let colour = if (11.5..13.5).contains(&d) { [0, 110, 255] } else if (10.7..14.3).contains(&d) { [255, 255, 255] } else { continue };
                let i = ((yy * self.w + xx) * 4) as usize;
                self.bgra[i..i + 3].copy_from_slice(&colour);
            }
        }
    }

    pub fn jpeg(&self) -> Result<Vec<u8>> {
        let line = (self.w * 3 + 3) / 4 * 4;
        let mut bgr = vec![0u8; (line * self.h) as usize];
        for (o, s) in bgr.chunks_exact_mut(line as usize).zip(self.bgra.chunks_exact(self.w as usize * 4)) {
            o.chunks_exact_mut(3).zip(s.chunks_exact(4)).for_each(|(o, s)| o.copy_from_slice(&s[..3]));
        }
        unsafe {
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = CreateStreamOnHGlobal(Default::default(), true)?;
            let encoder = wic.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let (mut frame, mut options) = (None, None);
            encoder.CreateNewFrame(&mut frame, &mut options)?;
            let (frame, options): (IWICBitmapFrameEncode, IPropertyBag2) = (frame.unwrap(), options.unwrap());
            let set = |name: PCWSTR, value: VARIANT| {
                let bag = PROPBAG2 { pstrName: PWSTR(name.0 as *mut _), ..Default::default() };
                options.Write(1, &bag, &value)
            };
            set(w!("ImageQuality"), number(0.86))?;
            set(w!("JpegYCrCbSubsampling"), byte(WICJpegYCrCbSubsampling444.0 as u8))?; // keeps coloured text sharp
            frame.Initialize(&options)?;
            frame.SetSize(self.w as u32, self.h as u32)?;
            let mut format = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut format)?;
            frame.WritePixels(self.h as u32, line as u32, &bgr)?;
            frame.Commit()?;
            encoder.Commit()?;
            let mut end = 0u64;
            stream.Seek(0, STREAM_SEEK_END, Some(&mut end))?;
            stream.Seek(0, STREAM_SEEK_SET, None)?;
            let mut out = vec![0u8; end as usize];
            stream.Read(out.as_mut_ptr() as *mut _, out.len() as u32, None).ok()?;
            Ok(out)
        }
    }
}

fn number(v: f32) -> VARIANT {
    let mut x = VARIANT::default();
    unsafe {
        (*x.Anonymous.Anonymous).vt = VT_R4;
        (*x.Anonymous.Anonymous).Anonymous.fltVal = v;
    }
    x
}

fn byte(v: u8) -> VARIANT {
    let mut x = VARIANT::default();
    unsafe {
        (*x.Anonymous.Anonymous).vt = VT_UI1;
        (*x.Anonymous.Anonymous).Anonymous.bVal = v;
    }
    x
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { T[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard() {
        for (a, b) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(a.as_bytes()), b);
        }
    }

    #[test]
    fn scaling_keeps_flat_colour_and_edges() {
        let f = Frame::filled(100, 60, 77);
        for (w, h) in [(33, 20), (50, 30), (100, 60), (240, 131)] {
            let r = f.resize(w, h);
            assert_eq!((r.w, r.h, r.bgra.len()), (w, h, (w * h * 4) as usize));
            assert!(r.bgra.chunks(4).all(|p| p[0] == 77 && p[1] == 77 && p[2] == 77));
        }
        let mut half = Frame::filled(8, 1, 0);
        half.bgra[16..].fill(200);
        assert_eq!(half.resize(2, 1).bgra[..8], [0, 0, 0, 255, 200, 200, 200, 255]);
    }

    #[test]
    fn grid_sees_small_changes_only_where_they_are() {
        let a = Frame::filled(320, 200, 255);
        let mut b = a.clone();
        for y in 50..60 {
            let i = (y * 320 + 100) * 4;
            b.bgra[i..i + 12].fill(0);
        }
        assert_eq!(a.grid().changes(&a.grid()), 0);
        let n = a.grid().changes(&b.grid());
        assert!((1..=4).contains(&n), "{n}");
    }

    #[test]
    fn a_black_rim_is_cut_off() {
        let mut f = Frame::filled(20, 12, 0);
        f.paste(&Frame::filled(9, 5, 200), 4, 3);
        let (cut, x, y) = f.without_rim();
        assert_eq!((cut.w, cut.h, x, y), (9, 5, 4, 3));
        assert!(cut.bgra.chunks(4).all(|p| p[0] == 200));
        assert_eq!(Frame::filled(7, 7, 0).without_rim().0.w, 7);
    }

    #[test]
    fn black_corners_let_the_window_below_through() {
        let mut menu = Frame::filled(60, 50, 200);
        for (x, y) in [(0, 0), (1, 0), (2, 0), (0, 1), (59, 49), (58, 49), (30, 0), (0, 25), (3, 25)] {
            menu.bgra[(y * 60 + x) * 4..][..3].fill(0);
        }
        let mut window = Frame::filled(80, 80, 90);
        let (menu, x, y) = menu.without_rim();
        window.paste(&menu, 10 + x, 10 + y);
        let at = |x: usize, y: usize| window.bgra[((10 + y) * 80 + 10 + x) * 4];
        assert_eq!([at(0, 0), at(1, 0), at(2, 0), at(0, 1), at(59, 49), at(58, 49), at(0, 25)], [90; 7]);
        assert_eq!([at(3, 0), at(30, 0), at(3, 25), at(20, 20)], [200, 0, 0, 200]);
    }

    #[test]
    fn real_transparency_survives_junk_does_not() {
        let mut shadow = Frame::filled(30, 30, 100);
        shadow.bgra[..4].copy_from_slice(&[0, 0, 0, 0]);
        shadow.bgra[(15 * 30 + 15) * 4..][..4].copy_from_slice(&[10, 10, 10, 55]);
        let mut junk = shadow.clone();
        junk.bgra[(9 * 30 + 9) * 4 + 3] = 7;
        for (menu, middle) in [(shadow, 10 + 200 * 200 / 255), (junk, 10)] {
            let mut window = Frame::filled(30, 30, 200);
            window.paste(&menu.cut(0, 0, 30, 30).without_rim().0, 0, 0);
            let at = |x: usize, y: usize| window.bgra[(y * 30 + x) * 4] as u32;
            assert_eq!([at(0, 0), at(15, 15), at(9, 9)], [200, middle, 100]);
        }
        let part = Frame::filled(4, 4, 9).cut(-1, 2, 3, 4);
        assert_eq!((part.bgra[0], part.bgra[4], part.bgra[2 * 3 * 4 + 4]), (225, 9, 225));
    }

    #[test]
    fn paste_and_crop_clip_at_the_edges() {
        let mut a = Frame::filled(10, 10, 0);
        a.paste(&Frame::filled(6, 6, 200), 7, -3);
        assert_eq!(a.bgra[(0 * 10 + 8) * 4], 200);
        assert_eq!(a.bgra[(4 * 10 + 8) * 4], 0);
        let c = a.crop(6, 0, 8, 4);
        assert_eq!((c.w, c.h), (8, 4));
        assert_eq!((c.bgra[0], c.bgra[4], c.bgra[7 * 4]), (0, 200, 225));
    }
}
