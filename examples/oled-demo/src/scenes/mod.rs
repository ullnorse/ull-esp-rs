//! The scenes. Each one draws 8-bit gray; `render` dithers it.
//!
//! Lookup tables and per-scene buffers live in one shared scratch arena and
//! are rebuilt when a scene starts, so the whole demo fits in DRAM.

mod fire;
mod life;
pub mod logo;
mod metaballs;
mod torus;
mod tunnel;
mod warp;

use crate::gfx::{Gray, Rng};

pub const SCRATCH: usize = 40 * 1024;

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Scene {
    Logo,
    Tunnel,
    Torus,
    Metaballs,
    Fire,
    Life,
    Warp,
}

impl Scene {
    pub fn name(self) -> &'static str {
        match self {
            Scene::Logo => "logo",
            Scene::Tunnel => "tunnel",
            Scene::Torus => "gouraud torus, z-buffer",
            Scene::Metaballs => "metaballs",
            Scene::Fire => "fire",
            Scene::Life => "game of life, 1 gen/frame",
            Scene::Warp => "warp",
        }
    }
}

pub struct Scenes {
    scratch: [u8; SCRATCH],
    stars: [warp::Star; warp::STARS],
    particles: [logo::Particle; logo::MAX],
    particle_count: usize,
    rng: Rng,
    last_t: f32,
}

impl Scenes {
    pub const fn new() -> Self {
        Self {
            scratch: [0; SCRATCH],
            stars: [warp::Star::ZERO; warp::STARS],
            particles: [logo::Particle::ZERO; logo::MAX],
            particle_count: 0,
            rng: Rng(0x1234_5678),
            last_t: -1.0,
        }
    }

    pub fn setup(&mut self, seed: u32) {
        self.rng = Rng(seed | 1);
    }

    pub fn enter(&mut self, scene: Scene, gray: &mut Gray) {
        // Warp picks up the logo's exploding trails instead of a black frame.
        if scene != Scene::Warp {
            gray.fill(0);
        }
        self.last_t = -1.0;
        match scene {
            Scene::Torus => {}
            Scene::Logo => {
                self.particle_count =
                    logo::enter(&mut self.scratch, &mut self.particles, &mut self.rng);
            }
            Scene::Metaballs => metaballs::enter(&mut self.scratch),
            Scene::Tunnel => tunnel::enter(&mut self.scratch),
            Scene::Fire => fire::enter(&mut self.scratch),
            Scene::Life => life::enter(&mut self.scratch, &mut self.rng),
            Scene::Warp => warp::enter(&mut self.stars, &mut self.rng),
        }
    }

    pub fn draw(&mut self, scene: Scene, gray: &mut Gray, t: f32, frame: u32) {
        let dt = if self.last_t < 0.0 { 0.0 } else { (t - self.last_t).clamp(0.0, 0.1) };
        self.last_t = t;
        match scene {
            Scene::Logo => logo::draw(&self.particles[..self.particle_count], gray, t),
            Scene::Tunnel => tunnel::draw(&self.scratch, gray, t),
            Scene::Torus => torus::draw(&mut self.scratch, gray, t),
            Scene::Metaballs => metaballs::draw(&self.scratch, gray, t),
            Scene::Fire => fire::draw(&mut self.scratch, &mut self.rng, gray, t, logo::TEXT),
            Scene::Life => life::draw(&mut self.scratch, &mut self.rng, gray, frame),
            Scene::Warp => warp::draw(&mut self.stars, &mut self.rng, gray, t, dt),
        }
    }
}
