// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Quantities: numbers with a suffix, in the one form Kubernetes writes them.
//!
//! Follows kubernetes/kubernetes v1.34.0,
//! `staging/src/k8s.io/apimachinery/pkg/api/resource/quantity.go` (Apache-2.0).

use std::cmp::Ordering;

/// What Kubernetes says to text that is no quantity.
pub const NOT_A_QUANTITY: &str = "quantities must match the regular expression \
     '^([+-]?[0-9.]+)([eEinumkKMGTP]*[-+]?[0-9]*)$'";

const NANO: i128 = 1_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Decimal,
    Binary,
    Exponent,
}

/// A quantity with the precision Kubernetes has: a billionth.
#[derive(Debug, Clone, Copy)]
pub struct Quantity {
    nanos: i128,
    format: Format,
}

const BINARY: [&str; 6] = ["Ki", "Mi", "Gi", "Ti", "Pi", "Ei"];
const DECIMAL: [(&str, i32); 10] = [
    ("n", -9),
    ("u", -6),
    ("m", -3),
    ("", 0),
    ("k", 3),
    ("M", 6),
    ("G", 9),
    ("T", 12),
    ("P", 15),
    ("E", 18),
];

impl Quantity {
    pub fn parse(text: &str) -> Result<Self, &'static str> {
        let (negative, unsigned) = match text.as_bytes().first() {
            Some(b'-') => (true, &text[1..]),
            Some(b'+') => (false, &text[1..]),
            _ => (false, text),
        };
        let end = unsigned
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(unsigned.len());
        let (number, suffix) = unsigned.split_at(end);
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        if whole.len() + fraction.len() == 0 || fraction.contains('.') {
            return Err(NOT_A_QUANTITY);
        }
        let (format, factor, exponent) = scale(suffix).ok_or(NOT_A_QUANTITY)?;

        // The digits as one integer, and the power of ten it is off by.
        let digits = format!("{whole}{fraction}");
        let digits = digits.trim_start_matches('0');
        let mut exponent = exponent - fraction.len() as i32 + 9;
        // More digits than this are above the highest value anyway, or below
        // the precision.
        let (digits, cut) = digits.split_at(digits.len().min(27));
        exponent += cut.len() as i32;
        let mut nanos: i128 = if digits.is_empty() {
            0
        } else {
            digits.parse().map_err(|_| NOT_A_QUANTITY)?
        };
        let mut rest = cut.bytes().any(|digit| digit != b'0');
        // The highest value is 2^63 - 1; what is above becomes that.
        let highest = i128::from(i64::MAX) * NANO;
        nanos = nanos.saturating_mul(factor).min(highest * NANO);
        while exponent > 0 && nanos != 0 && nanos < highest {
            nanos *= 10;
            exponent -= 1;
        }
        while exponent < 0 && nanos != 0 {
            rest |= nanos % 10 != 0;
            nanos /= 10;
            exponent += 1;
        }
        // Rounded away from zero: a little is not nothing.
        nanos = (nanos + i128::from(rest)).min(highest);
        Ok(Self {
            nanos: if negative { -nanos } else { nanos },
            format,
        })
    }

    /// The same, rounded up to a thousandth, as the amounts of a resource are
    /// (`SetDefaults_ResourceList`).
    pub fn round_up_to_milli(mut self) -> Self {
        let rest = self.nanos.rem_euclid(NANO / 1000);
        if rest != 0 {
            self.nanos += NANO / 1000 - rest;
        }
        self
    }

    pub fn is_negative(&self) -> bool {
        self.nanos < 0
    }

    pub fn is_zero(&self) -> bool {
        self.nanos == 0
    }

    pub fn is_whole(&self) -> bool {
        self.nanos % NANO == 0
    }

    pub fn plus(self, other: Self) -> Self {
        Self {
            nanos: self.nanos + other.nanos,
            ..self
        }
    }
}

/// What a suffix stands for: the format, a factor and a power of ten.
fn scale(suffix: &str) -> Option<(Format, i128, i32)> {
    if let Some(power) = BINARY.iter().position(|s| *s == suffix) {
        return Some((Format::Binary, 1 << (10 * (power + 1)), 0));
    }
    if let Some((_, exponent)) = DECIMAL.iter().find(|(s, _)| *s == suffix) {
        return Some((Format::Decimal, 1, *exponent));
    }
    let exponent = suffix.strip_prefix(['e', 'E'])?;
    if exponent.is_empty() || exponent.len() > 9 {
        return None;
    }
    Some((Format::Exponent, 1, exponent.parse().ok()?))
}

impl std::fmt::Display for Quantity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.nanos == 0 {
            return f.write_str("0");
        }
        let whole = self.nanos / NANO;
        if self.format == Format::Binary && self.is_whole() && whole.abs() >= 1024 {
            let (mut value, mut power) = (whole, 0);
            while value % 1024 == 0 && power < BINARY.len() {
                value /= 1024;
                power += 1;
            }
            let suffix = if power == 0 { "" } else { BINARY[power - 1] };
            return write!(f, "{value}{suffix}");
        }
        let (mut value, mut exponent) = (self.nanos, 0);
        while value % 1000 == 0 && exponent + 1 < DECIMAL.len() {
            value /= 1000;
            exponent += 1;
        }
        match (self.format, DECIMAL[exponent]) {
            (Format::Exponent, (_, power)) if power != 0 => write!(f, "{value}e{power}"),
            (_, (suffix, _)) => write!(f, "{value}{suffix}"),
        }
    }
}

impl PartialEq for Quantity {
    fn eq(&self, other: &Self) -> bool {
        self.nanos == other.nanos
    }
}

impl PartialOrd for Quantity {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.nanos.partial_cmp(&other.nanos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `quantity_test.go`: `TestQuantityParse`, `TestQuantityString` and
    /// `TestQuantityParseEmit`.
    #[test]
    fn quantities_are_written_in_one_form() {
        for (sent, written) in [
            ("0", "0"),
            ("0n", "0"),
            ("0Mi", "0"),
            ("0e3", "0"),
            ("1", "1"),
            ("1024", "1024"),
            ("1000", "1k"),
            ("1000m", "1"),
            ("1500m", "1500m"),
            ("1.5", "1500m"),
            ("0.5", "500m"),
            (".5", "500m"),
            ("5.", "5"),
            ("+100", "100"),
            ("-100m", "-100m"),
            ("1024Ki", "1Mi"),
            ("1024Mi", "1Gi"),
            ("1Ki", "1Ki"),
            ("0.5Ki", "512"),
            ("1.5Gi", "1536Mi"),
            ("0.5Mi", "512Ki"),
            ("1e3", "1e3"),
            ("1E6", "1e6"),
            ("1e9", "1e9"),
            ("1e-3", "1e-3"),
            ("1000000", "1M"),
            ("1E", "1E"),
            ("100000k", "100M"),
            ("0.0000000001", "1n"),
            ("1.0000000001", "1000000001n"),
            ("9223372036854775807", "9223372036854775807"),
            ("9999999999999999999999999", "9223372036854775807"),
        ] {
            assert_eq!(
                Quantity::parse(sent).unwrap().to_string(),
                written,
                "{sent}"
            );
            let again = Quantity::parse(written).unwrap().to_string();
            assert_eq!(again, written, "written again");
        }
    }

    #[test]
    fn what_is_no_quantity() {
        for sent in [
            "", "lots", "1.1.1", "1+1", ".", "1i", "1mi", "1 Gi", "-", "1K", "1ee3", "--1",
        ] {
            assert!(Quantity::parse(sent).is_err(), "{sent}");
        }
    }

    #[test]
    fn quantities_are_compared_by_their_value() {
        let q = |text| Quantity::parse(text).unwrap();
        assert!(q("1Gi") > q("1G"));
        assert!(q("1000m") == q("1"));
        assert_eq!(q("0.0001").round_up_to_milli().to_string(), "1m");
        assert_eq!(q("100Mi").plus(q("28Mi")).to_string(), "128Mi");
    }
}
