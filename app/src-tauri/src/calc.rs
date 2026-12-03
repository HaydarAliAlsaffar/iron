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
    eval(q).map(show)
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
