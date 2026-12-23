// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Quantities (`k8s.io/apimachinery/pkg/api/resource`), exact to a billionth.

use k8s_openapi::apimachinery::pkg::api::resource::Quantity as ApiQuantity;
use std::fmt;
use std::ops::{Add, Sub};

const NANO: i128 = 1_000_000_000;

/// A quantity with the family of suffixes it was written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quantity {
    nanos: i128,
    binary: bool,
}

const DECIMAL: [(&str, i128); 10] = [
    ("E", 1_000_000_000_000_000_000 * NANO),
    ("P", 1_000_000_000_000_000 * NANO),
    ("T", 1_000_000_000_000 * NANO),
    ("G", 1_000_000_000 * NANO),
    ("M", 1_000_000 * NANO),
    ("k", 1_000 * NANO),
    ("", NANO),
    ("m", 1_000_000),
    ("u", 1_000),
    ("n", 1),
];

const BINARY: [(&str, u32); 6] = [
    ("Ei", 60),
    ("Pi", 50),
    ("Ti", 40),
    ("Gi", 30),
    ("Mi", 20),
    ("Ki", 10),
];

fn up(n: i128, d: i128) -> i64 {
    let q = n.div_euclid(d) + i128::from(n.rem_euclid(d) != 0);
    q.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

impl Quantity {
    pub const ZERO: Quantity = Quantity {
        nanos: 0,
        binary: false,
    };

    /// A whole number.
    pub fn of(n: i64) -> Self {
        Quantity {
            nanos: n as i128 * NANO,
            binary: false,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let digits = s
            .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-')))
            .unwrap_or(s.len());
        let (num, suffix) = s.split_at(digits);
        let (scale, binary) = if let Some((_, p)) = BINARY.iter().find(|(n, _)| *n == suffix) {
            (NANO << p, true)
        } else if let Some((_, f)) = DECIMAL.iter().find(|(n, _)| *n == suffix) {
            (*f, false)
        } else {
            let e: i32 = suffix.strip_prefix(['e', 'E'])?.parse().ok()?;
            let f = 10i128.checked_pow(e.unsigned_abs())?;
            (
                if e < 0 {
                    NANO / f
                } else {
                    NANO.checked_mul(f)?
                },
                false,
            )
        };
        let (neg, num) = match num.strip_prefix('-') {
            Some(n) => (true, n),
            None => (false, num.strip_prefix('+').unwrap_or(num)),
        };
        let (int, frac) = num.split_once('.').unwrap_or((num, ""));
        if int.is_empty() && frac.is_empty() {
            return None;
        }
        let whole: i128 = if int.is_empty() { 0 } else { int.parse().ok()? };
        let mut nanos = whole.checked_mul(scale)?;
        if !frac.is_empty() {
            let frac = &frac[..frac.len().min(18)];
            let f: i128 = frac.parse().ok()?;
            let d = 10i128.pow(frac.len() as u32);
            let part = f.checked_mul(scale)?;
            nanos += part / d + i128::from(part % d != 0);
        }
        Some(Quantity {
            nanos: if neg { -nanos } else { nanos },
            binary,
        })
    }

    /// The quantity of an object; what cannot be read counts as nothing.
    pub fn from_api(q: &ApiQuantity) -> Self {
        Self::parse(&q.0).unwrap_or(Self::ZERO)
    }

    /// Whole units, a part of one counts as one.
    pub fn value(&self) -> i64 {
        up(self.nanos, NANO)
    }

    /// Thousandths, a part of one counts as one.
    pub fn milli(&self) -> i64 {
        up(self.nanos, NANO / 1000)
    }

    pub fn is_zero(&self) -> bool {
        self.nanos == 0
    }

    pub fn to_api(self) -> ApiQuantity {
        ApiQuantity(self.to_string())
    }

    pub fn cmp_amount(&self, other: &Self) -> std::cmp::Ordering {
        self.nanos.cmp(&other.nanos)
    }

    fn combine(self, other: Self, nanos: i128) -> Self {
        let binary = if self.is_zero() {
            other.binary
        } else {
            self.binary
        };
        Quantity { nanos, binary }
    }
}

impl Add for Quantity {
    type Output = Quantity;
    fn add(self, o: Self) -> Self {
        self.combine(o, self.nanos + o.nanos)
    }
}

impl Sub for Quantity {
    type Output = Quantity;
    fn sub(self, o: Self) -> Self {
        self.combine(o, self.nanos - o.nanos)
    }
}

impl fmt::Display for Quantity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self.nanos;
        if n == 0 {
            return f.write_str("0");
        }
        if self.binary && n % NANO == 0 {
            let v = n / NANO;
            if v.abs() >= 1024 {
                for (name, p) in BINARY {
                    if v % (1i128 << p) == 0 {
                        return write!(f, "{}{name}", v >> p);
                    }
                }
            }
            return write!(f, "{v}");
        }
        for (name, scale) in DECIMAL {
            if n % scale == 0 {
                return write!(f, "{}{name}", n / scale);
            }
        }
        Ok(())
    }
}
