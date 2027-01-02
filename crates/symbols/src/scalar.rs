//! Decoding target bytes as numbers, and numbers as target bytes.

use crate::expr::Place;
use crate::types::{BaseEncoding, BitField, TypeKind};
use crate::SymbolDb;

/// A computed value in an expression.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Number {
    Int(i128),
    Float(f64),
}

impl Number {
    pub fn is_true(self) -> bool {
        match self {
            Number::Int(value) => value != 0,
            Number::Float(value) => value != 0.0,
        }
    }

    pub fn as_f64(self) -> f64 {
        match self {
            Number::Int(value) => value as f64,
            Number::Float(value) => value,
        }
    }

    /// Canonical `(raw_hex, size_bytes, scalar_kind)` metadata for computed values.
    pub fn display_meta(self) -> (String, u32, &'static str) {
        match self {
            Number::Int(n) => {
                let fits_u32 = n >= i128::from(i32::MIN) && n <= i128::from(u32::MAX);
                let raw = if fits_u32 {
                    format!("{:#010x}", n as u32)
                } else {
                    format!("{:#018x}", n as u64)
                };
                (
                    raw,
                    if fits_u32 { 4 } else { 8 },
                    if n < 0 { "signed" } else { "unsigned" },
                )
            }
            Number::Float(f) => (format!("{:#018x}", f.to_bits()), 8, "float"),
        }
    }
}

impl std::fmt::Display for Number {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Number::Int(value) => write!(out, "{value}"),
            Number::Float(value) => write!(out, "{value}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScalarKind {
    Unsigned,
    Signed,
    Float,
}

/// How to decode one scalar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scalar {
    pub kind: ScalarKind,
    pub size: u32,
    pub bits: Option<BitField>,
}

pub fn little_endian(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .take(8)
        .rev()
        .fold(0, |value, byte| (value << 8) | u64::from(*byte))
}

pub(crate) fn sign_extend(value: u64, bits: u32) -> i64 {
    if bits == 0 || bits >= 64 {
        return value as i64;
    }
    let shift = 64 - bits;
    ((value << shift) as i64) >> shift
}

impl SymbolDb {
    pub(crate) fn enum_is_unsigned(
        &self,
        underlying: Option<crate::types::TypeRef>,
        unsigned: bool,
    ) -> bool {
        unsigned
            || underlying
                .and_then(|ty| self.strip(ty).ok())
                .is_some_and(|(_, ty)| {
                    matches!(
                        ty.kind,
                        TypeKind::Base(BaseEncoding::Unsigned | BaseEncoding::UnsignedChar)
                    )
                })
    }
}

impl Scalar {
    /// Decoding for `place`, or None if it is not a scalar.
    pub fn of(db: &SymbolDb, place: &Place) -> Option<Self> {
        let (_, info) = db.strip(place.ty).ok()?;
        let kind = match &info.kind {
            TypeKind::Base(BaseEncoding::Float) => ScalarKind::Float,
            TypeKind::Base(BaseEncoding::Signed | BaseEncoding::SignedChar) => ScalarKind::Signed,
            TypeKind::Base(_) | TypeKind::Pointer(_) => ScalarKind::Unsigned,
            TypeKind::Enum {
                underlying,
                unsigned,
                ..
            } => {
                if db.enum_is_unsigned(*underlying, *unsigned) {
                    ScalarKind::Unsigned
                } else {
                    ScalarKind::Signed
                }
            }
            _ => return None,
        };
        let size = db.place_size(place).ok()? as u32;
        (1..=8).contains(&size).then_some(Self {
            kind,
            size,
            bits: place.bits,
        })
    }

    pub fn decode(&self, bytes: &[u8]) -> f64 {
        let raw = little_endian(&bytes[..self.size as usize]);
        if let Some(bits) = self.bits {
            let mut value = raw >> bits.bit_offset;
            if bits.bit_size < 64 {
                value &= (1u64 << bits.bit_size) - 1;
            }
            return match self.kind {
                ScalarKind::Signed => sign_extend(value, bits.bit_size) as f64,
                _ => value as f64,
            };
        }
        match (self.kind, self.size) {
            (ScalarKind::Float, 4) => f64::from(f32::from_bits(raw as u32)),
            (ScalarKind::Float, 8) => f64::from_bits(raw),
            (ScalarKind::Signed, size) => sign_extend(raw, size * 8) as f64,
            _ => raw as f64,
        }
    }

    /// Like [`Self::decode`], keeping every bit of a 64-bit integer.
    pub fn number(&self, bytes: &[u8]) -> Number {
        if self.kind == ScalarKind::Float && self.bits.is_none() {
            return Number::Float(self.decode(bytes));
        }
        let raw = little_endian(&bytes[..self.size as usize]);
        let (value, width) = match self.bits {
            Some(bits) if bits.bit_size < 64 => (
                (raw >> bits.bit_offset) & ((1u64 << bits.bit_size) - 1),
                bits.bit_size,
            ),
            _ => (raw, self.size * 8),
        };
        Number::Int(match self.kind {
            ScalarKind::Signed => i128::from(sign_extend(value, width)),
            _ => i128::from(value),
        })
    }

    /// Bytes to store for `text`: decimal/hex/binary numbers (with optional `_`
    /// separators), `true`/`false`, or single-byte character literals `'A'`.
    pub fn encode(&self, text: &str) -> Result<u64, String> {
        let text = text.trim();
        let bad = || format!("{text:?} is not a valid value");
        if self.kind == ScalarKind::Float {
            let cleaned = strip_numeric_separators(text).ok_or_else(bad)?;
            let value: f64 = cleaned.parse().map_err(|_| bad())?;
            return Ok(if self.size == 4 {
                u64::from((value as f32).to_bits())
            } else {
                value.to_bits()
            });
        }
        match text {
            "true" => return Ok(1),
            "false" => return Ok(0),
            _ => {}
        }
        let width = self.bits.map_or(self.size * 8, |bits| bits.bit_size);
        if width == 0 || width > 64 {
            return Err(format!("unsupported scalar width {width}"));
        }
        let parsed = if let Some(ch) = parse_char_literal(text) {
            if width < 8 && u32::from(ch) >= (1u32 << width) {
                return Err(format!("{text} does not fit in {width} bits"));
            }
            i128::from(ch)
        } else {
            let cleaned = strip_numeric_separators(text).ok_or_else(bad)?;
            match cleaned
                .strip_prefix("0x")
                .or_else(|| cleaned.strip_prefix("0X"))
            {
                Some(hex) => i128::from_str_radix(hex, 16),
                None => match cleaned
                    .strip_prefix("0b")
                    .or_else(|| cleaned.strip_prefix("0B"))
                {
                    Some(bin) => i128::from_str_radix(bin, 2),
                    None => cleaned.parse::<i128>(),
                },
            }
            .map_err(|_| bad())?
        };
        self.encode_int(parsed, text)
    }

    /// Range-check an integer value and mask it to the scalar's bit width.
    pub fn encode_int(&self, parsed: i128, label: &str) -> Result<u64, String> {
        let width = self.bits.map_or(self.size * 8, |bits| bits.bit_size);
        if width == 0 || width > 64 {
            return Err(format!("unsupported scalar width {width}"));
        }
        let (low, high) = match self.kind {
            ScalarKind::Signed => (-(1i128 << (width - 1)), (1i128 << width) - 1),
            _ => (0, (1i128 << width) - 1),
        };
        if parsed < low || parsed > high {
            return Err(format!("{label} does not fit in {width} bits"));
        }
        Ok(parsed as u64 & (u64::MAX >> (64 - width)))
    }
}

fn strip_numeric_separators(text: &str) -> Option<String> {
    if text.is_empty() || text.starts_with('_') || text.ends_with('_') || text.contains("__") {
        return None;
    }
    Some(text.replace('_', ""))
}

fn parse_char_literal(text: &str) -> Option<u8> {
    let inner = text.strip_prefix('\'')?.strip_suffix('\'')?;
    if let Some(esc) = inner.strip_prefix('\\') {
        return match esc {
            "n" => Some(b'\n'),
            "r" => Some(b'\r'),
            "t" => Some(b'\t'),
            "0" => Some(b'\0'),
            "\\" => Some(b'\\'),
            "'" => Some(b'\''),
            "\"" => Some(b'"'),
            _ => esc
                .strip_prefix('x')
                .filter(|hex| hex.len() == 2)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok()),
        };
    }
    let mut chars = inner.chars();
    let ch = chars.next()?;
    (chars.next().is_none() && u32::from(ch) <= 0xFF).then_some(ch as u8)
}

impl Scalar {
    /// Formats raw little-endian bytes for this scalar or bit-field as lowercase `0x...` hex.
    pub fn raw_hex(self, bytes: &[u8]) -> String {
        let raw = little_endian(bytes);
        let (bits_val, hex_digits) = match self.bits {
            Some(bits) => {
                let shifted = raw.checked_shr(bits.bit_offset).unwrap_or(0);
                let masked = if bits.bit_size < 64 {
                    shifted & ((1u64 << bits.bit_size) - 1)
                } else {
                    shifted
                };
                (masked, (bits.bit_size as usize).div_ceil(4).max(1))
            }
            None => (raw, (self.size as usize * 2).max(1)),
        };
        format!("0x{bits_val:0width$x}", width = hex_digits)
    }

    /// Reads target bytes for `place` and formats them as lowercase `0x...` hex.
    pub fn read_raw_hex(
        self,
        place: &Place,
        memory: &mut dyn crate::MemoryReader,
    ) -> Option<String> {
        let mut buf = [0u8; 8];
        let len = (self.size as usize).min(buf.len());
        memory.read(place.addr, &mut buf[..len]).ok()?;
        Some(self.raw_hex(&buf[..len]))
    }
}

/// Formats the bit-field span of `place` (e.g. `[3]` or `[7:4]`), if any.
pub fn format_bit_range(place: &Place) -> Option<String> {
    place.bits.map(|bits| {
        if bits.bit_size <= 1 {
            format!("[{}]", bits.bit_offset)
        } else {
            format!(
                "[{}:{}]",
                bits.bit_offset + bits.bit_size - 1,
                bits.bit_offset
            )
        }
    })
}

/// Resolves both scalar decoding rules and display classification tag for `place`.
pub fn classify_scalar(db: &SymbolDb, place: &Place) -> Option<(Scalar, &'static str)> {
    let scalar = Scalar::of(db, place)?;
    let (_, info) = db.strip(place.ty).ok()?;
    let kind = match &info.kind {
        TypeKind::Base(BaseEncoding::Bool) => "bool",
        TypeKind::Base(BaseEncoding::Float) => "float",
        TypeKind::Pointer(_) | TypeKind::Reference(_) => "pointer",
        TypeKind::Enum { .. } => "enum",
        TypeKind::Base(BaseEncoding::Signed | BaseEncoding::SignedChar) => "signed",
        _ => "unsigned",
    };
    Some((scalar, kind))
}

/// Returns the display classification tag (`bool`, `float`, `pointer`, `enum`,
/// `signed`, `unsigned`) when `place` is a scalar.
pub fn classify_scalar_kind(db: &SymbolDb, place: &Place) -> Option<&'static str> {
    classify_scalar(db, place).map(|(_, kind)| kind)
}

/// Parses a `0x...` / `0X...` hexadecimal 32-bit target address.
pub fn parse_hex_addr(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    let digits = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))?;
    u32::from_str_radix(digits, 16).ok()
}

/// Parses a decimal, `0x` hex, or `0b` binary integer fitting within `width` bytes (1..=8).
pub fn parse_raw_int(text: &str, width: usize) -> Result<u64, String> {
    if !(1..=8).contains(&width) {
        return Err(format!("unsupported width {width}; expected 1 to 8 bytes"));
    }
    let s = text.trim();
    let val: i128 = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        i128::from_str_radix(hex, 16).map_err(|_| format!("invalid hex value {text:?}"))?
    } else if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        i128::from_str_radix(bin, 2).map_err(|_| format!("invalid binary value {text:?}"))?
    } else {
        s.parse::<i128>()
            .map_err(|_| format!("invalid integer value {text:?}"))?
    };
    let bits = (width as u32) * 8;
    let max_u = (1i128 << bits) - 1;
    let min_s = -(1i128 << (bits - 1));
    if val < min_s || val > max_u {
        return Err(format!("{text} does not fit in {bits} bits"));
    }
    let mask = u64::MAX >> (64 - bits);
    Ok((val as u64) & mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar(kind: ScalarKind, size: u32) -> Scalar {
        Scalar {
            kind,
            size,
            bits: None,
        }
    }

    #[test]
    fn encodes_binary_underscores_and_char_literals() {
        let u8s = scalar(ScalarKind::Unsigned, 1);
        assert_eq!(u8s.encode("0b1010_0101"), Ok(0b1010_0101));
        assert_eq!(u8s.encode("0B1111"), Ok(0b1111));
        assert_eq!(u8s.encode("'A'"), Ok(65));
        assert_eq!(u8s.encode("'\\n'"), Ok(10));
        assert_eq!(u8s.encode("'\\x7f'"), Ok(0x7F));
        assert!(u8s.encode("_12").is_err());

        let u32s = scalar(ScalarKind::Unsigned, 4);
        assert_eq!(u32s.encode("1_000_000"), Ok(1_000_000));
        assert_eq!(u32s.encode("0xFF00_1234"), Ok(0xFF00_1234));

        let f32s = scalar(ScalarKind::Float, 4);
        assert_eq!(f32s.encode("1_234.5"), Ok(u64::from(1234.5f32.to_bits())));
    }

    #[test]
    fn formats_raw_hex_and_parses_hex_addr_and_raw_int_safely() {
        let u16s = scalar(ScalarKind::Unsigned, 2);
        assert_eq!(u16s.raw_hex(&0x002au16.to_le_bytes()), "0x002a");
        let bf = Scalar {
            kind: ScalarKind::Unsigned,
            size: 4,
            bits: Some(BitField {
                bit_offset: 4,
                bit_size: 4,
            }),
        };
        assert_eq!(bf.raw_hex(&0x0000_00a0u32.to_le_bytes()), "0xa");
        let bf5 = Scalar {
            kind: ScalarKind::Unsigned,
            size: 4,
            bits: Some(BitField {
                bit_offset: 4,
                bit_size: 5,
            }),
        };
        assert_eq!(bf5.raw_hex(&0x0000_0050u32.to_le_bytes()), "0x05");

        assert_eq!(parse_hex_addr("0x20000000"), Some(0x2000_0000));
        assert_eq!(parse_hex_addr("0X10"), Some(0x10));
        assert_eq!(parse_hex_addr("1234"), None);

        assert_eq!(parse_raw_int("0xff", 1), Ok(255));
        assert_eq!(parse_raw_int("-1", 1), Ok(255));
        assert!(parse_raw_int("256", 1).is_err());
        assert_eq!(parse_raw_int("0b1010", 2), Ok(10));
        assert_eq!(parse_raw_int("-1", 8), Ok(u64::MAX));
        assert_eq!(parse_raw_int("0xffffffffffffffff", 8), Ok(u64::MAX));
        assert!(parse_raw_int("1", 0).is_err());
        assert!(parse_raw_int("1", 9).is_err());
    }
}
