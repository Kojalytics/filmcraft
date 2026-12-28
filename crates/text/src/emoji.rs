//! Emoji of a phone's own font. iOS keeps the pictures of "Apple Color Emoji" in a format only its
//! own text drawing reads, so the app registers the font (for its characters and widths) with a
//! function that draws one glyph, and the text engine places the pictures among the letters.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use filmcraft_color::srgb_to_linear;

use crate::fonts::{self, FaceId};
use crate::layout::Layout;
use crate::raster::{Xform, apply, xform_scale};

/// A drawn glyph.
#[derive(Clone, Debug)]
pub struct GlyphPicture {
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA rows (sRGB), packed.
    pub bgra: Vec<u8>,
    /// Where it goes: left, top, right, bottom in font units from the pen, y down.
    pub rect: [f32; 4],
}

/// Draws glyph `gid` of the emoji font at `ppem` pixels per em.
pub type DrawGlyph = fn(gid: u32, ppem: f32) -> Option<GlyphPicture>;

static EMOJI: OnceLock<(FaceId, DrawGlyph)> = OnceLock::new();

/// Takes `font` for emoji, with `draw` drawing its glyphs. The first call counts.
pub fn use_emoji_font(font: &'static [u8], draw: DrawGlyph) {
    if EMOJI.get().is_none()
        && let Some(face) = fonts::add_static_font(font)
    {
        let _ = EMOJI.set((face, draw));
    }
}

/// The emoji font's face.
pub(crate) fn face() -> Option<FaceId> {
    EMOJI.get().map(|e| e.0)
}

/// Whether `c` is drawn from the emoji font: a sign of its own, or one that asks for its coloured
/// form with the variation selector after it.
pub(crate) fn is_emoji(c: char, next: Option<char>) -> bool {
    c as u32 >= 0x1_F000 || next == Some('\u{FE0F}')
}

/// Whether `c` belongs to the emoji before it (joiners, selectors, key caps, flags of regions).
pub(crate) fn joins(c: char) -> bool {
    matches!(c, '\u{200D}' | '\u{FE0F}' | '\u{20E3}' | '\u{E0020}'..='\u{E007F}')
}

/// A picture as premultiplied linear light, ready to be mixed.
struct Picture {
    w: usize,
    h: usize,
    px: Vec<[f32; 4]>,
    rect: [f32; 4],
}

/// Most pictures kept for the next frame.
const MAX_PICTURES: usize = 128;

fn picture(gid: u32, px: f32) -> Option<Arc<Picture>> {
    static PICTURES: Mutex<Option<HashMap<(u32, u32), Option<Arc<Picture>>>>> = Mutex::new(None);
    // one picture serves every size up to the next power of two, so an animated size draws few
    let ppem = if px.is_finite() { (px.max(16.0) as u32).next_power_of_two().min(512) } else { 64 };
    if let Some(known) = PICTURES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).get(&(gid, ppem)) {
        return known.clone();
    }
    let drawn = EMOJI.get().and_then(|(_, draw)| draw(gid, ppem as f32)).and_then(linear).map(Arc::new);
    let mut all = PICTURES.lock().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_with(HashMap::new);
    if all.len() >= MAX_PICTURES {
        all.clear();
    }
    all.insert((gid, ppem), drawn.clone());
    drawn
}

fn linear(p: GlyphPicture) -> Option<Picture> {
    let (w, h) = (p.width as usize, p.height as usize);
    let [l, t, r, b] = p.rect;
    if w == 0 || h == 0 || p.bgra.len() != w.checked_mul(h)?.checked_mul(4)? || !(r - l > 0.0 && b - t > 0.0) {
        return None;
    }
    let px = p
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| {
            let a = f32::from(c[3]) / 255.0;
            let lin = |v: u8| if a > 0.0 { srgb_to_linear((f32::from(v) / 255.0 / a).min(1.0)) * a } else { 0.0 };
            [lin(c[2]), lin(c[1]), lin(c[0]), a]
        })
        .collect();
    Some(Picture { w, h, px, rect: p.rect })
}

/// Paints the emoji of `l` over `px`, a `w`×`h` picture of premultiplied linear light whose
/// top-left corner lies at `origin`.
pub fn paint(l: &Layout, m: &Xform, px: &mut [f32], w: usize, h: usize, origin: (i32, i32)) {
    let Some(emoji) = face() else { return };
    if px.len() < w * h * 4 {
        return;
    }
    for g in l.glyphs.iter().filter(|g| g.face == emoji) {
        let Some(p) = picture(g.id, g.size * xform_scale(m)) else { continue };
        let k = g.size / fonts::face(g.face).units_per_em();
        let [x0, y0, x1, y1] = p.rect.map(|v| v * k);
        // picture pixel → the glyph's place → device
        let (sx, sy) = ((x1 - x0) / p.w as f32, (y1 - y0) / p.h as f32);
        let t = [m[0] * sx, m[1] * sx, m[2] * sy, m[3] * sy, 0.0, 0.0];
        let (e, f) = apply(m, g.x + x0, g.y + y0);
        let (e, f) = (e - origin.0 as f32, f - origin.1 as f32);
        let det = t[0] * t[3] - t[1] * t[2];
        if !det.is_finite() || det.abs() < 1e-9 {
            continue;
        }
        let corner = |u: f32, v: f32| (t[0] * u + t[2] * v + e, t[1] * u + t[3] * v + f);
        let cs = [corner(0.0, 0.0), corner(p.w as f32, 0.0), corner(0.0, p.h as f32), corner(p.w as f32, p.h as f32)];
        let span = |v: [f32; 4], most: usize| {
            let (lo, hi) = v.iter().fold((f32::MAX, f32::MIN), |(a, b), &x| (a.min(x), b.max(x)));
            (lo.floor().clamp(0.0, most as f32) as usize, hi.ceil().clamp(0.0, most as f32) as usize)
        };
        let (xa, xb) = span(cs.map(|c| c.0), w);
        let (ya, yb) = span(cs.map(|c| c.1), h);
        for y in ya..yb {
            for x in xa..xb {
                let (dx, dy) = (x as f32 + 0.5 - e, y as f32 + 0.5 - f);
                let (u, v) = ((t[3] * dx - t[2] * dy) / det - 0.5, (t[0] * dy - t[1] * dx) / det - 0.5);
                let c = sample(&p, u, v);
                if c[3] > 0.0
                    && let Some(d) = px.get_mut((y * w + x) * 4..(y * w + x) * 4 + 4)
                {
                    d.iter_mut().zip(c).for_each(|(d, s)| *d = s + *d * (1.0 - c[3]));
                }
            }
        }
    }
}

/// The picture between its pixels, empty outside.
fn sample(p: &Picture, u: f32, v: f32) -> [f32; 4] {
    let (fu, fv) = (u.floor(), v.floor());
    if fu < -1.0 || fv < -1.0 || fu >= p.w as f32 || fv >= p.h as f32 {
        return [0.0; 4];
    }
    let (au, av) = (u - fu, v - fv);
    let at = |x: f32, y: f32| if x < 0.0 || y < 0.0 || x >= p.w as f32 || y >= p.h as f32 { [0.0; 4] } else { p.px[y as usize * p.w + x as usize] };
    let (a, b, c, d) = (at(fu, fv), at(fu + 1.0, fv), at(fu, fv + 1.0), at(fu + 1.0, fv + 1.0));
    std::array::from_fn(|i| (a[i] * (1.0 - au) + b[i] * au) * (1.0 - av) + (c[i] * (1.0 - au) + d[i] * au) * av)
}
