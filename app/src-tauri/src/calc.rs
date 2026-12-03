// The address bar calculator (B7). A tiny recursive-descent parser for plain arithmetic: numbers,
// + - * / % ^, parentheses. No eval, no library. The text is untrusted, so it is capped in length and
// nesting depth, and only ASCII digits and the symbols above are read. It runs only when a suggestion
// is asked for, never while idle.

pub const MAX_LEN: usize = 200;
const MAX_DEPTH: usize = 32;

struct P<'a> {
    s: &'a [u8],
    at: usize,
    depth: usize,
    /// Binary operations seen. A lone number or "-5" is not worth an answer row.
    ops: usize,
}

impl P<'_> {
    fn peek(&mut self) -> Option<u8> {
        while self.s.get(self.at) == Some(&b' ') {
            self.at += 1;
        }
        self.s.get(self.at).copied()
    }

    fn enter(&mut self) -> Option<()> {
        self.depth += 1;
        (self.depth <= MAX_DEPTH).then_some(())
    }

    fn expr(&mut self) -> Option<f64> {
        self.enter()?;
        let mut v = self.term()?;
        while let Some(op @ (b'+' | b'-')) = self.peek() {
            self.at += 1;
            self.ops += 1;
            let r = self.term()?;
            v = if op == b'+' { v + r } else { v - r };
        }
        self.depth -= 1;
        Some(v)
    }

    fn term(&mut self) -> Option<f64> {
        let mut v = self.unary()?;
        while let Some(op @ (b'*' | b'/' | b'%')) = self.peek() {
            self.at += 1;
            self.ops += 1;
            let r = self.unary()?;
            v = match op {
                b'*' => v * r,
                _ if r == 0.0 => return None,
                b'/' => v / r,
                _ => v % r,
            };
        }
        Some(v)
    }

    fn unary(&mut self) -> Option<f64> {
        match self.peek()? {
            b'-' | b'+' => {
                let neg = self.s[self.at] == b'-';
                self.at += 1;
                self.enter()?;
                let v = self.unary()?;
                self.depth -= 1;
                Some(if neg { -v } else { v })
            }
            _ => self.power(),
        }
    }

    /// `^` binds tighter than `*` and groups to the right: 2^3^2 is 2^9.
    fn power(&mut self) -> Option<f64> {
        let base = self.atom()?;
        if self.peek() == Some(b'^') {
            self.at += 1;
            self.ops += 1;
            self.enter()?;
            let e = self.unary()?;
            self.depth -= 1;
            return Some(base.powf(e));
        }
        Some(base)
    }

    fn atom(&mut self) -> Option<f64> {
        if self.peek()? == b'(' {
            self.at += 1;
            let v = self.expr()?;
            if self.peek()? != b')' {
                return None;
            }
            self.at += 1;
            return Some(v);
        }
        let start = self.at;
        let mut dots = 0;
        while let Some(&c) = self.s.get(self.at) {
            match c {
                b'0'..=b'9' => {}
                b'.' => dots += 1,
                _ => break,
            }
            self.at += 1;
        }
        let text = std::str::from_utf8(&self.s[start..self.at]).ok()?;
        if dots > 1 || text == "." || text.is_empty() {
            return None;
        }
        text.parse().ok()
    }
}

/// The value of `s`, if all of it is arithmetic with at least one operation and the result is a finite number.
/// Division or remainder by zero gives None.
pub fn eval(s: &str) -> Option<f64> {
    if s.len() > MAX_LEN || !s.is_ascii() {
        return None;
    }
    let mut p = P { s: s.as_bytes(), at: 0, depth: 0, ops: 0 };
    let v = p.expr()?;
    (p.peek().is_none() && p.ops > 0 && v.is_finite()).then_some(v)
}

/// The answer as shown: whole numbers as they are, others rounded to 10 decimals with the zeros trimmed.
fn show(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    if v.abs() >= 1e15 || v.abs() < 1e-9 {
        return format!("{v:e}");
    }
    let s = format!("{v:.10}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The text of the answer row for what was typed, or None when it is not a sum.
pub fn answer(query: &str) -> Option<String> {
    let q = query.trim();
    // Digits, dots, spaces and minus signs only is a date (12-25-26), a phone number or a range, not a sum worth answering.
    if q.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | ' ')) {
        return None;
    }
    eval(q).map(show).or_else(|| convert(q))
}

// Unit conversions: "5 km in mi", "100 f to c". A small fixed table, no network (so no currency).
// Each unit is (names, kind, size in the kind's base unit: metre, kilogram, litre). Temperature has no size.
#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Length,
    Mass,
    Volume,
    Temp,
}
type Unit = (&'static [&'static str], Kind, f64);
const UNITS: &[Unit] = &[
    (&["mm", "millimeter", "millimeters"], Kind::Length, 0.001),
    (&["cm", "centimeter", "centimeters"], Kind::Length, 0.01),
    (&["m", "meter", "meters", "metre", "metres"], Kind::Length, 1.0),
    (&["km", "kilometer", "kilometers", "kilometre", "kilometres"], Kind::Length, 1000.0),
    (&["in", "inch", "inches"], Kind::Length, 0.0254),
    (&["ft", "foot", "feet"], Kind::Length, 0.3048),
    (&["yd", "yard", "yards"], Kind::Length, 0.9144),
    (&["mi", "mile", "miles"], Kind::Length, 1609.344),
    (&["mg", "milligram", "milligrams"], Kind::Mass, 1e-6),
    (&["g", "gram", "grams"], Kind::Mass, 0.001),
    (&["kg", "kilogram", "kilograms"], Kind::Mass, 1.0),
    (&["oz", "ounce", "ounces"], Kind::Mass, 0.028349523125),
    (&["lb", "lbs", "pound", "pounds"], Kind::Mass, 0.45359237),
    (&["ml", "milliliter", "milliliters"], Kind::Volume, 0.001),
    (&["l", "liter", "liters", "litre", "litres"], Kind::Volume, 1.0),
    (&["tsp", "teaspoon", "teaspoons"], Kind::Volume, 0.00492892159375),
    (&["tbsp", "tablespoon", "tablespoons"], Kind::Volume, 0.01478676478125),
    (&["cup", "cups"], Kind::Volume, 0.2365882365),
    (&["pt", "pint", "pints"], Kind::Volume, 0.473176473),
    (&["qt", "quart", "quarts"], Kind::Volume, 0.946352946),
    (&["gal", "gallon", "gallons"], Kind::Volume, 3.785411784),
    (&["c", "celsius"], Kind::Temp, 0.0),
    (&["f", "fahrenheit"], Kind::Temp, 0.0),
    (&["k", "kelvin"], Kind::Temp, 0.0),
];

fn unit(name: &str) -> Option<&'static Unit> {
    UNITS.iter().find(|u| u.0.contains(&name))
}

/// Degrees in unit `u` to Celsius, and back. None below absolute zero.
fn to_celsius(v: f64, u: &Unit) -> Option<f64> {
    let c = match u.0[0] {
        "f" => (v - 32.0) * 5.0 / 9.0,
        "k" => v - 273.15,
        _ => v,
    };
    (c >= -273.15).then_some(c)
}

fn from_celsius(c: f64, u: &Unit) -> f64 {
    match u.0[0] {
        "f" => c * 9.0 / 5.0 + 32.0,
        "k" => c + 273.15,
        _ => c,
    }
}

/// "<number> <unit> in|to <unit>" of the same kind, as the answer text ("3.106856 mi"), or None.
fn convert(q: &str) -> Option<String> {
    if q.len() > MAX_LEN || !q.is_ascii() {
        return None;
    }
    let q = q.to_ascii_lowercase();
    let mut words = q.split_whitespace();
    let first = words.next()?;
    // The unit may touch the number: "5km".
    let cut = first.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-'))).unwrap_or(first.len());
    let (num, glued) = first.split_at(cut);
    let digits = num.strip_prefix('-').unwrap_or(num);
    if digits.is_empty() || digits.matches('.').count() > 1 || digits == "." || digits.contains('-') {
        return None;
    }
    let v: f64 = num.parse().ok()?;
    let rest: Vec<&str> = (!glued.is_empty()).then_some(glued).into_iter().chain(words).collect();
    let [from, "in" | "to", to] = rest[..] else { return None };
    let (a, b) = (unit(from)?, unit(to)?);
    if a.1 != b.1 {
        return None;
    }
    let out = if a.1 == Kind::Temp { from_celsius(to_celsius(v, a)?, b) } else { v * a.2 / b.2 };
    out.is_finite().then(|| format!("{} {to}", show((out * 1e6).round() / 1e6)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_and_parentheses() {
        assert_eq!(answer("2+3*4").as_deref(), Some("14"));
        assert_eq!(answer("(2+3)*4").as_deref(), Some("20"));
        assert_eq!(answer("2^3^2").as_deref(), Some("512"));
        assert_eq!(answer("-2^2").as_deref(), Some("-4"));
        assert_eq!(answer("2*-3").as_deref(), Some("-6"));
        assert_eq!(answer("10 - 4 - 3 * 1").as_deref(), Some("3"));
        assert_eq!(answer("7 % 4").as_deref(), Some("3"));
        assert_eq!(answer(" 0.1 + 0.2 ").as_deref(), Some("0.3"));
        assert_eq!(answer("1/3").as_deref(), Some("0.3333333333"));
        assert_eq!(answer(".5*4").as_deref(), Some("2"));
    }

    #[test]
    fn not_a_sum() {
        for s in ["", "2+", "+", "(", "()", "2+(3", "2)", "5", "-5", "(5)", "3.14", "1.2.3", "1..2", "a+1", "2 3", "2**3", "1,5+1", "\u{661}+1", "2+3 apples", "rust", "12-25-26", "10-4", "10 - 4 - 3", "1.5-2", "-5-3"] {
            assert_eq!(answer(s), None, "{s:?}");
        }
    }

    #[test]
    fn unit_conversions() {
        assert_eq!(answer("5 km in mi").as_deref(), Some("3.106856 mi"));
        assert_eq!(answer("100 f to c").as_deref(), Some("37.777778 c"));
        assert_eq!(answer("3 lb to kg").as_deref(), Some("1.360777 kg"));
        assert_eq!(answer("12 in to cm").as_deref(), Some("30.48 cm"));
        assert_eq!(answer("2 gal to l").as_deref(), Some("7.570824 l"));
        assert_eq!(answer("5km IN mi").as_deref(), Some("3.106856 mi"));
        assert_eq!(answer("12 in in cm").as_deref(), Some("30.48 cm"));
        assert_eq!(answer("0 c to k").as_deref(), Some("273.15 k"));
        assert_eq!(answer("-40 c to f").as_deref(), Some("-40 f"));
        assert_eq!(answer("1 mile to feet").as_deref(), Some("5280 feet"));
        assert_eq!(answer(".5 kg to g").as_deref(), Some("500 g"));
    }

    #[test]
    fn not_a_conversion() {
        for s in ["5 km in kg", "5 km to", "5 km mi", "km in mi", "5 km in mi extra", "5 xyz to mi", "1.2.3 km to mi", "5 c in k in f", "-300 c to f", "-1 k to c", "1e3 m to km", "--5 km to mi", "5-3 km to mi", "5 km into mi", "100 usd to eur", "", " to "] {
            assert_eq!(answer(s), None, "{s:?}");
        }
        assert_eq!(answer(&format!("{} km to mi", "9".repeat(300))), None, "over the length cap");
    }

    #[test]
    fn divide_by_zero_and_overflow() {
        assert_eq!(answer("1/0"), None);
        assert_eq!(answer("5 % 0"), None);
        assert_eq!(answer("1/(2-2)"), None);
        assert_eq!(answer("9^9^9"), None);
        assert_eq!(answer("0^-1"), None);
    }

    #[test]
    fn huge_and_deep_input() {
        assert_eq!(answer(&format!("{}1+1{}", "(".repeat(5000), ")".repeat(5000))), None);
        assert_eq!(answer(&format!("{}1+1{}", "(".repeat(MAX_DEPTH + 1), ")".repeat(MAX_DEPTH + 1))), None);
        assert_eq!(answer(&format!("{}1+1{}", "(".repeat(10), ")".repeat(10))).as_deref(), Some("2"));
        assert_eq!(answer(&format!("{}1+1", "-".repeat(5000))), None);
        assert_eq!(answer(&format!("1{}", "+1".repeat(MAX_LEN))), None, "over the length cap");
        assert_eq!(answer(&format!("1{}", "+1".repeat(50))).as_deref(), Some("51"));
        assert!(answer("99999999999999999999*99999999999999999999").is_some_and(|a| a.contains('e')));
    }
}
