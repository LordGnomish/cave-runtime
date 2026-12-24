// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Quantities such as `100m`, `1.5Gi` and `1e3`
//! (`apimachinery/pkg/api/resource/quantity.go`).

/// The quantity in thousandths, rounded up as Kubernetes does it. `None` if
/// it is not one.
pub fn milli(text: &str) -> Option<i128> {
    let (negative, rest) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(rest.len());
    let (number, suffix) = rest.split_at(end);
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.len() + fraction.len() == 0 || fraction.contains('.') || number.len() > 30 {
        return None;
    }
    let digits: i128 = format!("{whole}{fraction}").parse().ok()?;
    let mut places = fraction.len() as i32;
    let mut factor: i128 = 1;
    match suffix {
        "" => {}
        "n" => places += 9,
        "u" => places += 6,
        "m" => places += 3,
        "k" => places -= 3,
        "M" => places -= 6,
        "G" => places -= 9,
        "T" => places -= 12,
        "P" => places -= 15,
        "E" => places -= 18,
        "Ki" => factor = 1 << 10,
        "Mi" => factor = 1 << 20,
        "Gi" => factor = 1 << 30,
        "Ti" => factor = 1 << 40,
        "Pi" => factor = 1 << 50,
        "Ei" => factor = 1 << 60,
        _ => {
            let exponent = suffix.strip_prefix(['e', 'E'])?;
            places -= exponent.parse::<i8>().ok()? as i32;
        }
    }
    // In thousandths.
    places -= 3;
    let power = 10i128.checked_pow(places.unsigned_abs())?;
    let scaled = digits.checked_mul(factor)?;
    let size = match places > 0 {
        true => scaled / power + i128::from(scaled % power != 0),
        false => scaled.checked_mul(power)?,
    };
    Some(if negative { -size } else { size })
}

/// The quantity as a whole number, rounded up.
pub fn value(text: &str) -> Option<i64> {
    let milli = milli(text)?;
    let whole = milli.div_euclid(1000) + i128::from(milli.rem_euclid(1000) != 0);
    i64::try_from(whole).ok()
}
