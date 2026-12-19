//! Procedural ordered-dither background (Bayer 8x8), regenerated a few times
//! per second and upscaled with nearest-neighbour filtering for chunky dots.
//!
//! Scene: black-and-white dithered deep space — a star field, wispy dotted
//! currents sweeping in from the left, a large shaded planet and a tiny moon,
//! plus a faint drifting dust haze. Everything is monochrome and quantised
//! through the Bayer matrix, so it reads like a one-bit dithered illustration.

use egui::{Color32, ColorImage, Context, Rect, TextureHandle, TextureOptions, Ui};

/// Aspect ratio of the dithered scene (texture width / height).
const ASPECT: f32 = 440.0 / 252.0;
const TICK: f32 = 0.12;

const BAYER: [[u8; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

pub struct Dither {
    tex: Option<TextureHandle>,
    t: f32,
    acc: f32,
    size: (usize, usize),
}

impl Dither {
    pub fn new() -> Self {
        Self {
            tex: None,
            t: 0.0,
            acc: 1.0,
            size: (0, 0),
        }
    }

    pub fn paint(&mut self, ui: &Ui, dt: f32, rect: Rect) {
        self.t += dt.clamp(0.0, 0.2);
        self.acc += dt;

        // The texture resolution follows the physical area (~2.8 px per dither
        // cell, capped for 4K panels), so dots stay small in any window size.
        let ra = (rect.width() / rect.height().max(1.0)).max(0.25);
        let ppp = ui.ctx().pixels_per_point();
        let rw = (((rect.width() * ppp) / 2.8).round() as usize).clamp(360, 1024);
        let rh = ((rw as f32 / ra).round() as usize).max(140);
        let resized = self.size != (rw, rh);

        if self.tex.is_none() || self.acc >= TICK || resized {
            self.acc = 0.0;
            self.size = (rw, rh);
            let img = render(self.t, rw, rh, ra);
            match &mut self.tex {
                Some(t) => t.set(img, TextureOptions::NEAREST),
                None => {
                    self.tex = Some(ui.ctx().load_texture("dither", img, TextureOptions::NEAREST))
                }
            }
        }

        if let Some(t) = &self.tex {
            // The scene itself is rendered for the rect's aspect ratio with its
            // proportions preserved (see `render`), so the texture maps 1:1.
            ui.painter().image(
                t.id(),
                rect,
                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    }
}

fn render(t: f32, w: usize, h: usize, ra: f32) -> ColorImage {
    // The scene is designed in a [0,1]x[0,1] space with aspect ASPECT. On a
    // wider screen the full height is kept and extra world is revealed on the
    // sides; on a taller screen the full width is kept and extra world is
    // revealed above/below. Nothing is ever cropped or stretched.
    let wide = ra >= ASPECT;
    let kx = ra / ASPECT;
    let ky = ASPECT / ra;
    let mut buf = vec![0u8; w * h * 4];
    for y in 0..h {
        let fy = (y as f32 + 0.5) / h as f32;
        let brow = &BAYER[y & 7];
        for x in 0..w {
            let fx = (x as f32 + 0.5) / w as f32;
            let (dx, dy) = if wide {
                ((fx - 0.5) * kx + 0.5, fy)
            } else {
                (fx, (fy - 0.5) * ky + 0.5)
            };
            let mut v = 0.0f32;

            // ---- stars -------------------------------------------------------
            let hs = hash(x as i32 * 7 + 1, y as i32 * 13 + 5);
            if hs > 0.9974 {
                let b = (hs - 0.9974) / 0.0026;
                let tw = 0.80 + 0.20 * (t * 1.6 + hs * 400.0).sin();
                v = v.max((0.42 + 0.58 * b) * tw);
            }

            // ---- slow drifting dust haze ------------------------------------
            let q1 = fbm(dx * 1.7 + t * 0.016, dy * 1.7 - t * 0.011, 3);
            let q2 = fbm(dx * 1.7 + 5.2 + t * 0.014, dy * 1.7 + 1.3, 3);
            let dust = fbm(
                dx * 3.1 + q1 * 1.3 + t * 0.021,
                dy * 3.1 + q2 * 1.3 - t * 0.014,
                3,
            );
            let dust_v = ((dust - 0.56) * 0.42).clamp(0.0, 1.0);
            v = v.max(dust_v * 0.30);

            // ---- wispy dotted currents sweeping in from the left ------------
            // band A: sweeping beneath the planet toward the middle
            let ya = 0.34 + 0.38 * dx + 0.08 * (dx * 5.2 + 0.7).sin();
            let fa = (1.0 - dx / 0.56).clamp(0.0, 1.0) * (1.0 + dx / 0.35).clamp(0.0, 1.0);
            let ea = bell((dy - ya) / 0.17) * fa;
            // band B: from the lower-left sweeping down toward the bottom
            let yb = 0.60 + 0.55 * dx + 0.08 * (dx * 4.1 + 2.2).sin();
            let fb = (1.0 - dx / 0.56).clamp(0.0, 1.0) * (1.0 + dx / 0.35).clamp(0.0, 1.0);
            let eb = bell((dy - yb) / 0.15) * fb;

            let mut neb = 0.0f32;
            if ea > 0.01 {
                let n = fbm(
                    dx * 2.1 + q1 * 0.9 + t * 0.028,
                    (dy - ya) * 5.0 + dx * 1.3 + 0.3,
                    4,
                );
                let ridge = 1.0 - (n * 2.0 - 1.0).abs();
                let fil = (ridge * ridge).powf(2.0);
                neb = neb.max(ea * (0.10 + 0.90 * fil) * 0.52);
            }
            if eb > 0.01 {
                let n = fbm(
                    dx * 2.0 + q2 * 0.9 - t * 0.024 + 3.7,
                    (dy - yb) * 5.4 - dx * 1.0 + 1.9,
                    4,
                );
                let ridge = 1.0 - (n * 2.0 - 1.0).abs();
                let fil = (ridge * ridge).powf(2.0);
                neb = neb.max(eb * (0.08 + 0.92 * fil) * 0.46);
            }
            // soften the currents toward the corners
            let vig = 1.0 - 0.30 * ((dx - 0.30).abs() * 1.4 + (dy - 0.42).abs() * 1.1).min(1.0);
            v = v.max(neb * vig);

            // ---- large planet (upper left corner, clear of every drawer) ----
            let pdx = (dx - 0.105) * ASPECT;
            let pdy = dy - 0.23;
            let pd = (pdx * pdx + pdy * pdy).sqrt();
            const PR: f32 = 0.13;
            if pd < PR {
                let nx = pdx / PR;
                let ny = pdy / PR;
                let nz = (1.0 - (nx * nx + ny * ny)).max(0.0).sqrt();
                // light from the upper-left / front
                let l = (-0.52 * nx - 0.48 * ny + 0.71 * nz).max(0.0);
                let mut lit = l.powf(1.35);
                // mottled surface: darker "maria" + fine grain
                let m = fbm(nx * 1.9 + 4.3 + t * 0.006, ny * 1.9 + 1.7, 4);
                let cr = fbm(nx * 5.0 + 8.0, ny * 5.0 + 2.5 + t * 0.005, 3);
                let detail = 0.60 + 0.66 * m + 0.20 * (cr - 0.5);
                lit = (lit * detail).clamp(0.0, 1.0);
                v = (lit * 1.06).clamp(0.0, 1.0);
            } else if pd < PR + 0.014 {
                let g = 1.0 - (pd - PR) / 0.014;
                v = v.max(0.12 * g * g);
            }

            // ---- tiny moon (upper right) ------------------------------------
            let mdx = (dx - 0.90) * ASPECT;
            let mdy = dy - 0.16;
            let md = (mdx * mdx + mdy * mdy).sqrt();
            const MR: f32 = 0.028;
            if md < MR {
                let nx = mdx / MR;
                let ny = mdy / MR;
                let nz = (1.0 - (nx * nx + ny * ny)).max(0.0).sqrt();
                let l = (-0.52 * nx - 0.48 * ny + 0.71 * nz).max(0.0);
                let m = fbm(nx * 2.2 + 1.3, ny * 2.2 + 6.1, 3);
                v = ((l.powf(1.2)) * (0.70 + 0.45 * m) * 1.05).clamp(0.0, 1.0);
            }

            // ---- Bayer 8x8 quantisation -------------------------------------
            let threshold = (brow[x & 7] as f32 + 0.5) / 64.0;
            let on = v > threshold;
            let c = if on {
                (150.0 + 105.0 * v.min(1.0)) as u8
            } else {
                6
            };
            let i = (y * w + x) * 4;
            buf[i] = c;
            buf[i + 1] = c;
            buf[i + 2] = c;
            buf[i + 3] = 255;
        }
    }
    ColorImage::from_rgba_unmultiplied([w, h], &buf)
}

/// Gaussian bell: 1 at the centre, ~0 beyond ±2.
#[inline]
fn bell(u: f32) -> f32 {
    (-(u * u)).exp()
}

fn hash(x: i32, y: i32) -> f32 {
    let mut h = (x as u32)
        .wrapping_mul(374_761_393)
        ^ (y as u32).wrapping_mul(668_265_263);
    h ^= h >> 13;
    h = h.wrapping_mul(1_274_126_177);
    h ^= h >> 16;
    (h & 0xffff) as f32 / 65535.0
}

fn vnoise(x: f32, y: f32) -> f32 {
    let xi = x.floor();
    let yi = y.floor();
    let xf = x - xi;
    let yf = y - yi;
    let u = xf * xf * (3.0 - 2.0 * xf);
    let v = yf * yf * (3.0 - 2.0 * yf);

    let a = hash(xi as i32, yi as i32);
    let b = hash(xi as i32 + 1, yi as i32);
    let c = hash(xi as i32, yi as i32 + 1);
    let d = hash(xi as i32 + 1, yi as i32 + 1);

    (a * (1.0 - u) + b * u) * (1.0 - v) + (c * (1.0 - u) + d * u) * v
}

fn fbm(x: f32, y: f32, octaves: u32) -> f32 {
    let mut amp = 0.5;
    let mut freq = 1.0;
    let mut sum = 0.0;
    let mut norm = 0.0;
    for _ in 0..octaves {
        sum += amp * vnoise(x * freq, y * freq);
        norm += amp;
        amp *= 0.5;
        freq *= 2.0;
    }
    sum / norm
}

/// Kept so the unused-import lint does not fire when the module is edited.
#[allow(dead_code)]
fn _ctx(_: &Context) {}
