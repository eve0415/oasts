//! ECMAScript-compatible decimal rendering used by enum-name allocation.

use serde_json::{Number, Value};

/// The number's value as a finite binary64, or `None` when it does not fit — a non-numeric-precision
/// literal, or one whose magnitude overflows f64 (serde returns `None`, never `Some(inf)`). `None` is
/// the "outside the binary64 domain" predicate that number diagnostics and finite-value handling share.
#[must_use]
pub fn finite_binary64(number: &Number) -> Option<f64> {
    number.as_f64().filter(|value| value.is_finite())
}

/// First number in the value tree (depth-first, source order) that does not fit binary64.
#[must_use]
pub fn first_number_outside_binary64(value: &Value) -> Option<&Number> {
    match value {
        Value::Number(number) if finite_binary64(number).is_none() => Some(number),
        Value::Array(values) => values.iter().find_map(first_number_outside_binary64),
        Value::Object(values) => values.values().find_map(first_number_outside_binary64),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
    }
}

/// Renders a finite binary64 value using ECMAScript's decimal/exponent cutovers.
///
/// Ryū supplies the shortest round-tripping digits. This function only changes
/// their layout: decimal notation is used for `1e-6 <= abs(value) < 1e21`, and
/// exponent notation with a lowercase `e` and explicit sign is used otherwise.
#[must_use]
pub fn render_number(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    debug_assert!(value.is_finite());

    let negative = value.is_sign_negative();
    let absolute = value.abs();
    let mut buffer = ryu::Buffer::new();
    let raw = buffer.format_finite(absolute);
    let parts = DecimalParts::parse(raw);
    let body = if (1e-6..1e21).contains(&absolute) {
        parts.decimal()
    } else {
        parts.scientific()
    };
    if negative { format!("-{body}") } else { body }
}

/// Renders a JSON number as the string a JavaScript `number` would print: the shortest ECMAScript
/// decimal when the value is a finite f64, otherwise the preserved source literal. Both an emitted
/// comparison and its message reproduce the schema's literal without an f64 round-trip surprise, and
/// a non-finite or arbitrary-precision number keeps serde's literal so no precision is lost.
#[must_use]
pub fn render_number_value(number: &Number) -> String {
    number
        .as_f64()
        .filter(|value| value.is_finite())
        .map_or_else(|| number.to_string(), render_number)
}

/// The exact decimal digits of a JSON number that is an integer within int64 magnitude (at most 19
/// digits), read from its source text so a bound past 2^53 keeps every digit. `None` for a fraction
/// or a magnitude beyond 19 digits; callers then compare through the binary64 value, which is exact
/// for the int64 values a comparison can meet.
#[must_use]
pub fn int64_bound_digits(number: &Number) -> Option<String> {
    let raw = number.to_string();
    let (negative, unsigned) = raw
        .strip_prefix('-')
        .map_or((false, raw.as_str()), |rest| (true, rest));
    let parts = DecimalParts::parse(unsigned);
    let significant = parts.digits.trim_start_matches('0');
    if significant.is_empty() {
        return Some("0".to_owned());
    }
    let leading = i64::try_from(parts.digits.len() - significant.len()).ok()?;
    let integer_length = usize::try_from(i64::from(parts.point) - leading).ok()?;
    if integer_length == 0 || integer_length > 19 {
        return None;
    }
    let mut digits = if integer_length >= significant.len() {
        format!(
            "{significant}{}",
            "0".repeat(integer_length - significant.len())
        )
    } else {
        let (integer, fraction) = significant.split_at(integer_length);
        if fraction.bytes().any(|digit| digit != b'0') {
            return None;
        }
        integer.to_owned()
    };
    if negative {
        digits.insert(0, '-');
    }
    Some(digits)
}

struct DecimalParts {
    digits: String,
    point: i32,
}

impl DecimalParts {
    fn parse(raw: &str) -> Self {
        let (mantissa, exponent) =
            raw.split_once(['e', 'E'])
                .map_or((raw, 0), |(mantissa, exponent)| {
                    let saturated = if exponent.starts_with('-') {
                        i32::MIN
                    } else {
                        i32::MAX
                    };
                    (mantissa, exponent.parse::<i32>().unwrap_or(saturated))
                });
        let decimal_index = mantissa.find('.').unwrap_or(mantissa.len());
        let digits = mantissa
            .chars()
            .filter(|character| *character != '.')
            .collect();
        let point = i32::try_from(decimal_index)
            .unwrap_or(i32::MAX)
            .saturating_add(exponent);
        Self { digits, point }
    }

    fn decimal(&self) -> String {
        let mut rendered = if self.point <= 0 {
            let zeros = usize::try_from(-self.point).unwrap_or(usize::MAX);
            format!("0.{}{}", "0".repeat(zeros), self.digits)
        } else {
            let point = usize::try_from(self.point).unwrap_or(usize::MAX);
            if point >= self.digits.len() {
                format!("{}{}", self.digits, "0".repeat(point - self.digits.len()))
            } else {
                format!("{}.{}", &self.digits[..point], &self.digits[point..])
            }
        };
        if rendered.contains('.') {
            while rendered.ends_with('0') {
                rendered.pop();
            }
            if rendered.ends_with('.') {
                rendered.pop();
            }
        }
        rendered
    }

    fn scientific(&self) -> String {
        let first_nonzero = self
            .digits
            .bytes()
            .position(|digit| digit != b'0')
            .unwrap_or(0);
        let mut significant = self.digits[first_nonzero..].to_owned();
        while significant.len() > 1 && significant.ends_with('0') {
            significant.pop();
        }
        let exponent = self
            .point
            .saturating_sub(i32::try_from(first_nonzero).unwrap_or(i32::MAX))
            .saturating_sub(1);
        let (first, rest) = significant.split_at(1);
        let mantissa = if rest.is_empty() {
            first.to_owned()
        } else {
            format!("{first}.{rest}")
        };
        format!("{mantissa}e{exponent:+}")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{DecimalParts, first_number_outside_binary64, int64_bound_digits, render_number};

    #[test]
    fn finds_first_number_outside_binary64_in_value_trees() {
        let scalar = serde_json::from_str::<Value>("1e999").expect("outside binary64 number");
        assert_eq!(
            first_number_outside_binary64(&scalar).map(ToString::to_string),
            Some("1e+999".to_owned())
        );

        let nested_array = serde_json::from_str::<Value>(r#"[1,[2,1e999],1e1000]"#)
            .expect("nested outside binary64 numbers");
        assert_eq!(
            first_number_outside_binary64(&nested_array).map(ToString::to_string),
            Some("1e+999".to_owned())
        );

        let object = serde_json::from_str::<Value>(r#"{"safe":1,"hit":1e999}"#)
            .expect("object outside binary64 number");
        assert_eq!(
            first_number_outside_binary64(&object).map(ToString::to_string),
            Some("1e+999".to_owned())
        );
        assert_eq!(
            first_number_outside_binary64(&json!({ "safe": [null, true, "1e999", 1.5] })),
            None
        );
    }

    #[test]
    fn matches_node_string_boundary_vectors() {
        // These expected strings were verified against Node's `String(value)`.
        let vectors = [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-1.5, "-1.5"),
            (1e21, "1e+21"),
            (0.000_001, "0.000001"),
            (0.000_000_1, "1e-7"),
            (123_456_789_012_345_680_000.0, "123456789012345680000"),
            (9_007_199_254_740_991.0, "9007199254740991"),
            (1e-7, "1e-7"),
            (5e-324, "5e-324"),
            (1.797_693_134_862_315_7e308, "1.7976931348623157e+308"),
        ];
        for (value, expected) in vectors {
            assert_eq!(render_number(value), expected, "{value:?}");
        }
    }

    #[test]
    fn scientific_rendering_trims_trailing_zeroes() {
        let parts = DecimalParts {
            digits: "1200".to_owned(),
            point: 9,
        };
        assert_eq!(parts.scientific(), "1.2e+8");
    }

    #[test]
    fn int64_bound_digits_keeps_every_digit_of_an_integral_literal() {
        let vectors = [
            ("9007199254740993", Some("9007199254740993")),
            ("-9223372036854775808", Some("-9223372036854775808")),
            ("9007199254740993.0", Some("9007199254740993")),
            ("90071992547409930e-1", Some("9007199254740993")),
            ("1e3", Some("1000")),
            ("5.0", Some("5")),
            ("0", Some("0")),
            ("-0.0", Some("0")),
            ("0e5", Some("0")),
            ("9999999999999999999", Some("9999999999999999999")),
            ("10000000000000000000", None),
            ("1e19", None),
            ("1e999", None),
            ("1e99999999999", None),
            ("1e-99999999999", None),
            ("1.5", None),
            ("9007199254740993.5", None),
            ("0.5", None),
            ("1e-3", None),
        ];
        for (raw, expected) in vectors {
            let number = serde_json::from_str::<Value>(raw).expect("number literal");
            let Value::Number(number) = number else {
                unreachable!("{raw} is a number")
            };
            assert_eq!(int64_bound_digits(&number).as_deref(), expected, "{raw}");
        }
    }
}
