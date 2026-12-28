//! For tests: draws what egui would, in memory, to look at without a window
//! or a graphics card.

use std::collections::HashMap;

use egui::epaint::{ImageData, Primitive};
use egui::{Color32, ColorImage, TextureId};

#[derive(Default)]
pub struct Canvas(HashMap<TextureId, ColorImage>);

impl Canvas {
    pub fn textures(&mut self, delta: &egui::TexturesDelta) {
        for (id, d) in delta.set.iter().flat_map(|(id, all)| all.iter().map(move |d| (id, d))) {
            let ImageData::Color(new) = &d.image;
            match (d.pos, self.0.get_mut(id)) {
                (Some([x, y]), Some(old)) => {
                    for row in 0..new.size[1] {
                        let to = (y + row) * old.size[0] + x;
                        old.pixels[to..to + new.size[0]].copy_from_slice(&new.pixels[row * new.size[0]..(row + 1) * new.size[0]]);
                    }
                }
                _ => drop(self.0.insert(*id, new.as_ref().clone())),
            }
        }
        for id in &delta.free {
            self.0.remove(id);
        }
    }

    pub fn save(&self, ctx: &egui::Context, out: egui::FullOutput, back: &image::RgbImage, to: &std::path::Path) {
        let ppp = out.pixels_per_point;
        let (w, h) = (back.width() as usize, back.height() as usize);
        let mut px: Vec<[f32; 3]> = back.pixels().map(|p| p.0.map(|c| c as f32)).collect();
        for c in ctx.tessellate(out.shapes, ppp) {
            let Primitive::Mesh(m) = c.primitive else { continue };
            let Some(tex) = self.0.get(&m.texture_id) else { continue };
            let clip = [c.clip_rect.min.x, c.clip_rect.min.y, c.clip_rect.max.x, c.clip_rect.max.y].map(|v| (v * ppp).round().max(0.0) as usize);
            for t in m.indices.as_chunks::<3>().0 {
                let v = [0, 1, 2].map(|i| m.vertices[t[i] as usize]);
                let p = v.map(|v| v.pos * ppp);
                let edge = |a: egui::Pos2, b: egui::Pos2, x: f32, y: f32| (b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x);
                let area = edge(p[0], p[1], p[2].x, p[2].y);
                if area == 0.0 {
                    continue;
                }
                let (lo, hi) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
                for y in (lo.y.max(0.0) as usize).max(clip[1])..(hi.y.max(0.0).ceil() as usize).min(clip[3]).min(h) {
                    for x in (lo.x.max(0.0) as usize).max(clip[0])..(hi.x.max(0.0).ceil() as usize).min(clip[2]).min(w) {
                        let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                        let k = [edge(p[1], p[2], fx, fy) / area, edge(p[2], p[0], fx, fy) / area, edge(p[0], p[1], fx, fy) / area];
                        // (An edge two share is drawn by one of them.)
                        let sign = if area > 0.0 { 1.0 } else { -1.0 };
                        let ours = |i: usize| {
                            let (a, b) = (p[(i + 1) % 3], p[(i + 2) % 3]);
                            let (dx, dy) = ((b.x - a.x) * sign, (b.y - a.y) * sign);
                            k[i] > 0.0 || k[i] == 0.0 && (dy < 0.0 || dy == 0.0 && dx > 0.0)
                        };
                        if !(ours(0) && ours(1) && ours(2)) {
                            continue;
                        }
                        let mix = |f: &dyn Fn(usize) -> f32| k[0] * f(0) + k[1] * f(1) + k[2] * f(2);
                        let texel = sample(tex, mix(&|i| v[i].uv.x), mix(&|i| v[i].uv.y));
                        let c: [f32; 4] = std::array::from_fn(|n| mix(&|i| v[i].color.to_array()[n] as f32) * texel[n] / 255.0);
                        let to = &mut px[y * w + x];
                        for n in 0..3 {
                            to[n] = (c[n] + to[n] * (1.0 - c[3] / 255.0)).min(255.0);
                        }
                    }
                }
            }
        }
        let raw = px.iter().flatten().map(|c| c.round() as u8).collect();
        image::RgbImage::from_raw(w as u32, h as u32, raw).unwrap().save(to).unwrap();
    }
}

fn sample(t: &ColorImage, u: f32, v: f32) -> [f32; 4] {
    let [w, h] = t.size;
    let (x, y) = ((u * w as f32 - 0.5).clamp(0.0, w as f32 - 1.0), (v * h as f32 - 0.5).clamp(0.0, h as f32 - 1.0));
    let (x0, y0) = (x as usize, y as usize);
    let at = |x: usize, y: usize| -> [u8; 4] { Color32::to_array(&t.pixels[y.min(h - 1) * w + x.min(w - 1)]) };
    let (a, b, c, d) = (at(x0, y0), at(x0 + 1, y0), at(x0, y0 + 1), at(x0 + 1, y0 + 1));
    let (fx, fy) = (x.fract(), y.fract());
    std::array::from_fn(|n| (a[n] as f32 * (1.0 - fx) + b[n] as f32 * fx) * (1.0 - fy) + (c[n] as f32 * (1.0 - fx) + d[n] as f32 * fx) * fy)
}
