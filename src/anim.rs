//! Пружинная анимация: даёт «живое» движение как в macOS.

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub vel: f32,
    pub target: f32,
    stiffness: f32,
    damping: f32,
}

impl Spring {
    /// `stiffness` — жёсткость (скорость), `zeta` — затухание (1.0 без отскока, <1 с отскоком).
    pub fn new(value: f32, stiffness: f32, zeta: f32) -> Self {
        Self {
            value,
            vel: 0.0,
            target: value,
            stiffness,
            damping: 2.0 * stiffness.sqrt() * zeta,
        }
    }

    pub fn set(&mut self, target: f32) {
        self.target = target;
    }

    pub fn kick(&mut self, velocity: f32) {
        self.vel += velocity;
    }

    pub fn step(&mut self, dt: f32) {
        let mut left = dt.min(0.1);
        while left > 0.0 {
            let h = left.min(1.0 / 240.0);
            let a = -self.stiffness * (self.value - self.target) - self.damping * self.vel;
            self.vel += a * h;
            self.value += self.vel * h;
            left -= h;
        }
        if self.settled() {
            self.value = self.target;
            self.vel = 0.0;
        }
    }

    pub fn settled(&self) -> bool {
        (self.value - self.target).abs() < 0.002 && self.vel.abs() < 0.02
    }
}
