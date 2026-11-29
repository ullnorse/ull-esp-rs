//! A wobbling torus: per-vertex Phong lighting (diffuse + specular),
//! Gouraud-interpolated across 576 triangles, depth-tested in an 8-bit
//! z-buffer, every frame.

use crate::frame::{H, W};
use crate::gfx::{Gray, cos, sin};

const SEG_U: usize = 24;
const SEG_V: usize = 12;
const VERTS: usize = SEG_U * SEG_V;
const MAJOR: f32 = 1.0;
const MINOR: f32 = 0.45;
const CAMERA: f32 = 4.4;
const FOCAL: f32 = 105.0;
const Z_NEAR: f32 = 2.6;
const Z_SCALE: f32 = 75.0;

#[derive(Copy, Clone, Default)]
struct V {
    x: f32,
    y: f32,
    z: f32,
    i: f32,
    /// Normal points away from the viewer.
    back: bool,
}

#[inline]
fn edge(a: &V, b: &V, px: f32, py: f32) -> f32 {
    (b.x - a.x) * (py - a.y) - (b.y - a.y) * (px - a.x)
}

fn triangle(zbuf: &mut [u8], gray: &mut Gray, a: &V, b: &V, c: &V) {
    if a.back && b.back && c.back {
        return;
    }
    let area = edge(a, b, c.x, c.y);
    if area.abs() < 0.01 {
        return;
    }
    let inv = 1.0 / area;
    let min_x = a.x.min(b.x).min(c.x).max(0.0) as i32;
    let max_x = (a.x.max(b.x).max(c.x) + 1.0).min(W as f32 - 1.0) as i32;
    let min_y = a.y.min(b.y).min(c.y).max(0.0) as i32;
    let max_y = (a.y.max(b.y).max(c.y) + 1.0).min(H as f32 - 1.0) as i32;
    if min_x > max_x || min_y > max_y {
        return;
    }

    // Barycentric weights are linear in x and y: step them instead of
    // evaluating the edge functions per pixel. Depth and light too.
    let px0 = min_x as f32 + 0.5;
    let py0 = min_y as f32 + 0.5;
    let w0_dx = -(c.y - b.y) * inv;
    let w0_dy = (c.x - b.x) * inv;
    let w1_dx = -(a.y - c.y) * inv;
    let w1_dy = (a.x - c.x) * inv;
    let mut w0_row = edge(b, c, px0, py0) * inv;
    let mut w1_row = edge(c, a, px0, py0) * inv;

    for y in min_y..=max_y {
        let mut w0 = w0_row;
        let mut w1 = w1_row;
        let row = y as usize * W;
        for x in min_x..=max_x {
            let w2 = 1.0 - w0 - w1;
            if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                let z = w0 * a.z + w1 * b.z + w2 * c.z;
                let d = ((z - Z_NEAR) * Z_SCALE).clamp(0.0, 254.0) as u8;
                let i = row + x as usize;
                if d < zbuf[i] {
                    zbuf[i] = d;
                    gray[i] = (w0 * a.i + w1 * b.i + w2 * c.i) as u8;
                }
            }
            w0 += w0_dx;
            w1 += w1_dx;
        }
        w0_row += w0_dy;
        w1_row += w1_dy;
    }
}

pub fn draw(scratch: &mut [u8], gray: &mut Gray, t: f32) {
    let zbuf = &mut scratch[..W * H];
    zbuf.fill(255);
    gray.fill(0);

    let (sx, cx) = (sin(t * 0.83), cos(t * 0.83));
    let (sy, cy) = (sin(t * 0.61), cos(t * 0.61));
    let (sz, cz) = (sin(t * 0.29), cos(t * 0.29));
    let rotate = |x: f32, y: f32, z: f32| {
        // X, then Y, then Z.
        let (y, z) = (y * cx - z * sx, y * sx + z * cx);
        let (x, z) = (x * cy + z * sy, -x * sy + z * cy);
        (x * cz - y * sz, x * sz + y * cz, z)
    };

    // Light from upper left, slightly toward the viewer; viewer looks down +z.
    let (lx, ly, lz) = (-0.48f32, -0.56f32, -0.67f32);
    // Half vector between light and view (0, 0, -1), normalised.
    let (hx, hy, hz) = {
        let (x, y, z) = (lx, ly, lz - 1.0);
        let n = 1.0 / crate::gfx::sqrt(x * x + y * y + z * z);
        (x * n, y * n, z * n)
    };

    let mut verts = [V::default(); VERTS];
    for iu in 0..SEG_U {
        let u = iu as f32 * core::f32::consts::TAU / SEG_U as f32;
        let (su, cu) = (sin(u), cos(u));
        for iv in 0..SEG_V {
            let v = iv as f32 * core::f32::consts::TAU / SEG_V as f32;
            let (sv, cv) = (sin(v), cos(v));
            let minor = MINOR + 0.07 * sin(3.0 * u + 2.3 * t);
            let ring = MAJOR + minor * cv;
            let (px, py, pz) = rotate(ring * cu, ring * su, minor * sv);
            let (nx, ny, nz) = rotate(cv * cu, cv * su, sv);

            let diffuse = (nx * lx + ny * ly + nz * lz).max(0.0);
            let s = (nx * hx + ny * hy + nz * hz).max(0.0);
            let s2 = s * s;
            let s4 = s2 * s2;
            let s16 = s4 * s4 * s4 * s4;
            let light = 14.0 + 175.0 * diffuse + 255.0 * s16 * s4;

            let z = pz + CAMERA;
            verts[iu * SEG_V + iv] = V {
                x: 64.0 + px * FOCAL / z,
                y: 32.0 + py * FOCAL / z,
                z,
                i: light.min(255.0),
                // Normal against the eye-to-point vector.
                back: nx * px + ny * py + nz * z > 0.0,
            };
        }
    }

    for iu in 0..SEG_U {
        let nu = (iu + 1) % SEG_U;
        for iv in 0..SEG_V {
            let nv = (iv + 1) % SEG_V;
            let a = &verts[iu * SEG_V + iv];
            let b = &verts[nu * SEG_V + iv];
            let c = &verts[nu * SEG_V + nv];
            let d = &verts[iu * SEG_V + nv];
            triangle(zbuf, gray, a, b, c);
            triangle(zbuf, gray, a, c, d);
        }
    }
}
