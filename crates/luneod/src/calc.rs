//! Calculator for the palette's `=` prefix: + - * / % ^, parentheses, unary minus, constants
//! (pi, e) and a few functions. Recursive descent over f64.

pub fn eval(src: &str) -> Result<f64, String> {
    let mut p = Parser { s: src.as_bytes(), i: 0 };
    let v = p.expr()?;
    p.ws();
    if p.i < p.s.len() {
        return Err(format!("unexpected {:?}", src[p.i..].chars().next().unwrap_or(' ')));
    }
    if !v.is_finite() {
        return Err("not a finite number".into());
    }
    Ok(v)
}

/// Result as text: integers without decimals, else up to 10 significant decimals.
pub fn format(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    let s = format!("{v:.10}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.ws();
        if self.s.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expr(&mut self) -> Result<f64, String> {
        let mut v = self.term()?;
        loop {
            if self.eat(b'+') {
                v += self.term()?;
            } else if self.eat(b'-') {
                v -= self.term()?;
            } else {
                return Ok(v);
            }
        }
    }

    fn term(&mut self) -> Result<f64, String> {
        let mut v = self.unary()?;
        loop {
            if self.eat(b'*') || self.eat(b'x') {
                v *= self.unary()?;
            } else if self.eat(b'/') {
                v /= self.unary()?;
            } else if self.eat(b'%') {
                v %= self.unary()?;
            } else {
                return Ok(v);
            }
        }
    }

    fn unary(&mut self) -> Result<f64, String> {
        if self.eat(b'-') {
            return Ok(-self.unary()?);
        }
        if self.eat(b'+') {
            return self.unary();
        }
        self.power()
    }

    fn power(&mut self) -> Result<f64, String> {
        let base = self.atom()?;
        if self.eat(b'^') {
            // Right-associative; the exponent may be negative.
            return Ok(base.powf(self.unary()?));
        }
        Ok(base)
    }

    fn atom(&mut self) -> Result<f64, String> {
        self.ws();
        if self.eat(b'(') {
            let v = self.expr()?;
            if !self.eat(b')') {
                return Err("missing )".into());
            }
            return Ok(v);
        }
        let start = self.i;
        let c = *self.s.get(self.i).ok_or("incomplete expression")?;
        if c.is_ascii_digit() || c == b'.' {
            while self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || matches!(self.s[self.i], b'.' | b'_')) {
                self.i += 1;
            }
            // Exponent: 1e3, 2.5E-4
            if self.i < self.s.len() && matches!(self.s[self.i], b'e' | b'E') {
                let save = self.i;
                self.i += 1;
                if self.i < self.s.len() && matches!(self.s[self.i], b'+' | b'-') {
                    self.i += 1;
                }
                if self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                    while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                        self.i += 1;
                    }
                } else {
                    self.i = save;
                }
            }
            let t: String = String::from_utf8_lossy(&self.s[start..self.i]).replace('_', "");
            return t.parse().map_err(|_| format!("bad number {t:?}"));
        }
        if c.is_ascii_alphabetic() {
            while self.i < self.s.len() && self.s[self.i].is_ascii_alphanumeric() {
                self.i += 1;
            }
            let name = String::from_utf8_lossy(&self.s[start..self.i]).to_lowercase();
            match name.as_str() {
                "pi" => return Ok(std::f64::consts::PI),
                "e" => return Ok(std::f64::consts::E),
                "tau" => return Ok(std::f64::consts::TAU),
                _ => {}
            }
            let f: fn(f64) -> f64 = match name.as_str() {
                "sqrt" => f64::sqrt,
                "abs" => f64::abs,
                "sin" => f64::sin,
                "cos" => f64::cos,
                "tan" => f64::tan,
                "ln" => f64::ln,
                "log" => f64::log10,
                "exp" => f64::exp,
                "round" => f64::round,
                "floor" => f64::floor,
                "ceil" => f64::ceil,
                _ => return Err(format!("unknown name {name:?}")),
            };
            let arg = self.atom()?;
            return Ok(f(arg));
        }
        Err(format!("unexpected {:?}", c as char))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic() {
        assert_eq!(eval("1 + 2 * 3").unwrap(), 7.0);
        assert_eq!(eval("(1 + 2) * 3").unwrap(), 9.0);
        assert_eq!(eval("2 ^ 3 ^ 2").unwrap(), 512.0);
        assert_eq!(eval("-2 ^ 2").unwrap(), -4.0);
        assert_eq!(eval("2 ^ -1").unwrap(), 0.5);
        assert_eq!(eval("10 % 4").unwrap(), 2.0);
        assert_eq!(eval("1_000 * 3").unwrap(), 3000.0);
        assert_eq!(eval("1e3 + 1").unwrap(), 1001.0);
        assert_eq!(eval("sqrt(16) + abs(-1)").unwrap(), 5.0);
        assert!((eval("2 pi").is_err()));
        assert!(eval("1 / 0").is_err());
        assert!(eval("(1").is_err());
        assert!(eval("").is_err());
    }

    #[test]
    fn formatting() {
        assert_eq!(format(3.0), "3");
        assert_eq!(format(0.1 + 0.2), "0.3");
        assert_eq!(format(1.0 / 3.0), "0.3333333333");
    }
}
