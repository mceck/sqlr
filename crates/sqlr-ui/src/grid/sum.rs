//! The sum of the selected cells: exact for integers and decimals, which drivers hand over as
//! text, and floating only when a float or a number out of range is among them.

/// Adds numbers of mixed kinds.
#[derive(Default)]
pub(super) struct Sum {
    /// The exact part, in units of 10^-scale.
    exact: i128,
    scale: u32,
    float: f64,
    floating: bool,
    any: bool,
}

impl Sum {
    pub(super) fn int(&mut self, n: i64) {
        self.exact(i128::from(n), 0);
    }

    pub(super) fn float(&mut self, n: f64) {
        if n.is_finite() {
            self.float += n;
            self.floating = true;
            self.any = true;
        }
    }

    /// A decimal in text; what is not a number (`NaN`, `Infinity`) is left out, as for floats.
    pub(super) fn decimal(&mut self, text: &str) {
        match parse(text) {
            Some((units, scale)) => self.exact(units, scale),
            None => {
                if let Ok(n) = text.trim().parse() {
                    self.float(n);
                }
            }
        }
    }

    fn exact(&mut self, units: i128, scale: u32) {
        self.any = true;
        let wide = self.scale.max(scale);
        let sum = rescale(self.exact, self.scale, wide)
            .zip(rescale(units, scale, wide))
            .and_then(|(a, b)| a.checked_add(b));
        match sum {
            Some(sum) => (self.exact, self.scale) = (sum, wide),
            None => {
                self.float += units as f64 / 10f64.powi(scale as i32);
                self.floating = true;
            }
        }
    }

    /// The sum as text; `None` when nothing was a number.
    pub(super) fn text(&self) -> Option<String> {
        if !self.any {
            return None;
        }
        if self.floating {
            let exact = self.exact as f64 / 10f64.powi(self.scale as i32);
            return Some((exact + self.float).to_string());
        }
        let digits = self.exact.unsigned_abs().to_string();
        let scale = self.scale as usize;
        let sign = if self.exact < 0 { "-" } else { "" };
        if scale == 0 {
            return Some(format!("{sign}{digits}"));
        }
        let digits = format!("{digits:0>width$}", width = scale + 1);
        let (whole, fraction) = digits.split_at(digits.len() - scale);
        Some(format!("{sign}{whole}.{fraction}"))
    }
}

fn rescale(units: i128, from: u32, to: u32) -> Option<i128> {
    units.checked_mul(10i128.checked_pow(to - from)?)
}

/// Plain decimal text as units and scale: no exponent, no more digits than an `i128` holds.
fn parse(text: &str) -> Option<(i128, u32)> {
    let text = text.trim();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let mut units = 0i128;
    for c in whole.chars().chain(fraction.chars()) {
        let digit = i128::from(c.to_digit(10)?);
        units = units.checked_mul(10)?.checked_add(digit)?;
    }
    let scale = u32::try_from(fraction.len()).ok()?;
    Some((if negative { -units } else { units }, scale))
}

#[cfg(test)]
mod tests {
    use super::Sum;

    fn decimals(all: &[&str]) -> Option<String> {
        let mut sum = Sum::default();
        for text in all {
            sum.decimal(text);
        }
        sum.text()
    }

    #[test]
    fn decimals_add_up_exactly() {
        assert_eq!(decimals(&["0.1", "0.2"]).as_deref(), Some("0.3"));
        assert_eq!(
            decimals(&["8.80", "9.90", "11.00"]).as_deref(),
            Some("29.70")
        );
        assert_eq!(decimals(&["-0.05", "0.02"]).as_deref(), Some("-0.03"));
        assert_eq!(decimals(&[".5", "1"]).as_deref(), Some("1.5"));
        assert_eq!(
            decimals(&["12345678901234567890.01", "0.99"]).as_deref(),
            Some("12345678901234567891.00")
        );
    }

    #[test]
    fn integers_and_decimals_mix() {
        let mut sum = Sum::default();
        sum.int(27);
        sum.decimal("29.70");
        assert_eq!(sum.text().as_deref(), Some("56.70"));
    }

    #[test]
    fn what_is_not_a_number_is_left_out() {
        assert_eq!(decimals(&["NaN", "Infinity", ""]), None);
        assert_eq!(decimals(&["NaN", "2"]).as_deref(), Some("2"));
    }

    #[test]
    fn numbers_out_of_range_still_add_up() {
        let huge = "9".repeat(60);
        let sum: f64 = decimals(&[&huge, "1"]).unwrap().parse().unwrap();
        assert!((sum / 1e60 - 1.0).abs() < 1e-9);
        assert_eq!(decimals(&["1e3", "1"]).as_deref(), Some("1001"));
    }
}
