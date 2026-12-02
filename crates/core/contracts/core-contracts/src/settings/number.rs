use num_bigint::BigInt;
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use serde_json::value::RawValue;
use std::cmp::{Ordering, Reverse};

/// Keeps the original JSON spelling for serialization and compares finite decimal values exactly.
#[derive(Clone, Debug, Serialize)]
#[serde(transparent)]
pub struct SettingsNumber(pub(super) Box<RawValue>);

impl<'de> Deserialize<'de> for SettingsNumber {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(input)?;
        match raw.get().as_bytes()[0] {
            b'-' | b'0'..=b'9' => Ok(Self(raw)),
            _ => Err(D::Error::custom("expected a JSON number")),
        }
    }
}

impl SettingsNumber {
    pub fn as_str(&self) -> &str {
        self.0.get()
    }

    pub(super) fn from_f64(value: f64) -> Option<Self> {
        let number = serde_json::Number::from_f64(value)?;
        Some(Self(
            serde_json::value::to_raw_value(&number).expect("finite JSON number"),
        ))
    }

    fn decimal(&self) -> Decimal {
        let token = self.as_str();
        let unsigned = token.strip_prefix('-').unwrap_or(token);
        let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
        let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let digits = format!("{integer}{fraction}");
        let significant = digits.trim_start_matches('0');
        if significant.is_empty() {
            return Decimal::Zero;
        }
        let leading = digits.len() - significant.len();
        let exponent: BigInt = exponent.parse().expect("validated JSON exponent");
        let magnitude = Magnitude {
            exponent: exponent + integer.len() - leading - 1,
            digits: significant.trim_end_matches('0').to_owned(),
        };
        if token.starts_with('-') {
            Decimal::Negative(Reverse(magnitude))
        } else {
            Decimal::Positive(magnitude)
        }
    }

    pub(super) fn is_integer(&self) -> bool {
        match self.decimal() {
            Decimal::Zero => true,
            Decimal::Negative(Reverse(m)) | Decimal::Positive(m) => {
                m.exponent >= BigInt::from(m.digits.len() - 1)
            }
        }
    }

    /// Stable decimal representation used for settings hashes; large exponents stay in scientific notation.
    pub fn canonical(&self) -> String {
        let (negative, magnitude) = match self.decimal() {
            Decimal::Zero => return "0".into(),
            Decimal::Positive(magnitude) => (false, magnitude),
            Decimal::Negative(Reverse(magnitude)) => (true, magnitude),
        };
        let mut out = if negative {
            "-".to_owned()
        } else {
            String::new()
        };
        let digits = magnitude.digits;
        if let Ok(k @ -6..=20) = i32::try_from(&magnitude.exponent) {
            let point = k + 1;
            if point <= 0 {
                out.push_str("0.");
                out.extend(std::iter::repeat_n('0', (-point) as usize));
                out.push_str(&digits);
            } else {
                let point = point as usize;
                let split = point.min(digits.len());
                out.push_str(&digits[..split]);
                if split < digits.len() {
                    out.push('.');
                    out.push_str(&digits[split..]);
                } else {
                    out.extend(std::iter::repeat_n('0', point - split));
                }
            }
        } else {
            out.push_str(&digits[..1]);
            if digits.len() > 1 {
                out.push('.');
                out.push_str(&digits[1..]);
            }
            out.push('e');
            out.push_str(&magnitude.exponent.to_string());
        }
        out
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Magnitude {
    // Position of the most significant nonzero digit, with no expansion of the exponent.
    exponent: BigInt,
    digits: String,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Decimal {
    Negative(Reverse<Magnitude>),
    Zero,
    Positive(Magnitude),
}

impl Ord for SettingsNumber {
    fn cmp(&self, other: &Self) -> Ordering {
        if self.as_str() == other.as_str() {
            Ordering::Equal
        } else {
            self.decimal().cmp(&other.decimal())
        }
    }
}
impl PartialOrd for SettingsNumber {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for SettingsNumber {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for SettingsNumber {}
