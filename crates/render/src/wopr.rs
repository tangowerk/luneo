//! The Wopr theme's pictures: the chart of the world on the empty desktop, and its screensaver. That one plays
//! against itself, as a war room's computer would: noughts and crosses, faster and faster, every game a draw; then
//! the same with missiles over the chart, one scenario after the other, until it has seen enough and says so.

use crate::land::LAND;
use crate::saver::{Colors, Params, Rng};
use crate::{Canvas, Font, Rgba};

// ---- the chart ----

/// What of the globe the chart shows (degrees).
const TOP: f32 = 84.0;
const BOTTOM: f32 = -58.0;

/// The chart's place: as large as fits into the box, in its middle.
#[derive(Clone, Copy)]
struct Chart {
    x: f32,
    y: f32,
    /// Logical px per degree.
    k: f32,
}

impl Chart {
    fn fit(x: f32, y: f32, w: f32, h: f32) -> Chart {
        let k = (w / 360.0).min(h / (TOP - BOTTOM));
        Chart { x: x + (w - 360.0 * k) / 2.0, y: y + (h - (TOP - BOTTOM) * k) / 2.0, k }
    }

    fn at(&self, lon: f32, lat: f32) -> (f32, f32) {
        (self.x + (lon + 180.0) * self.k, self.y + (TOP - lat) * self.k)
    }

    fn draw(&self, c: &mut Canvas, coast: Rgba, grid: Rgba) {
        let (l, t) = self.at(-180.0, TOP);
        let (r, b) = self.at(180.0, BOTTOM);
        for lon in (-180..=180).step_by(30) {
            let x = self.at(lon as f32, 0.0).0;
            c.rect(x, t, 1.0, b - t, grid);
        }
        for lat in (-30..=60).step_by(30) {
            let y = self.at(0.0, lat as f32).1;
            c.rect(l, y, r - l, 1.0, grid);
        }
        let w = (self.k * 0.35).clamp(0.8, 1.6);
        for land in LAND {
            let p = |i: usize| self.at(land[i].0 as f32 / 10.0, land[i].1 as f32 / 10.0);
            for i in 0..land.len() - 1 {
                let (a, b) = (p(i), p(i + 1));
                c.line(a.0, a.1, b.0, b.1, w, coast);
            }
        }
    }
}

/// The chart alone, for the desktop where no app is: it stands still.
pub fn chart(c: &mut Canvas, x: f32, y: f32, w: f32, h: f32, coast: Rgba, grid: Rgba) {
    Chart::fit(x, y, w, h).draw(c, coast, grid);
}

// ---- noughts and crosses ----

/// 0: empty, 1 and 2: the players.
type Board = [u8; 9];

const LINES: [[usize; 3]; 8] = [[0, 1, 2], [3, 4, 5], [6, 7, 8], [0, 3, 6], [1, 4, 7], [2, 5, 8], [0, 4, 8], [2, 4, 6]];

fn won(b: &Board, p: u8) -> bool {
    LINES.iter().any(|l| l.iter().all(|&i| b[i] == p))
}

/// What the position is worth to `p`, who moves: 1 won, 0 a draw, -1 lost.
fn worth(b: &mut Board, p: u8) -> i8 {
    if won(b, 3 - p) {
        return -1;
    }
    let mut best = None;
    for i in 0..9 {
        if b[i] == 0 {
            b[i] = p;
            let v = -worth(b, 3 - p);
            b[i] = 0;
            best = best.max(Some(v));
            if v == 1 {
                break;
            }
        }
    }
    best.unwrap_or(0)
}

/// One of the best moves.
fn play(b: &mut Board, p: u8, rng: &mut Rng) {
    let mut good: Vec<usize> = Vec::new();
    let mut top = -2;
    // The first two moves can be anything: no first move loses, and the search is short then.
    if b.iter().all(|&v| v == 0) {
        b[rng.below(9)] = p;
        return;
    }
    for i in 0..9 {
        if b[i] == 0 {
            b[i] = p;
            let v = -worth(b, 3 - p);
            b[i] = 0;
            if v > top {
                top = v;
                good.clear();
            }
            if v == top {
                good.push(i);
            }
        }
    }
    if !good.is_empty() {
        b[good[rng.below(good.len())]] = p;
    }
}

fn ring(c: &mut Canvas, x: f32, y: f32, r: f32, w: f32, col: Rgba) {
    // An arc goes half way round at most.
    use std::f32::consts::PI;
    c.arc(x, y, r, w, 0.0, PI, col);
    c.arc(x, y, r, w, PI, 2.0 * PI, col);
}

// ---- the show ----

struct Missile {
    from: (f32, f32),
    to: (f32, f32),
    /// ms: when it starts, how long it flies.
    start: f32,
    flight: f32,
    second: bool,
}

const PLACES: &[&str] = &[
    "NORTHERN", "SOUTHERN", "POLAR", "PACIFIC", "ATLANTIC", "ARCTIC", "DESERT", "ISLAND", "COASTAL", "ORBITAL", "SUBMARINE", "TROPICAL",
    "MIDNIGHT", "WINTER", "HARVEST", "LUNAR",
];
const EVENTS: &[&str] = &[
    "FEINT", "ESCALATION", "BLOCKADE", "MISREADING", "FALSE ALARM", "ULTIMATUM", "PROVOCATION", "THAW", "GAMBIT", "RETALIATION", "STANDOFF",
    "FIRST MOVE", "LAST MOVE", "SURPRISE", "MANOEUVRE", "COFFEE BREAK",
];

/// How many games and scenarios one round has.
const GAMES: usize = 26;
const SCENARIOS: usize = 34;

enum Act {
    Hello,
    Games,
    War,
    End,
}

pub struct Wopr {
    w: f32,
    h: f32,
    p: Params,
    rng: Rng,
    act: Act,
    /// ms since the act began.
    t: f32,
    /// ms since the present game or scenario began.
    tg: f32,
    n: usize,
    board: Board,
    moves: usize,
    missiles: Vec<Missile>,
    name: String,
    past: Vec<String>,
}

impl Wopr {
    pub fn new(w: f32, h: f32, p: Params, seed: u64) -> Wopr {
        let rng = Rng::new(seed);
        Wopr { w, h, p, rng, act: Act::Hello, t: 0.0, tg: 0.0, n: 0, board: [0; 9], moves: 0, missiles: Vec::new(), name: String::new(), past: Vec::new() }
    }

    pub fn size(&self) -> (f32, f32) {
        (self.w, self.h)
    }

    pub fn set_params(&mut self, p: Params) {
        self.p = p;
    }

    fn turn(&mut self, a: Act) {
        self.act = a;
        (self.t, self.tg, self.n, self.moves, self.board) = (0.0, 0.0, 0, 0, [0; 9]);
        self.missiles.clear();
        self.past.clear();
    }

    /// How long game or scenario `n` takes: the first ones leisurely, the last ones a flicker.
    fn span(n: usize, first: f32, last: f32, of: usize) -> f32 {
        let k = (n as f32 / of as f32).min(1.0);
        first * (last / first).powf(k.powf(0.7))
    }

    pub fn step(&mut self, dt: f32) {
        // More activity, a faster machine; a frame that came late doesn't skip half a game.
        let dt = dt.min(200.0);
        let dt = dt * if matches!(self.act, Act::Hello | Act::End) { 1.0 } else { 0.6 + self.p.activity * 0.65 };
        self.t += dt;
        self.tg += dt;
        match self.act {
            Act::Hello => {
                if self.t > 9_500.0 {
                    self.turn(Act::Games);
                }
            }
            Act::Games => {
                let span = Self::span(self.n, 5_200.0, 130.0, GAMES);
                // Nine moves and a look at the result.
                while self.moves < 9 && self.tg > span * (self.moves + 1) as f32 / 12.0 {
                    let p = 1 + (self.moves % 2) as u8;
                    play(&mut self.board, p, &mut self.rng);
                    self.moves += 1;
                }
                if self.tg > span {
                    if self.n + 1 >= GAMES {
                        self.turn(Act::War);
                        self.launch();
                        return;
                    }
                    (self.tg, self.moves, self.board) = (0.0, 0, [0; 9]);
                    self.n += 1;
                }
            }
            Act::War => {
                if self.tg > Self::span(self.n, 11_000.0, 260.0, SCENARIOS) {
                    let line = format!("{:<26}NO WINNER", self.name);
                    self.past.push(line);
                    if self.past.len() > 64 {
                        self.past.remove(0);
                    }
                    if self.n + 1 >= SCENARIOS {
                        self.turn(Act::End);
                        return;
                    }
                    self.n += 1;
                    self.tg = 0.0;
                    self.launch();
                }
            }
            Act::End => {
                if self.t > 17_000.0 {
                    self.turn(Act::Hello);
                }
            }
        }
    }

    /// A new scenario: its name and who fires where. The places are anywhere on land, on purpose nobody's.
    fn launch(&mut self) {
        let r = &mut self.rng;
        self.name = format!("{} {}", PLACES[r.below(PLACES.len())], EVENTS[r.below(EVENTS.len())]);
        let span = Self::span(self.n, 11_000.0, 260.0, SCENARIOS);
        let count = 6 + (self.p.density * 26.0) as usize + self.n / 2;
        let spread = 6.0 + self.p.chaos * 16.0;
        let spot = |r: &mut Rng| {
            // The large coasts, not every rock.
            let l = LAND[r.below(LAND.len().min(6))];
            // Not the far north, where most of the points are.
            let q = (0..12).map(|_| l[r.below(l.len())]).find(|q| q.1 < 620).unwrap_or(l[0]);
            (q.0 as f32 / 10.0, q.1 as f32 / 10.0)
        };
        let homes = [spot(r), spot(r)];
        self.missiles = (0..count)
            .map(|i| {
                let second = i % 2 == 1;
                let h = homes[second as usize];
                let from = (h.0 + r.range(-spread, spread), (h.1 + r.range(-spread, spread) * 0.6).clamp(-50.0, 78.0));
                // The other side answers a little later.
                let start = span * (r.range(0.02, 0.3) + if second { 0.12 } else { 0.0 });
                Missile { from, to: spot(r), start, flight: span * r.range(0.25, 0.42), second }
            })
            .collect();
    }

    pub fn draw(&self, c: &mut Canvas, col: &Colors) {
        let (w, h) = (self.w, self.h);
        c.rect(0.0, 0.0, w, h, col.bg);
        match self.act {
            Act::Hello => self.hello(c, col),
            Act::Games => self.games(c, col),
            Act::War => self.war(c, col),
            Act::End => self.end(c, col),
        }
        // The lines of the tube.
        let dark = Rgba(0, 0, 0, 70);
        let mut y = 0.0;
        while y < h {
            c.rect(0.0, y, w, 1.0, dark);
            y += 3.0;
        }
    }

    fn font(&self, k: f32) -> Font {
        Font { family: crate::theme::TERMINAL_FONT, size: (self.h * k).clamp(12.0, 60.0), weight: 400 }
    }

    /// Lines that are typed one after the other: (when it starts in ms, text). The cursor blinks after the last.
    fn typed(&self, c: &mut Canvas, col: &Colors, lines: &[(f32, &str)]) {
        let f = self.font(0.036);
        let (x, y0, lh) = (self.w * 0.12, self.h * 0.26, f.size * 1.7);
        let mut cursor = (x, y0);
        for (i, (at, s)) in lines.iter().enumerate() {
            if self.t < *at {
                break;
            }
            let n = ((self.t - at) / 45.0) as usize;
            let shown: String = s.chars().take(n).collect();
            let y = y0 + i as f32 * lh;
            let wide = if shown.is_empty() { 0.0 } else { c.text(x, y, &shown, f, col.text) };
            cursor = (x + wide, y);
        }
        if (self.t / 530.0) as u32 % 2 == 0 {
            c.rect(cursor.0 + f.size * 0.12, cursor.1 - f.size * 0.45, f.size * 0.5, f.size * 0.9, col.fibre);
        }
    }

    fn hello(&self, c: &mut Canvas, col: &Colors) {
        self.typed(c, col, &[
            (600.0, "LOGON ACCEPTED"),
            (1_900.0, "GOOD EVENING. NOBODY IS AT THE KEYBOARD."),
            (4_300.0, "SHALL WE PLAY A GAME?"),
            (6_000.0, ""),
            (6_300.0, "GAME: NOUGHTS AND CROSSES"),
            (7_800.0, "NUMBER OF PLAYERS: 0"),
        ]);
    }

    fn games(&self, c: &mut Canvas, col: &Colors) {
        let side = self.h.min(self.w) * 0.5;
        let (x, y) = ((self.w - side) / 2.0, (self.h - side) / 2.0);
        let (cell, bw) = (side / 3.0, (side * 0.008).max(1.5));
        for i in 1..3 {
            let d = i as f32 * cell;
            c.rect(x + d - bw / 2.0, y, bw, side, col.fibre.with_alpha(0.7));
            c.rect(x, y + d - bw / 2.0, side, bw, col.fibre.with_alpha(0.7));
        }
        let r = cell * 0.3;
        for (i, v) in self.board.iter().enumerate() {
            let (cx, cy) = (x + ((i % 3) as f32 + 0.5) * cell, y + ((i / 3) as f32 + 0.5) * cell);
            match v {
                1 => {
                    c.line(cx - r, cy - r, cx + r, cy + r, bw * 1.5, col.text);
                    c.line(cx + r, cy - r, cx - r, cy + r, bw * 1.5, col.text);
                }
                2 => ring(c, cx, cy, r, bw * 1.5, col.pulse),
                _ => {}
            }
        }
        let f = self.font(0.026);
        let cy = y - f.size * 1.6;
        c.text(x, cy, &format!("GAME {:04}", self.n + 1), f, col.text);
        if self.moves == 9 {
            let s = "DRAW";
            let sw = c.measure(s, f);
            c.text(x + side - sw, cy, s, f, col.inhib);
        }
        let s = "PLAYERS: 0";
        c.text(x, y + side + f.size * 1.6, s, f, col.text.with_alpha(0.6));
        let s = format!("DRAWS: {}", self.n + (self.moves == 9) as usize);
        let sw = c.measure(&s, f);
        c.text(x + side - sw, y + side + f.size * 1.6, &s, f, col.text.with_alpha(0.6));
    }

    fn war(&self, c: &mut Canvas, col: &Colors) {
        let m = self.h * 0.07;
        let map = Chart::fit(m, m * 1.4, self.w - 2.0 * m, self.h - m * 3.6);
        map.draw(c, col.fibre.with_alpha(0.55), col.fibre.with_alpha(0.09));
        for s in &self.missiles {
            let k = (self.tg - s.start) / s.flight;
            if k <= 0.0 {
                continue;
            }
            let (a, b) = (map.at(s.from.0, s.from.1), map.at(s.to.0, s.to.1));
            let lift = ((b.0 - a.0).hypot(b.1 - a.1) * 0.32).min(self.h * 0.2).min((a.1.min(b.1) - m * 1.3).max(8.0));
            let at = |k: f32| (a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k - lift * 4.0 * k * (1.0 - k));
            let hue = if s.second { col.pulse } else { col.text };
            // After the hit its trace fades.
            let rest = (1.0 - (k - 1.0).max(0.0) * 1.2).clamp(0.0, 1.0);
            const N: usize = 26;
            let upto = (k.min(1.0) * N as f32).ceil() as usize;
            for i in 0..upto {
                // Dashes, as a plotter would.
                if i % 2 == 0 {
                    let (p, q) = (at(i as f32 / N as f32), at(((i + 1) as f32 / N as f32).min(k)));
                    c.line(p.0, p.1, q.0, q.1, 1.3, hue.with_alpha(0.75 * rest));
                }
            }
            ring(c, a.0, a.1, 3.0, 1.2, hue.with_alpha(0.7 * rest));
            if k < 1.0 {
                let p = at(k);
                c.triangle([(p.0, p.1 - 4.0), (p.0 - 3.5, p.1 + 3.0), (p.0 + 3.5, p.1 + 3.0)], hue);
            } else {
                let r = (k - 1.0).min(1.4) * self.h * 0.035;
                ring(c, b.0, b.1, r, 1.5, col.inhib.with_alpha(0.9 * rest));
                ring(c, b.0, b.1, r * 0.55, 1.5, col.inhib.with_alpha(0.6 * rest));
            }
        }
        let f = self.font(0.022);
        let y = self.h - m * 1.75;
        c.text(m, m * 0.75, &format!("SCENARIO {:03}  {}", self.n + 1, self.name), f, col.text);
        let flown = self.missiles.iter().filter(|s| self.tg > s.start + s.flight).count();
        let s = format!("LAUNCHED {:03}  ARRIVED {:03}", self.missiles.iter().filter(|s| self.tg > s.start).count(), flown);
        let sw = c.measure(&s, f);
        c.text(self.w - m - sw, m * 0.75, &s, f, col.text.with_alpha(0.7));
        // The last results, the newest at the bottom right.
        for (i, s) in self.past.iter().rev().take(3).enumerate() {
            let sw = c.measure(s, f);
            c.text(self.w - m - sw, y + f.size * 1.35 * (2 - i) as f32, s, f, col.text.with_alpha(0.75 - 0.22 * i as f32));
        }
    }

    fn end(&self, c: &mut Canvas, col: &Colors) {
        let sum = format!("{} GAMES, {} WARS. WINNERS: 0", GAMES, SCENARIOS);
        self.typed(c, col, &[
            (900.0, sum.as_str()),
            (3_600.0, "A CURIOUS GAME."),
            (5_200.0, "IT IS WON BY LEAVING IT ALONE."),
            (7_800.0, ""),
            (9_000.0, "HOW ABOUT CHESS INSTEAD?"),
        ]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nobody_ever_wins() {
        let mut rng = Rng::new(11);
        for _ in 0..60 {
            let mut b = [0; 9];
            for m in 0..9 {
                play(&mut b, 1 + (m % 2) as u8, &mut rng);
            }
            assert!(b.iter().all(|&v| v != 0) && !won(&b, 1) && !won(&b, 2), "{b:?}");
        }
    }

    #[test]
    fn goes_round() {
        let mut s = Wopr::new(1280.0, 800.0, Params::default(), 5);
        let mut seen = [false; 4];
        let mut again = false;
        // Ten minutes at 30 fps.
        for _ in 0..18_000 {
            s.step(33.0);
            let i = match s.act {
                Act::Hello => 0,
                Act::Games => 1,
                Act::War => 2,
                Act::End => 3,
            };
            again |= i == 0 && seen[3];
            seen[i] = true;
            assert!(s.missiles.len() < 80 && s.past.len() <= 64);
        }
        assert!(again, "{seen:?}");
    }

    #[test]
    fn land_is_on_the_chart() {
        for (x, y) in LAND.iter().flat_map(|l| l.iter()) {
            assert!((-1800..=1800).contains(x) && (-580..=900).contains(y), "{x} {y}");
        }
    }
}
