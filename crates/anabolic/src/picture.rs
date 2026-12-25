// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! A user interface drawn into a picture instead of a window: what the
//! session card is made with. egui lays the picture out and turns it into
//! triangles as it does for a window; here the triangles are filled in
//! software. So the picture has the size and the sharpness it is asked
//! for, whatever the window's, and needs no window on screen at all.
//!
//! Only what such a picture uses is done: triangles with a colour at each
//! corner and one texture read between its texels, blended as egui's own
//! painters blend (premultiplied, in gamma space). Painter callbacks are
//! left out.

use std::collections::HashMap;

use eframe::egui::epaint::{ImageData, ImageDelta, Primitive, Vertex};
use eframe::egui::{self, Color32, ColorImage, Pos2, Rect, TextureId, Vec2};

/// A texture as egui hands it over: the font atlas, mostly.
#[derive(Default)]
struct Texture {
    width: usize,
    height: usize,
    pixels: Vec<Color32>,
}

impl Texture {
    /// Sets it whole, or a part of it.
    fn apply(&mut self, delta: &ImageDelta) {
        let ImageData::Color(image) = &delta.image;
        let [w, h] = image.size;
        match delta.pos {
            None => {
                self.width = w;
                self.height = h;
                self.pixels.clone_from(&image.pixels);
            }
            Some([x, y]) => {
                for row in 0..h {
                    let from = (y + row) * self.width + x;
                    let (Some(to), Some(new)) = (
                        self.pixels.get_mut(from..from + w),
                        image.pixels.get(row * w..(row + 1) * w),
                    ) else {
                        return;
                    };
                    to.copy_from_slice(new);
                }
            }
        }
    }

    fn texel(&self, x: isize, y: isize) -> [f32; 4] {
        let x = x.clamp(0, self.width as isize - 1) as usize;
        let y = y.clamp(0, self.height as isize - 1) as usize;
        self.pixels[y * self.width + x].to_array().map(f32::from)
    }

    /// Its colour at a place, 0 to 1 across it: between the four texels
    /// around, and held at the edges.
    fn sample(&self, uv: Pos2) -> [f32; 4] {
        if self.pixels.is_empty() {
            return [255.0; 4];
        }
        let x = uv.x * self.width as f32 - 0.5;
        let y = uv.y * self.height as f32 - 0.5;
        let (left, top) = (x.floor(), y.floor());
        let (fx, fy) = (x - left, y - top);
        let (left, top) = (left as isize, top as isize);
        let mut out = [0.0; 4];
        for (dx, dy, weight) in [
            (0, 0, (1.0 - fx) * (1.0 - fy)),
            (1, 0, fx * (1.0 - fy)),
            (0, 1, (1.0 - fx) * fy),
            (1, 1, fx * fy),
        ] {
            if weight > 0.0 {
                let texel = self.texel(left + dx, top + dy);
                for (o, t) in out.iter_mut().zip(texel) {
                    *o += t * weight;
                }
            }
        }
        out
    }
}

/// The picture being filled.
struct Target {
    width: usize,
    pixels: Vec<Color32>,
}

impl Target {
    /// Puts a colour over a pixel: premultiplied, 0 to 255 a channel.
    fn blend(&mut self, x: usize, y: usize, src: [f32; 4]) {
        if src[3] <= 0.0 {
            return;
        }
        let pixel = &mut self.pixels[y * self.width + x];
        let under = pixel.to_array();
        let keep = 1.0 - src[3] / 255.0;
        let over = |i: usize| {
            (src[i] + f32::from(under[i]) * keep)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        *pixel = Color32::from_rgba_premultiplied(over(0), over(1), over(2), over(3));
    }
}

/// Steps to a pixel: corners are put on this grid, so that two triangles
/// sharing an edge agree, to the pixel, on whose each pixel is.
const SUB: i64 = 256;

/// Twice the area of the triangle from → to → p; its sign says on which
/// side of the edge p is.
fn edge(from: (i64, i64), to: (i64, i64), p: (i64, i64)) -> i64 {
    (p.0 - from.0) * (to.1 - from.1) - (p.1 - from.1) * (to.0 - from.0)
}

/// Whether a pixel whose centre is right on this edge belongs to the
/// triangle: on its left and top edges it does, on the others not, so
/// that the neighbour beyond the edge takes it and nobody paints it
/// twice. The inside is where `edge` is positive.
fn owns_its_pixels(from: (i64, i64), to: (i64, i64)) -> bool {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    dy > 0 || (dy == 0 && dx < 0)
}

/// Fills one triangle. `clip`: the pixels it may touch, as left, top,
/// right and bottom, the last two not included.
fn triangle(
    target: &mut Target,
    clip: [i64; 4],
    corners: [&Vertex; 3],
    texture: Option<&Texture>,
    scale: f32,
) {
    let place = |v: &Vertex| {
        (
            (v.pos.x * scale * SUB as f32).round() as i64,
            (v.pos.y * scale * SUB as f32).round() as i64,
        )
    };
    let [a, mut b, mut c] = corners;
    let (pa, mut pb, mut pc) = (place(a), place(b), place(c));
    let mut area = edge(pa, pb, pc);
    if area == 0 {
        return;
    }
    // egui winds its triangles either way: turned so that inside is
    // positive.
    if area < 0 {
        std::mem::swap(&mut b, &mut c);
        std::mem::swap(&mut pb, &mut pc);
        area = -area;
    }
    let left = pa.0.min(pb.0).min(pc.0).div_euclid(SUB).max(clip[0]);
    let top = pa.1.min(pb.1).min(pc.1).div_euclid(SUB).max(clip[1]);
    let right = (pa.0.max(pb.0).max(pc.0).div_euclid(SUB) + 1).min(clip[2]);
    let bottom = (pa.1.max(pb.1).max(pc.1).div_euclid(SUB) + 1).min(clip[3]);
    if left >= right || top >= bottom {
        return;
    }
    // What a pixel on an edge needs to count as inside.
    let least = |from, to| if owns_its_pixels(from, to) { 0 } else { 1 };
    let (least_a, least_b, least_c) = (least(pb, pc), least(pc, pa), least(pa, pb));
    // One pixel to the right changes each weight by its edge's height.
    let (step_a, step_b, step_c) = (
        (pc.1 - pb.1) * SUB,
        (pa.1 - pc.1) * SUB,
        (pb.1 - pa.1) * SUB,
    );
    let colors = [a, b, c].map(|v| v.color.to_array().map(f32::from));
    // A shape of one colour reads one texel, the white one.
    let one_texel =
        (a.uv == b.uv && b.uv == c.uv).then(|| texture.map_or([255.0; 4], |t| t.sample(a.uv)));
    let whole = area as f32;
    for y in top..bottom {
        let centre = (left * SUB + SUB / 2, y * SUB + SUB / 2);
        let mut wa = edge(pb, pc, centre);
        let mut wb = edge(pc, pa, centre);
        let mut wc = edge(pa, pb, centre);
        for x in left..right {
            if wa >= least_a && wb >= least_b && wc >= least_c {
                let (la, lb, lc) = (wa as f32 / whole, wb as f32 / whole, wc as f32 / whole);
                let texel = one_texel.unwrap_or_else(|| {
                    let uv = Pos2::new(
                        a.uv.x * la + b.uv.x * lb + c.uv.x * lc,
                        a.uv.y * la + b.uv.y * lb + c.uv.y * lc,
                    );
                    texture.map_or([255.0; 4], |t| t.sample(uv))
                });
                let mut src = [0.0; 4];
                for (i, s) in src.iter_mut().enumerate() {
                    let corner = colors[0][i] * la + colors[1][i] * lb + colors[2][i] * lc;
                    *s = corner * texel[i] / 255.0;
                }
                target.blend(x as usize, y as usize, src);
            }
            wa += step_a;
            wb += step_b;
            wc += step_c;
        }
    }
}

/// Draws `add` into a picture of `size` points, `scale` pixels to a
/// point, on `background`, with the app's fonts and colours.
pub fn draw(
    size: Vec2,
    scale: f32,
    background: Color32,
    mut add: impl FnMut(&mut egui::Ui),
) -> ColorImage {
    let ctx = egui::Context::default();
    crate::theme::apply(&ctx);
    let mut textures: HashMap<TextureId, Texture> = HashMap::new();
    let mut shapes = Vec::new();
    let mut pixels_per_point = scale;
    // Twice: what is placed by sizes learnt in the first pass (text set
    // from the right, lines that wrap) is in its place in the second.
    for _ in 0..2 {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            viewports: std::iter::once((
                egui::ViewportId::ROOT,
                egui::ViewportInfo {
                    native_pixels_per_point: Some(scale),
                    ..Default::default()
                },
            ))
            .collect(),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| add(ui));
        // Taken out, not only read: egui checks that none is left behind.
        for (id, deltas) in out.textures_delta.set.drain() {
            let texture = textures.entry(id).or_default();
            for delta in &deltas {
                texture.apply(delta);
            }
        }
        out.textures_delta.free.clear();
        shapes = std::mem::take(&mut out.shapes);
        pixels_per_point = out.pixels_per_point;
    }
    let width = (size.x * pixels_per_point).round().max(1.0) as usize;
    let height = (size.y * pixels_per_point).round().max(1.0) as usize;
    let mut target = Target {
        width,
        pixels: vec![background; width * height],
    };
    for clipped in ctx.tessellate(shapes, pixels_per_point) {
        let Primitive::Mesh(mesh) = &clipped.primitive else {
            continue;
        };
        // As a graphics card's scissor does: to the nearest pixel.
        let edge_px =
            |v: f32, most: usize| ((v * pixels_per_point).round().max(0.0) as i64).min(most as i64);
        let clip = [
            edge_px(clipped.clip_rect.min.x, width),
            edge_px(clipped.clip_rect.min.y, height),
            edge_px(clipped.clip_rect.max.x, width),
            edge_px(clipped.clip_rect.max.y, height),
        ];
        let texture = textures.get(&mesh.texture_id);
        let (triangles, _) = mesh.indices.as_chunks::<3>();
        for corners in triangles {
            let corner = |i: usize| mesh.vertices.get(corners[i] as usize);
            if let (Some(a), Some(b), Some(c)) = (corner(0), corner(1), corner(2)) {
                triangle(&mut target, clip, [a, b, c], texture, pixels_per_point);
            }
        }
    }
    ColorImage::new([width, height], target.pixels)
}

/// The picture as a PNG file. It is written without transparency: what
/// was drawn stands on a background of its own.
pub fn png(image: &ColorImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let [width, height] = image.size;
    let mut encoder = png::Encoder::new(&mut out, width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    let rgb: Vec<u8> = image
        .pixels
        .iter()
        .flat_map(|p| {
            let [r, g, b, _] = p.to_array();
            [r, g, b]
        })
        .collect();
    writer.write_image_data(&rgb).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Stroke, StrokeKind, vec2};

    const WHITE: Color32 = Color32::WHITE;

    #[test]
    fn a_shape_fills_its_pixels_once() {
        // Half see-through red over white, from 10 to 30 points at two
        // pixels a point: were the two triangles' shared edge painted
        // twice, a darker line would cross it.
        let red = Color32::from_rgba_unmultiplied(255, 0, 0, 128);
        let image = draw(vec2(40.0, 40.0), 2.0, WHITE, |ui| {
            ui.painter().rect_filled(
                Rect::from_min_max(Pos2::new(10.0, 10.0), Pos2::new(30.0, 30.0)),
                0.0,
                red,
            );
        });
        assert_eq!(image.size, [80, 80]);
        let at = |x: usize, y: usize| image.pixels[y * 80 + x];
        let inside = at(40, 40);
        assert!(
            inside.r() == 255 && (120..=135).contains(&inside.g()),
            "{inside:?}"
        );
        // A pixel in from each side, the anti-aliased rim left out.
        for y in 22..58 {
            for x in 22..58 {
                assert_eq!(at(x, y), inside, "at {x},{y}");
            }
        }
        for (x, y) in [(5, 5), (40, 15), (15, 40), (40, 64), (64, 40), (75, 75)] {
            assert_eq!(at(x, y), WHITE, "at {x},{y}");
        }
    }

    #[test]
    fn text_and_lines_are_drawn_and_kept_to_their_place() {
        let image = draw(vec2(200.0, 60.0), 2.0, Color32::BLACK, |ui| {
            ui.painter().text(
                Pos2::new(10.0, 10.0),
                egui::Align2::LEFT_TOP,
                "Frames 144",
                egui::FontId::proportional(20.0),
                WHITE,
            );
            // Cut off by its clip: only the left half of it may show.
            ui.painter_at(Rect::from_min_max(
                Pos2::new(0.0, 40.0),
                Pos2::new(100.0, 60.0),
            ))
            .rect_stroke(
                Rect::from_min_max(Pos2::new(20.0, 44.0), Pos2::new(180.0, 56.0)),
                0.0,
                Stroke::new(2.0, WHITE),
                StrokeKind::Inside,
            );
        });
        assert_eq!(image.size, [400, 120]);
        let lit = |x0: usize, y0: usize, x1: usize, y1: usize| {
            (y0..y1)
                .flat_map(|y| (x0..x1).map(move |x| (x, y)))
                .filter(|&(x, y)| image.pixels[y * 400 + x].r() > 128)
                .count()
        };
        // The text: many lit pixels where it stands, none far right.
        assert!(lit(20, 20, 260, 70) > 400, "{}", lit(20, 20, 260, 70));
        assert_eq!(lit(300, 0, 400, 78), 0);
        // The frame: its left side, and nothing past the clip.
        assert!(lit(40, 88, 200, 112) > 300);
        assert_eq!(lit(200, 80, 400, 120), 0);
    }

    #[test]
    fn the_picture_is_written_as_a_png_that_reads_back() {
        let mut image = ColorImage::filled([3, 2], Color32::from_rgb(10, 20, 30));
        image.pixels[5] = Color32::from_rgb(200, 100, 50);
        let file = png(&image).unwrap();
        assert_eq!(&file[..8], b"\x89PNG\r\n\x1a\n");
        let mut reader = png::Decoder::new(std::io::Cursor::new(&file))
            .read_info()
            .unwrap();
        let mut pixels = vec![0; 3 * 2 * 3];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((info.width, info.height), (3, 2));
        assert_eq!(&pixels[..3], &[10, 20, 30]);
        assert_eq!(&pixels[15..], &[200, 100, 50]);
    }
}
