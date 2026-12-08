//! Expression evaluation for the calculator: + − × ÷, %, ^, parentheses, unary minus,
//! functions (√, sin, cos, tan, ln, log), constants π and e. Recursive descent over f64.

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    Syntax,
    DivideByZero,
    Domain,
}

struct P<'a> {
    s: &'a [char],
    i: usize,
    degrees: bool,
    last_percent: bool,
}

impl P<'_> {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }
    fn skip(&mut self) {
        while self.peek().is_some_and(|c| c == ' ') {
            self.i += 1;
        }
    }
    fn eat(&mut self, c: char) -> bool {
        self.skip();
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn expr(&mut self) -> Result<f64, Error> {
        let mut v = self.term()?;
        loop {
            let plus = if self.eat('+') {
                true
            } else if self.eat('-') || self.eat('−') {
                false
            } else {
                return Ok(v);
            };
            // «a + b%» means a plus b percent of a, as on any desk calculator.
            self.last_percent = false;
            let t = self.term()?;
            let t = if self.last_percent { v * t } else { t };
            v = if plus { v + t } else { v - t };
        }
    }
    fn term(&mut self) -> Result<f64, Error> {
        let mut v = self.power()?;
        let pct = self.last_percent;
        let mut more = false;
        let r = loop {
            if self.eat('*') || self.eat('×') {
                v *= self.power()?;
                more = true;
                continue;
            } else if self.eat('/') || self.eat('÷') {
                let d = self.power()?;
                if d == 0.0 {
                    return Err(Error::DivideByZero);
                }
                v /= d;
            } else {
                break Ok(v);
            }
            more = true;
        };
        // Only a lone «b%» term counts as a percent of the left operand.
        self.last_percent = pct && !more;
        r
    }
    fn power(&mut self) -> Result<f64, Error> {
        let base = self.unary()?;
        if self.eat('^') {
            let exp = self.power()?; // right associative
            let r = base.powf(exp);
            return if r.is_nan() { Err(Error::Domain) } else { Ok(r) };
        }
        Ok(base)
    }
    fn unary(&mut self) -> Result<f64, Error> {
        if self.eat('-') || self.eat('−') {
            return Ok(-self.unary()?);
        }
        if self.eat('+') {
            return self.unary();
        }
        self.postfix()
    }
    fn postfix(&mut self) -> Result<f64, Error> {
        let mut v = self.atom()?;
        self.last_percent = false;
        while self.eat('%') {
            v /= 100.0;
            self.last_percent = true;
        }
        Ok(v)
    }
    fn word(&mut self) -> String {
        self.skip();
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_alphabetic()) {
            self.i += 1;
        }
        self.s[start..self.i].iter().collect()
    }
    fn atom(&mut self) -> Result<f64, Error> {
        self.skip();
        if self.eat('(') {
            let v = self.expr()?;
            if !self.eat(')') {
                return Err(Error::Syntax);
            }
            return Ok(v);
        }
        if self.eat('√') {
            let v = self.unary()?;
            return if v < 0.0 { Err(Error::Domain) } else { Ok(v.sqrt()) };
        }
        if self.eat('π') {
            return Ok(std::f64::consts::PI);
        }
        if self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.' || c == ',') {
            let start = self.i;
            while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.' || c == ',') {
                self.i += 1;
            }
            let text: String = self.s[start..self.i].iter().map(|c| if *c == ',' { '.' } else { *c }).collect();
            return text.parse().map_err(|_| Error::Syntax);
        }
        let w = self.word();
        let f: fn(f64, bool) -> f64 = match w.as_str() {
            "e" => return Ok(std::f64::consts::E),
            "pi" => return Ok(std::f64::consts::PI),
            "sqrt" => |x: f64, _d: bool| if x < 0.0 { f64::NAN } else { x.sqrt() },
            "sin" => |x: f64, d: bool| if d { x.to_radians().sin() } else { x.sin() },
            "cos" => |x: f64, d: bool| if d { x.to_radians().cos() } else { x.cos() },
            "tan" => |x: f64, d: bool| if d { x.to_radians().tan() } else { x.tan() },
            "ln" => |x: f64, _d: bool| if x <= 0.0 { f64::NAN } else { x.ln() },
            "log" => |x: f64, _d: bool| if x <= 0.0 { f64::NAN } else { x.log10() },
            _ => return Err(Error::Syntax),
        };
        let arg = if self.eat('(') {
            let v = self.expr()?;
            if !self.eat(')') {
                return Err(Error::Syntax);
            }
            v
        } else {
            self.unary()?
        };
        let r = f(arg, self.degrees);
        if r.is_nan() || r.is_infinite() {
            Err(Error::Domain)
        } else {
            Ok(r)
        }
    }
}

pub fn eval(text: &str, degrees: bool) -> Result<f64, Error> {
    let chars: Vec<char> = text.chars().collect();
    let mut p = P { s: &chars, i: 0, degrees, last_percent: false };
    let v = p.expr()?;
    p.skip();
    if p.i != chars.len() {
        return Err(Error::Syntax);
    }
    if v.is_finite() {
        Ok(v)
    } else {
        Err(Error::Domain)
    }
}

/// Human formatting: up to 12 significant digits, thin-space thousands, locale decimal mark.
pub fn format(v: f64, comma: bool) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let abs = v.abs();
    let s = if !(1e-9..1e15).contains(&abs) {
        format!("{v:.6e}")
    } else {
        let mut s = format!("{v:.12}");
        if s.contains('.') {
            s = s.trim_end_matches('0').trim_end_matches('.').to_string();
        }
        // Round off floating noise such as 0.1 + 0.2.
        let rounded = format!("{:.10}", v);
        let r = rounded.trim_end_matches('0').trim_end_matches('.').to_string();
        if r.len() < s.len() {
            s = r;
        }
        let (int, frac) = s.split_once('.').map(|(a, b)| (a.to_string(), Some(b.to_string()))).unwrap_or((s.clone(), None));
        let neg = int.starts_with('-');
        let digits: Vec<char> = int.trim_start_matches('-').chars().collect();
        let mut grouped = String::new();
        for (i, c) in digits.iter().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                grouped.push('\u{202f}');
            }
            grouped.push(*c);
        }
        let mut out = if neg { format!("-{grouped}") } else { grouped };
        if let Some(f) = frac {
            out.push(if comma { ',' } else { '.' });
            out.push_str(&f);
        }
        out
    };
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(s: &str) -> f64 {
        eval(s, true).unwrap()
    }

    #[test]
    fn arithmetic() {
        assert_eq!(e("2+3×4"), 14.0);
        assert_eq!(e("(2+3)×4"), 20.0);
        assert_eq!(e("10÷4"), 2.5);
        assert_eq!(e("−3+5"), 2.0);
        assert_eq!(e("2^3^2"), 512.0);
        assert_eq!(e("50%"), 0.5);
        assert_eq!(e("200×15%"), 30.0);
        assert_eq!(e("1000+15%"), 1150.0);
        assert_eq!(e("1000−10%"), 900.0);
        assert_eq!(e("1000+15%×2"), 1000.3);
        assert_eq!(e("1,5+1"), 2.5);
        assert!((e("√16") - 4.0).abs() < 1e-12);
        assert!((e("sin(30)") - 0.5).abs() < 1e-12);
        assert!((e("π") - std::f64::consts::PI).abs() < 1e-12);
        assert!((eval("sin(pi/2)", false).unwrap() - 1.0).abs() < 1e-12);
        assert!((e("log 1000") - 3.0).abs() < 1e-12);
    }

    #[test]
    fn errors() {
        assert_eq!(eval("1÷0", true), Err(Error::DivideByZero));
        assert_eq!(eval("√−4", true), Err(Error::Domain));
        assert_eq!(eval("2+", true), Err(Error::Syntax));
        assert_eq!(eval("(2", true), Err(Error::Syntax));
        assert_eq!(eval("ln(0)", true), Err(Error::Domain));
    }

    #[test]
    fn formatting() {
        assert_eq!(format(0.1 + 0.2, false), "0.3");
        assert_eq!(format(1234567.5, true), "1\u{202f}234\u{202f}567,5");
        assert_eq!(format(-1000.0, false), "-1\u{202f}000");
        assert_eq!(format(1e20, false), "1.000000e20");
        assert_eq!(format(2.0 / 3.0, false), "0.6666666667");
    }
}
