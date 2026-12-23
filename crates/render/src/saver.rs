//! Screensaver "Synapse" (B-059, mockups/b059): neurons joined by fibres that bend along a flow
//! field; a firing neuron sends light pulses down its fibres, enough arriving pulses make the next
//! one fire (cascades), about one neuron in five inhibits instead. Neurons drift with the flow,
//! fibres sway, grow and wither, neurons are born and die; activity follows slow "weather" over
//! space and time. A faint flow of short streaks drifts behind.
//!
//! Pure simulation plus drawing on a [`Canvas`] in logical units, shared by luneod (screensaver
//! over the desktop) and luneo-lock (on the lock screen). One [`Synapse`] per output.

use crate::{Canvas, Font, Rgba};
use crate::theme::Theme;

/// What the user tunes (Setup → Idle), each 0..1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    /// How much fires.
    pub activity: f32,
    /// Drift, sway, turnover, sparks.
    pub chaos: f32,
    /// Number of neurons.
    pub density: f32,
}

impl Default for Params {
    fn default() -> Self {
        Params { activity: 0.65, chaos: 0.65, density: 0.5 }
    }
}

/// Colours taken from a theme.
#[derive(Clone, Copy, Debug)]
pub struct Colors {
    pub bg: Rgba,
    pub fibre: Rgba,
    pub pulse: Rgba,
    pub inhib: Rgba,
    pub text: Rgba,
    pub font: &'static str,
}

impl Colors {
    pub fn of(t: &Theme) -> Colors {
        // Translucent surfaces (Glass) would show the desktop: use their colour, darkened, opaque.
        let s = t.surface;
        let bg = if s.3 == 255 { s } else { Rgba((s.0 as f32 * 0.45) as u8, (s.1 as f32 * 0.5) as u8, (s.2 as f32 * 0.7) as u8, 255) };
        Colors { bg, fibre: t.accent, pulse: t.active, inhib: t.warn, text: t.text, font: t.font_ui }
    }
}

// ---------------------------------------------------------------------------------------------
// Randomness and noise

pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Rng {
        Rng(seed | 1)
    }
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// Uniform in [0, 1).
    pub(crate) fn f(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
    pub(crate) fn range(&mut self, a: f32, b: f32) -> f32 {
        a + self.f() * (b - a)
    }
    pub(crate) fn below(&mut self, n: usize) -> usize {
        ((self.f() * n as f32) as usize).min(n.saturating_sub(1))
    }
    fn chance(&mut self, p: f32) -> bool {
        self.f() < p
    }
}

/// 3-D value noise in [0, 1].
struct Noise {
    perm: [u8; 512],
    val: [f32; 256],
}

impl Noise {
    fn new(rng: &mut Rng) -> Noise {
        let mut p: [u8; 256] = std::array::from_fn(|i| i as u8);
        for i in (1..256).rev() {
            let j = rng.below(i + 1);
            p.swap(i, j);
        }
        Noise { perm: std::array::from_fn(|i| p[i & 255]), val: std::array::from_fn(|_| rng.f()) }
    }

    fn at(&self, x: f32, y: f32, z: f32) -> f32 {
        let (xf, yf, zf) = (x.floor(), y.floor(), z.floor());
        let sm = |t: f32| t * t * (3.0 - 2.0 * t);
        let (fx, fy, fz) = (sm(x - xf), sm(y - yf), sm(z - zf));
        let (xi, yi, zi) = (xf as i64 as usize, yf as i64 as usize, zf as i64 as usize);
        let p = &self.perm;
        let h = |i: usize, j: usize, k: usize| {
            self.val[p[p[p[(xi + i) & 255] as usize + ((yi + j) & 255)] as usize + ((zi + k) & 255)] as usize]
        };
        let l = |a: f32, b: f32, t: f32| a + (b - a) * t;
        l(
            l(l(h(0, 0, 0), h(1, 0, 0), fx), l(h(0, 1, 0), h(1, 1, 0), fx), fy),
            l(l(h(0, 0, 1), h(1, 0, 1), fx), l(h(0, 1, 1), h(1, 1, 1), fx), fy),
            fz,
        )
    }

    fn fbm(&self, x: f32, y: f32, z: f32) -> f32 {
        self.at(x, y, z) * 0.6 + self.at(x * 2.1, y * 2.1, z * 1.3) * 0.3 + self.at(x * 4.3, y * 4.3, z * 1.7) * 0.1
    }
}

// ---------------------------------------------------------------------------------------------
// Simulation

/// Spatial frequency of the flow field (per logical pixel).
const FS: f32 = 0.0016;
/// Points per fibre.
const FIBRE_N: usize = 22;
/// Positions kept per ambient streak.
const TRAIL: usize = 10;
const MAX_PULSES: usize = 900;

struct Node {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    v: f32,
    glow: f32,
    refr: f32,
    size: f32,
    life: f32,
    dying: bool,
    inhib: bool,
    age: f32,
    /// Stable id (edges refer to nodes by id; indices shift when nodes die).
    id: u32,
}

struct Edge {
    a: u32,
    b: u32,
    lit: f32,
    w: f32,
    bend: f32,
    seed: f32,
    grow: f32,
    fade: f32,
    dying: bool,
    len: f32,
    pts: [(f32, f32); FIBRE_N + 1],
}

struct Pulse {
    edge: usize,
    fwd: bool,
    s: f32,
    sp: f32,
    inhib: bool,
    size: f32,
}

struct Spark {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    life: f32,
    dur: f32,
    inhib: bool,
}

struct Streak {
    pts: [(f32, f32); TRAIL],
    /// Positions filled so far (a fresh streak grows its tail).
    n: usize,
}

pub struct Synapse {
    w: f32,
    h: f32,
    rng: Rng,
    noise: Noise,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    pulses: Vec<Pulse>,
    sparks: Vec<Spark>,
    amb: Vec<Streak>,
    next_id: u32,
    /// Simulated time (ms).
    t: f32,
    params: Params,
}

impl Synapse {
    /// A network filling `w` × `h` logical pixels.
    pub fn new(w: f32, h: f32, params: Params, seed: u64) -> Synapse {
        let mut rng = Rng(seed | 1);
        let noise = Noise::new(&mut rng);
        let mut s = Synapse {
            w,
            h,
            rng,
            noise,
            nodes: Vec::new(),
            edges: Vec::new(),
            pulses: Vec::new(),
            sparks: Vec::new(),
            amb: Vec::new(),
            next_id: 0,
            t: 0.0,
            params,
        };
        s.populate();
        s
    }

    pub fn size(&self) -> (f32, f32) {
        (self.w, self.h)
    }

    pub fn set_params(&mut self, p: Params) {
        self.params = p;
    }

    fn target(&self) -> usize {
        ((self.w * self.h) / (11000.0 - self.params.density.clamp(0.0, 1.0) * 7500.0)).round().max(12.0) as usize
    }

    fn populate(&mut self) {
        let n = self.target() as f32;
        let cols = (n * self.w / self.h).sqrt().round().max(1.0) as usize;
        let rows = (n / cols as f32).round().max(1.0) as usize;
        for j in 0..rows {
            for i in 0..cols {
                let x = (i as f32 + self.rng.range(0.1, 0.9)) / cols as f32 * self.w;
                let y = (j as f32 + self.rng.range(0.1, 0.9)) / rows as f32 * self.h;
                self.add_node(x, y, false);
            }
        }
        let ids: Vec<u32> = self.nodes.iter().map(|n| n.id).collect();
        for id in ids {
            self.wire(id, false);
        }
        let streaks = ((self.w * self.h) / 4000.0) as usize;
        for _ in 0..streaks {
            let p = (self.rng.f() * self.w, self.rng.f() * self.h);
            self.amb.push(Streak { pts: [p; TRAIL], n: 1 });
        }
    }

    fn add_node(&mut self, x: f32, y: f32, born: bool) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        let r = &mut self.rng;
        self.nodes.push(Node {
            x,
            y,
            vx: 0.0,
            vy: 0.0,
            v: 0.0,
            glow: 0.0,
            refr: r.range(0.0, 2000.0),
            size: r.range(1.4, 3.4),
            life: if born { 0.0 } else { 1.0 },
            dying: false,
            inhib: r.chance(0.18),
            age: 0.0,
            id,
        });
        id
    }

    fn node(&self, id: u32) -> Option<&Node> {
        // ids grow with the vector order: binary search.
        self.nodes.binary_search_by_key(&id, |n| n.id).ok().map(|i| &self.nodes[i])
    }

    fn node_mut(&mut self, id: u32) -> Option<&mut Node> {
        let i = self.nodes.binary_search_by_key(&id, |n| n.id).ok()?;
        Some(&mut self.nodes[i])
    }

    /// Ids of the `k` nearest living neurons to `id`, skipping the `skip` nearest.
    fn nearest(&self, id: u32, k: usize, skip: usize) -> Vec<u32> {
        let Some(a) = self.node(id) else { return Vec::new() };
        let mut v: Vec<(f32, u32)> =
            self.nodes.iter().filter(|b| b.id != id && !b.dying).map(|b| ((b.x - a.x).powi(2) + (b.y - a.y).powi(2), b.id)).collect();
        v.sort_by(|p, q| p.0.total_cmp(&q.0));
        v.into_iter().skip(skip).take(k).map(|p| p.1).collect()
    }

    fn link(&mut self, a: u32, b: u32, grow: bool) {
        if a == b || self.edges.iter().any(|e| (e.a == a && e.b == b) || (e.a == b && e.b == a)) {
            return;
        }
        let r = &mut self.rng;
        let bend = r.range(0.4, 1.1) * if r.chance(0.5) { -1.0 } else { 1.0 };
        self.edges.push(Edge {
            a,
            b,
            lit: 0.0,
            w: r.range(0.5, 1.4),
            bend,
            seed: r.f() * 100.0,
            grow: if grow { 0.0 } else { 1.0 },
            fade: 1.0,
            dying: false,
            len: 200.0,
            pts: [(0.0, 0.0); FIBRE_N + 1],
        });
    }

    fn wire(&mut self, id: u32, grow: bool) {
        let k = 2 + self.rng.below(3);
        for b in self.nearest(id, k, 0) {
            self.link(id, b, grow);
        }
        if self.rng.chance(0.15) {
            let far = self.nearest(id, 10, 6);
            if !far.is_empty() {
                let b = far[self.rng.below(far.len())];
                self.link(id, b, grow);
            }
        }
    }

    fn fire(&mut self, id: u32, strength: f32) {
        let (chaos, act) = (self.params.chaos, self.params.activity);
        let refr = self.rng.range(900.0, 2600.0) * (1.2 - chaos * 0.5);
        let Some(nd) = self.node_mut(id) else { return };
        if nd.dying {
            return;
        }
        nd.glow = (nd.glow + strength).min(1.3);
        nd.v = 0.0;
        nd.refr = refr;
        let (x, y, inhib) = (nd.x, nd.y, nd.inhib);
        let p = 0.45 + act * 0.45;
        for i in 0..self.edges.len() {
            let e = &self.edges[i];
            if (e.a != id && e.b != id) || e.grow < 1.0 || e.dying {
                continue;
            }
            if self.rng.chance(p) {
                let sp = self.rng.range(0.06, 0.22) * (0.7 + chaos * 0.8) / self.edges[i].len.max(1.0);
                let size = self.rng.range(0.8, 1.3);
                self.pulses.push(Pulse { edge: i, fwd: self.edges[i].a == id, s: 0.0, sp, inhib, size });
            }
        }
        // a burst throws a few sparks off the soma
        if self.rng.chance(0.25 + chaos * 0.5) {
            let n = (2.0 + self.rng.f() * 5.0 * chaos) as usize;
            for _ in 0..n {
                let a = self.rng.f() * std::f32::consts::TAU;
                let v = self.rng.range(0.02, 0.09);
                let dur = self.rng.range(500.0, 1100.0);
                self.sparks.push(Spark { x, y, vx: a.cos() * v, vy: a.sin() * v, life: 1.0, dur, inhib });
            }
        }
    }

    /// Bends a fibre along the flow field (swaying over time).
    fn shape(&mut self, i: usize, tt: f32) {
        let (Some(a), Some(b)) = (self.node(self.edges[i].a), self.node(self.edges[i].b)) else { return };
        let (ax, ay, bx, by) = (a.x, a.y, b.x, b.y);
        let (dx, dy) = (bx - ax, by - ay);
        let len = (dx * dx + dy * dy).sqrt().max(1.0);
        let (nx, ny) = (-dy / len, dx / len);
        let sway = 0.15 + self.params.chaos * 0.9;
        let e = &self.edges[i];
        let (seed, bend) = (e.seed, e.bend);
        let mut pts = [(0.0, 0.0); FIBRE_N + 1];
        for (q, p) in pts.iter_mut().enumerate() {
            let t = q as f32 / FIBRE_N as f32;
            let (x, y) = (ax + dx * t, ay + dy * t);
            let off = ((self.noise.fbm(x * FS + seed, y * FS, tt * sway * 3.0) - 0.5) * 1.4 + bend * 0.25)
                * len
                * 0.8
                * (std::f32::consts::PI * t).sin();
            *p = (x + nx * off, y + ny * off);
        }
        let e = &mut self.edges[i];
        e.len = len;
        e.pts = pts;
    }

    /// Advances the network by `dt` milliseconds.
    pub fn step(&mut self, dt: f32) {
        let dt = dt.clamp(0.0, 100.0);
        let (act, chaos) = (self.params.activity, self.params.chaos);
        self.t += dt;
        let tt = self.t * 0.00003;
        // weather: global mood (slow swell between calm and storm) times a regional field
        let mood = self.noise.at(self.t * 0.00009, 3.3, 7.7).powi(2) * 2.4 + 0.45;
        let (w, h) = (self.w, self.h);
        let mut to_fire = Vec::new();
        for i in 0..self.nodes.len() {
            let ang = self.noise.fbm(self.nodes[i].x * FS, self.nodes[i].y * FS, tt) * std::f32::consts::PI * 4.0;
            let region = self.noise.at(self.nodes[i].x * FS * 0.6, self.nodes[i].y * FS * 0.6, self.t * 0.00008);
            let roll = self.rng.f();
            let strength = self.rng.range(0.6, 1.1);
            let nd = &mut self.nodes[i];
            let sp = 0.004 * chaos;
            nd.vx = nd.vx * 0.98 + ang.cos() * sp * 0.02 * dt;
            nd.vy = nd.vy * 0.98 + ang.sin() * sp * 0.02 * dt;
            nd.x += nd.vx;
            nd.y += nd.vy;
            nd.age += dt;
            if nd.x < -40.0 || nd.x > w + 40.0 || nd.y < -40.0 || nd.y > h + 40.0 {
                nd.dying = true;
            }
            nd.glow *= 0.9972f32.powf(dt);
            nd.v *= 0.9992f32.powf(dt);
            nd.refr = (nd.refr - dt).max(0.0);
            if nd.dying {
                nd.life -= dt / 2500.0;
            } else if nd.life < 1.0 {
                nd.life = (nd.life + dt / 1800.0).min(1.0);
            }
            let rate = 0.000025 * (0.3 + act * 3.0) * mood * (0.3 + region * 1.7);
            if nd.refr == 0.0 && nd.life > 0.6 && roll < dt * rate {
                to_fire.push((nd.id, strength));
            }
        }
        for (id, s) in to_fire {
            self.fire(id, s);
        }
        // births and deaths keep the count near the target; more turnover with chaos
        let target = self.target() as f32;
        let live = self.nodes.iter().filter(|n| !n.dying).count() as f32;
        let turnover = dt * 0.00004 * (0.1 + chaos * 2.0);
        if (self.rng.chance(turnover) && live > target * 0.85) || live > target * 1.1 {
            let old: Vec<usize> = (0..self.nodes.len()).filter(|&i| !self.nodes[i].dying && self.nodes[i].age > 8000.0).collect();
            if !old.is_empty() {
                let i = old[self.rng.below(old.len())];
                self.nodes[i].dying = true;
            }
        }
        if self.rng.chance(turnover * 1.2) || live < target * 0.9 {
            let (x, y) = (self.rng.range(0.03, 0.97) * w, self.rng.range(0.03, 0.97) * h);
            let id = self.add_node(x, y, true);
            self.wire(id, true);
        }
        // plasticity: fibres wither and grow
        let plast = dt * 0.0002 * (0.1 + chaos * 2.0);
        if self.rng.chance(plast) && !self.edges.is_empty() {
            let i = self.rng.below(self.edges.len());
            if self.edges[i].grow >= 1.0 {
                self.edges[i].dying = true;
            }
        }
        if self.rng.chance(plast) && !self.nodes.is_empty() {
            let i = self.rng.below(self.nodes.len());
            if !self.nodes[i].dying {
                let id = self.nodes[i].id;
                let c = self.nearest(id, 5, 0);
                if !c.is_empty() {
                    let b = c[self.rng.below(c.len())];
                    self.link(id, b, true);
                }
            }
        }
        for i in 0..self.edges.len() {
            let gone = |s: &Synapse, id: u32| s.node(id).is_none_or(|n| n.dying);
            if gone(self, self.edges[i].a) || gone(self, self.edges[i].b) {
                self.edges[i].dying = true;
            }
            let e = &mut self.edges[i];
            if e.grow < 1.0 {
                e.grow = (e.grow + dt / 2200.0).min(1.0);
            }
            if e.dying {
                e.fade -= dt / 1500.0;
            }
            e.lit *= 0.9968f32.powf(dt);
        }
        // pulses travel; arriving ones excite or inhibit
        let mut arrivals = Vec::new();
        for p in &mut self.pulses {
            let e = &mut self.edges[p.edge];
            if e.fade <= 0.0 {
                p.s = f32::NAN;
                continue;
            }
            p.s += p.sp * dt;
            e.lit = e.lit.max(if p.inhib { 0.4 } else { 0.7 });
            if p.s >= 1.0 {
                arrivals.push((if p.fwd { e.b } else { e.a }, p.inhib));
                p.s = f32::NAN;
            }
        }
        self.pulses.retain(|p| !p.s.is_nan());
        for (id, inhib) in arrivals {
            let gain = self.rng.range(0.4, 0.9) * (0.6 + act * 0.6);
            let Some(nd) = self.node_mut(id) else { continue };
            if inhib {
                nd.v = (nd.v - 0.6).max(-0.8);
                nd.glow = nd.glow.max(0.12);
            } else {
                nd.v += gain;
                nd.glow = nd.glow.max(0.22);
                if nd.refr == 0.0 && nd.v >= 1.0 {
                    self.fire(id, 1.0);
                }
            }
        }
        if self.pulses.len() > MAX_PULSES {
            let cut = self.pulses.len() - MAX_PULSES;
            self.pulses.drain(..cut);
        }
        // drop dead neurons, then dead fibres and those that lost a neuron (pulses hold edge
        // indices: remap them)
        self.nodes.retain(|n| n.life > 0.0);
        for i in 0..self.edges.len() {
            if self.node(self.edges[i].a).is_none() || self.node(self.edges[i].b).is_none() {
                self.edges[i].fade = 0.0;
            }
        }
        if self.edges.iter().any(|e| e.fade <= 0.0) {
            let mut map = vec![usize::MAX; self.edges.len()];
            let mut k = 0;
            for (i, e) in self.edges.iter().enumerate() {
                if e.fade > 0.0 {
                    map[i] = k;
                    k += 1;
                }
            }
            self.edges.retain(|e| e.fade > 0.0);
            self.pulses.retain_mut(|p| {
                p.edge = map[p.edge];
                p.edge != usize::MAX
            });
        }
        for s in &mut self.sparks {
            s.x += s.vx * dt;
            s.y += s.vy * dt;
            s.vx *= 0.985;
            s.vy *= 0.985;
            s.life -= dt / s.dur;
        }
        self.sparks.retain(|s| s.life > 0.0);
        // fibre shapes for this frame
        for i in 0..self.edges.len() {
            self.shape(i, tt);
        }
        // ambient streaks follow the flow
        for i in 0..self.amb.len() {
            let (x, y) = self.amb[i].pts[0];
            let a = self.noise.fbm(x * FS, y * FS, tt) * std::f32::consts::PI * 4.0;
            let step = 1.4 * dt / 33.0;
            let (nx, ny) = (x + a.cos() * step, y + a.sin() * step);
            let respawn = nx < 0.0 || nx > w || ny < 0.0 || ny > h || self.rng.chance(0.003 * dt / 33.0);
            let st = &mut self.amb[i];
            if respawn {
                let p = (self.rng.f() * w, self.rng.f() * h);
                *st = Streak { pts: [p; TRAIL], n: 1 };
            } else {
                st.pts.copy_within(0..TRAIL - 1, 1);
                st.pts[0] = (nx, ny);
                st.n = (st.n + 1).min(TRAIL);
            }
        }
    }

    fn at(&self, e: &Edge, s: f32, fwd: bool) -> (f32, f32) {
        let u = (if fwd { s } else { 1.0 - s }).clamp(0.0, 1.0) * FIBRE_N as f32;
        let i = (u as usize).min(FIBRE_N - 1);
        let f = u - i as f32;
        let (p, q) = (e.pts[i], e.pts[i + 1]);
        (p.0 + (q.0 - p.0) * f, p.1 + (q.1 - p.1) * f)
    }

    /// Paints the frame (the background included) at the canvas origin.
    pub fn draw(&self, c: &mut Canvas, col: &Colors) {
        let a = |rgba: Rgba, alpha: f32| rgba.with_alpha(alpha.clamp(0.0, 1.0));
        c.rect(0.0, 0.0, self.w, self.h, col.bg);
        // ambient streaks
        for st in &self.amb {
            for k in 1..st.n {
                let fade = 1.0 - k as f32 / TRAIL as f32;
                let (p, q) = (st.pts[k - 1], st.pts[k]);
                c.line(p.0, p.1, q.0, q.1, 1.0, a(col.fibre, 0.10 * fade));
            }
        }
        // fibres (a growing one extends from its first neuron, with a bright tip)
        for e in &self.edges {
            let (Some(na), Some(nb)) = (self.node(e.a), self.node(e.b)) else { continue };
            let vis = na.life.min(nb.life) * e.fade.max(0.0);
            if vis <= 0.01 {
                continue;
            }
            let n = ((FIBRE_N as f32 * e.grow).round() as usize).max(1);
            let colr = a(col.fibre, (0.16 + e.lit * 0.5) * vis);
            let wdt = (0.55 + e.lit * 1.0) * e.w;
            for i in 1..=n {
                let (p, q) = (e.pts[i - 1], e.pts[i]);
                c.line(p.0, p.1, q.0, q.1, wdt, colr);
            }
            if e.grow < 1.0 {
                let p = e.pts[n];
                dot(c, p.0, p.1, 1.4, a(col.pulse, 0.6 * vis));
            }
        }
        // pulses: glow, tail, head
        for p in &self.pulses {
            let e = &self.edges[p.edge];
            let (head, tail) = if p.inhib { (col.inhib, col.inhib) } else { (col.pulse, col.fibre) };
            let gap = 8.8 / e.len.max(1.0);
            for k in (1..=9).rev() {
                let (x, y) = self.at(e, p.s - k as f32 * gap, p.fwd);
                let f = 1.0 - k as f32 / 9.0;
                dot(c, x, y, (1.3 * f + 0.3) * p.size, a(tail, f * 0.45));
            }
            let (hx, hy) = self.at(e, p.s, p.fwd);
            glow(c, hx, hy, 12.0 * p.size, a(head, 0.32));
            dot(c, hx, hy, 2.0 * p.size, a(head, 0.95));
        }
        for s in &self.sparks {
            dot(c, s.x, s.y, 1.1, a(if s.inhib { col.inhib } else { col.pulse }, s.life * 0.7));
        }
        // somas: halo while firing, then the dot
        for nd in &self.nodes {
            let hue = if nd.inhib { col.inhib } else { col.pulse };
            if nd.glow > 0.02 {
                glow(c, nd.x, nd.y, (10.0 + 30.0 * nd.glow) * 0.8, a(hue, 0.45 * nd.glow * nd.life));
                glow(c, nd.x, nd.y, 10.0 + 30.0 * nd.glow, a(col.fibre, 0.18 * nd.glow * nd.life));
            }
            let base = if nd.inhib { col.inhib } else if nd.glow > 0.3 { col.pulse } else { col.fibre };
            let alpha = if nd.inhib { 0.3 + 0.5 * nd.glow } else { 0.35 + 0.6 * nd.glow } * nd.life;
            dot(c, nd.x, nd.y, nd.size * (0.4 + 0.6 * nd.life) * (1.0 + nd.glow * 0.6), a(base, alpha));
        }
    }
}

/// Filled circle of radius `r`.
fn dot(c: &mut Canvas, x: f32, y: f32, r: f32, col: Rgba) {
    if col.3 == 0 {
        return;
    }
    c.rrect(x - r, y - r, 2.0 * r, 2.0 * r, r, col);
}

/// Soft radial glow of radius `r` (a fully blurred circle).
fn glow(c: &mut Canvas, x: f32, y: f32, r: f32, col: Rgba) {
    if col.3 == 0 {
        return;
    }
    let core = r * 0.15;
    c.shadow(x - core, y - core, 2.0 * core, 2.0 * core, core, r * 0.85, col);
}

/// The screensaver a theme shows.
pub enum Saver {
    Synapse(Box<Synapse>),
    Wopr(Box<crate::wopr::Wopr>),
}

impl Saver {
    pub fn new(t: &Theme, w: f32, h: f32, p: Params, seed: u64) -> Saver {
        match t.name {
            crate::theme::ThemeName::Wopr => Saver::Wopr(Box::new(crate::wopr::Wopr::new(w, h, p, seed))),
            _ => Saver::Synapse(Box::new(Synapse::new(w, h, p, seed))),
        }
    }

    pub fn size(&self) -> (f32, f32) {
        match self {
            Saver::Synapse(s) => s.size(),
            Saver::Wopr(s) => s.size(),
        }
    }

    pub fn set_params(&mut self, p: Params) {
        match self {
            Saver::Synapse(s) => s.set_params(p),
            Saver::Wopr(s) => s.set_params(p),
        }
    }

    pub fn step(&mut self, dt: f32) {
        match self {
            Saver::Synapse(s) => s.step(dt),
            Saver::Wopr(s) => s.step(dt),
        }
    }

    pub fn draw(&self, c: &mut Canvas, col: &Colors) {
        match self {
            // Neurons are round in every theme.
            Saver::Synapse(s) => {
                let was = c.square(false);
                s.draw(c, col);
                c.square(was);
            }
            Saver::Wopr(s) => s.draw(c, col),
        }
    }
}

/// The clock in the bottom-left corner (time and date given by the caller).
pub fn clock(c: &mut Canvas, w: f32, h: f32, time: &str, date: &str, col: &Colors) {
    let big = Font { family: col.font, size: (h * 0.09).clamp(40.0, 140.0), weight: 200 };
    let small = Font { family: col.font, size: (h * 0.02).clamp(11.0, 24.0), weight: 400 };
    let x = w * 0.06;
    let date_cy = h * 0.92 - small.size * 0.65;
    let time_cy = date_cy - small.size * 0.9 - big.size * 0.55;
    let shade = Rgba(0, 0, 0, 90);
    c.shadow(x - 20.0, time_cy - big.size * 0.6, big.size * 3.2, big.size * 1.6, 24.0, 40.0, shade);
    c.text(x, time_cy, time, big, col.text);
    c.text(x, date_cy, date, small, col.text.with_alpha(0.6));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_and_stays_bounded() {
        let mut s = Synapse::new(1280.0, 800.0, Params::default(), 42);
        let start = s.nodes.len();
        assert!(start > 50);
        for _ in 0..3000 {
            s.step(33.0);
        }
        // the count stays near the target and nothing piles up
        let live = s.nodes.iter().filter(|n| !n.dying).count();
        assert!(live as f32 > s.target() as f32 * 0.7 && (live as f32) < s.target() as f32 * 1.3, "{live} vs {}", s.target());
        assert!(s.pulses.len() <= MAX_PULSES);
        assert!(s.edges.iter().all(|e| s.node(e.a).is_some() && s.node(e.b).is_some()));
        assert!(s.pulses.iter().all(|p| p.edge < s.edges.len()));
    }

    #[test]
    fn something_fires() {
        let mut s = Synapse::new(1280.0, 800.0, Params::default(), 7);
        let mut seen = 0;
        for _ in 0..600 {
            s.step(33.0);
            seen += s.pulses.len();
        }
        assert!(seen > 0);
    }
}
