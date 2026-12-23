use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::fmt;
use std::str::FromStr;

/// sRGB color with 8-bit channels and alpha (`0..=255`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    /// Creates an RGBA color from raw 8-bit channels.
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Creates an opaque RGB color.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Composites `self` over an opaque `background` using standard alpha-over blending.
    pub fn over(self, background: Rgba) -> Rgba {
        let a = f32::from(self.a) / 255.0;
        let inv = 1.0 - a;
        let blend = |fg: u8, bg: u8| -> u8 {
            ((f32::from(fg) * a) + (f32::from(bg) * inv))
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Rgba::rgb(
            blend(self.r, background.r),
            blend(self.g, background.g),
            blend(self.b, background.b),
        )
    }

    /// WCAG 2.1 relative luminance in `[0.0, 1.0]`.
    pub fn relative_luminance(self) -> f64 {
        let lin = |c: u8| -> f64 {
            let s = f64::from(c) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    /// WCAG 2.1 contrast ratio against `other` in `[1.0, 21.0]`.
    pub fn contrast_ratio(self, other: Rgba) -> f64 {
        let l1 = self.relative_luminance();
        let l2 = other.relative_luminance();
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Converts to lowercase `#RRGGBB` or `#RRGGBBAA` hex string.
    pub fn to_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }
}

impl FromStr for Rgba {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
        let parse_pair = |idx: usize| -> Result<u8, String> {
            u8::from_str_radix(&hex[idx..idx + 2], 16)
                .map_err(|_| format!("invalid hex color '{raw}'"))
        };
        match hex.len() {
            3 => {
                let nibble = |idx: usize| -> Result<u8, String> {
                    let v = u8::from_str_radix(&hex[idx..idx + 1], 16)
                        .map_err(|_| format!("invalid hex color '{raw}'"))?;
                    Ok(v * 17)
                };
                Ok(Rgba::rgb(nibble(0)?, nibble(1)?, nibble(2)?))
            }
            6 => Ok(Rgba::rgb(parse_pair(0)?, parse_pair(2)?, parse_pair(4)?)),
            8 => Ok(Rgba::new(
                parse_pair(0)?,
                parse_pair(2)?,
                parse_pair(4)?,
                parse_pair(6)?,
            )),
            _ => Err(format!(
                "invalid hex color '{raw}': expected #RGB, #RRGGBB, or #RRGGBBAA"
            )),
        }
    }
}

impl fmt::Display for Rgba {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl Serialize for Rgba {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Rgba {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Rgba::from_str(&s).map_err(de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::Rgba;
    use std::str::FromStr;

    #[test]
    fn parses_hex_formats() {
        assert_eq!(Rgba::from_str("#fff").unwrap(), Rgba::rgb(255, 255, 255));
        assert_eq!(Rgba::from_str("#141518").unwrap(), Rgba::rgb(20, 21, 24));
        assert_eq!(
            Rgba::from_str("#1A1C20CC").unwrap(),
            Rgba::new(26, 28, 32, 204)
        );
    }

    #[test]
    fn black_white_contrast_is_21() {
        let ratio = Rgba::rgb(255, 255, 255).contrast_ratio(Rgba::rgb(0, 0, 0));
        assert!((ratio - 21.0).abs() < 0.01);
    }
}
