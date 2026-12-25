//! Works out what one types into the Start menu, like `12*7`, `15% of 80` or
//! `sqrt(2)`.

struct Reader<'a> {
    text: &'a [char],
    at: usize,
    /// Something was worked out; a lone number is no question.
    did: bool,
}

/// The answer as text, or `None` if it is no sum.
pub fn answer(typed: &str) -> Option<String> {
    let text: Vec<char> = typed.to_lowercase().replace("**", "^").trim().trim_end_matches('=').chars().collect();
    if !text.iter().any(|c| c.is_ascii_digit()) && !typed.contains("pi") {
        return None;
    }
    let mut r = Reader { text: &text, at: 0, did: false };
    let value = r.sum(0)?;
    r.space();
    (r.at == r.text.len() && r.did && value.is_finite()).then(|| write(value))
}

/// Without the last digits, which are only noise, and in groups of three.
fn write(v: f64) -> String {
    if v != 0.0 && (v.abs() >= 1e15 || v.abs() < 1e-6) {
        return format!("{v:.8e}").replace("e", " \u{d7} 10^").replace("00000000", "0").replace(".0 ", " ");
    }
    let digits = (12 - v.abs().max(1.0).log10() as i32).clamp(0, 10) as usize;
    let text = format!("{v:.digits$}");
    let text = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.') } else { &text };
    let (sign, text) = text.strip_prefix('-').map_or(("", text), |t| ("-", t));
    let (whole, rest) = text.split_once('.').map_or((text, String::new()), |(w, r)| (w, format!(".{r}")));
    let mut out = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if out == "0" && rest.is_empty() { out } else { format!("{sign}{out}{rest}") }
}

impl Reader<'_> {
    fn space(&mut self) {
        while self.text.get(self.at).is_some_and(|c| c.is_whitespace()) {
            self.at += 1;
        }
    }

    fn next(&mut self) -> Option<char> {
        self.space();
        self.text.get(self.at).copied()
    }

    fn take(&mut self, what: char) -> bool {
        let there = self.next() == Some(what);
        self.at += there as usize;
        there
    }

    fn word(&mut self, what: &str) -> bool {
        self.space();
        let n = what.chars().count();
        let ends = self.text.get(self.at + n).is_none_or(|c| !c.is_alphabetic());
        let there = ends && self.text[self.at..].iter().take(n).copied().eq(what.chars());
        self.at += if there { n } else { 0 };
        there
    }

    fn sum(&mut self, deep: u32) -> Option<f64> {
        if deep > 40 {
            return None;
        }
        let mut v = self.product(deep)?;
        loop {
            let minus = match self.next() {
                Some('+') => false,
                Some('-' | '\u{2212}') => true,
                _ => return Some(v),
            };
            self.at += 1;
            let from = self.at;
            let mut by = self.product(deep)?;
            // 80 + 15% is 15 percent of the 80 more.
            let alone = self.text[from..self.at].iter().filter(|c| !c.is_ascii_digit() && !matches!(c, '.' | ' ')).eq(&['%']);
            if alone {
                by *= v;
            }
            v = if minus { v - by } else { v + by };
            self.did = true;
        }
    }

    fn product(&mut self, deep: u32) -> Option<f64> {
        let mut v = self.power(deep)?;
        loop {
            let c = self.next();
            if matches!(c, Some('*' | '\u{d7}' | '\u{b7}')) || c == Some('x') {
                self.at += 1;
                v *= self.power(deep)?;
            } else if matches!(c, Some('/' | '\u{f7}' | ':')) {
                self.at += 1;
                v /= self.power(deep)?;
            } else if self.word("of") {
                v *= self.power(deep)?;
            } else if self.word("mod") {
                v %= self.power(deep)?;
            } else if c == Some('(') {
                v *= self.power(deep)?;
            } else {
                return Some(v);
            }
            self.did = true;
        }
    }

    fn power(&mut self, deep: u32) -> Option<f64> {
        if deep > 40 {
            return None;
        }
        if self.take('-') || self.take('\u{2212}') {
            return Some(-self.power(deep + 1)?);
        }
        let v = self.value(deep)?;
        if self.take('^') {
            self.did = true;
            return Some(v.powf(self.power(deep + 1)?));
        }
        Some(v)
    }

    fn value(&mut self, deep: u32) -> Option<f64> {
        let mut v = match self.next()? {
            '(' => {
                self.at += 1;
                let v = self.sum(deep + 1)?;
                // The last one may be missing while one still types.
                if !self.take(')') && self.at < self.text.len() {
                    return None;
                }
                v
            }
            '\u{221a}' => {
                self.at += 1;
                self.did = true;
                self.value(deep + 1)?.sqrt()
            }
            c if c.is_ascii_digit() || c == '.' || c == ',' => self.number()?,
            _ => self.named(deep)?,
        };
        loop {
            if self.take('%') {
                v /= 100.0;
            } else if self.take('!') {
                if !(0.0..=170.0).contains(&v) || v.fract() != 0.0 {
                    return None;
                }
                v = (1..=v as u32).map(f64::from).product();
            } else {
                return Some(v);
            }
            self.did = true;
        }
    }

    fn number(&mut self) -> Option<f64> {
        let from = self.at;
        while self.text.get(self.at).is_some_and(|c| c.is_ascii_digit() || matches!(c, '.' | ',')) {
            self.at += 1;
        }
        let text: String = self.text[from..self.at].iter().collect();
        // 1,234.5 and 1,234,567 have groups; 1,5 is how most of Europe writes 1.5.
        let groups = text.split('.').next()?.split(',').skip(1).all(|g| g.len() == 3);
        let plain = if text.contains('.') || groups { text.replace(',', "") } else { text.replacen(',', ".", 1) };
        plain.parse().ok()
    }

    fn named(&mut self, deep: u32) -> Option<f64> {
        let constant = [("pi", std::f64::consts::PI), ("e", std::f64::consts::E)].into_iter().find(|c| self.word(c.0));
        if let Some((_, v)) = constant {
            self.did = true;
            return Some(v);
        }
        type F = fn(f64) -> f64;
        let all: [(&str, F); 12] = [
            ("sqrt", f64::sqrt), ("cbrt", f64::cbrt), ("abs", f64::abs), ("round", f64::round), ("floor", f64::floor), ("ceil", f64::ceil),
            ("log", f64::log10), ("ln", f64::ln),
            // Whoever types sin(30) means degrees.
            ("sin", |v| tidy(v.to_radians().sin())), ("cos", |v| tidy(v.to_radians().cos())), ("tan", |v| tidy(v.to_radians().tan())),
            ("exp", f64::exp),
        ];
        let f = all.into_iter().find(|f| self.word(f.0))?.1;
        self.did = true;
        Some(f(self.value(deep + 1)?))
    }
}

fn tidy(v: f64) -> f64 {
    (v * 1e14).round() / 1e14
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn does_sums() {
        for (typed, right) in [
            ("12*7", "84"), ("2+2*3", "8"), ("(2+2)*3 =", "12"), ("10/4", "2.5"), ("2^10", "1,024"), ("2**3", "8"), ("-3 + 5", "2"),
            ("15% of 80", "12"), ("80 + 15%", "92"), ("200 - 10%", "180"), ("sqrt(16)", "4"), ("sin(30)", "0.5"), ("0.1+0.2", "0.3"),
            ("1920x1080", "2,073,600"), ("1,5 * 2", "3"), ("1,234.5+1", "1,235.5"), ("5!", "120"), ("2(3+4)", "14"), ("1/3", "0.3333333333"),
            ("(1+2", "3"), ("1-1", "0"), ("17 mod 5", "2"), ("2*pi", "6.2831853072"),
        ] {
            assert_eq!(answer(typed).as_deref(), Some(right), "{typed}");
        }
    }

    #[test]
    fn leaves_words_alone() {
        for typed in ["", "42", "steam", "7zip", "counter-strike 2", "1/0", "3 +", "e", "2024 photos", "x", "f1 25", "9-", "((((", "12:"] {
            assert_eq!(answer(typed), None, "{typed}");
        }
        assert_eq!(answer(&"(".repeat(200)), None);
        assert_eq!(answer(&format!("{}1", "-".repeat(500))), None);
    }
}
