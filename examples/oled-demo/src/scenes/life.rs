//! Conway's Game of Life on a 128x64 torus, one generation per frame, with
//! fading trails. Reseeds when the board settles; drops in R-pentominoes now
//! and then to keep it busy.

use crate::frame::{H, W};
use crate::gfx::{Gray, Rng};

const N: usize = W * H;

pub fn enter(scratch: &mut [u8], rng: &mut Rng) {
    seed(&mut scratch[..N], rng);
    scratch[2 * N..2 * N + 8].fill(0);
}

fn seed(cells: &mut [u8], rng: &mut Rng) {
    for c in cells.iter_mut() {
        *c = u8::from(rng.next() % 100 < 33);
    }
}

fn pentomino(cells: &mut [u8], rng: &mut Rng) {
    let x0 = (rng.next() as usize) % W;
    let y0 = (rng.next() as usize) % H;
    for (dx, dy) in [(1, 0), (2, 0), (0, 1), (1, 1), (1, 2)] {
        cells[((y0 + dy) % H) * W + (x0 + dx) % W] = 1;
    }
}

pub fn draw(scratch: &mut [u8], rng: &mut Rng, gray: &mut Gray, frame: u32) {
    let (cells, rest) = scratch.split_at_mut(N);
    let (next, rest) = rest.split_at_mut(N);
    // Small history of populations to spot a settled board.
    let history = &mut rest[..8];

    let mut population = 0u32;
    for y in 0..H {
        let up = ((y + H - 1) % H) * W;
        let mid = y * W;
        let down = ((y + 1) % H) * W;
        for x in 0..W {
            let l = (x + W - 1) % W;
            let r = (x + 1) % W;
            let n = cells[up + l]
                + cells[up + x]
                + cells[up + r]
                + cells[mid + l]
                + cells[mid + r]
                + cells[down + l]
                + cells[down + x]
                + cells[down + r];
            let alive = cells[mid + x] == 1;
            let live = n == 3 || (alive && n == 2);
            next[mid + x] = u8::from(live);
            population += u32::from(live);
        }
    }
    cells.copy_from_slice(next);

    for (g, c) in gray.iter_mut().zip(cells.iter()) {
        *g = if *c == 1 {
            255
        } else {
            (*g as u16 * 13 / 16) as u8
        };
    }

    if frame.is_multiple_of(90) {
        pentomino(cells, rng);
    }
    // Every 16 frames, record population; reseed if flat for a while.
    if frame.is_multiple_of(16) {
        history.copy_within(1..8, 0);
        history[7] = (population & 0xFF) as u8 ^ (population >> 8) as u8;
        if population < 60 || history.iter().all(|&h| h == history[0]) {
            seed(cells, rng);
        }
    }
}
