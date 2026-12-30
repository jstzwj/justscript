//! ECMAScript strings are sequences of UTF-16 code units, including lone
//! surrogates. Rust `String` cannot represent those values, so syntax and
//! runtime share this exact representation from lexing onward.

use std::fmt;
use std::ops::Deref;

#[derive(Clone, Default, Eq, Hash, PartialEq)]
pub struct Utf16String {
    code_units: Vec<u16>,
    utf8_lossy: String,
}

impl Utf16String {
    pub fn new(value: impl Into<String>) -> Utf16String {
        let utf8 = value.into();
        let code_units = utf8.encode_utf16().collect();
        Utf16String {
            code_units,
            utf8_lossy: utf8,
        }
    }

    pub fn from_code_units(code_units: Vec<u16>) -> Utf16String {
        let utf8_lossy = String::from_utf16_lossy(&code_units);
        Utf16String {
            code_units,
            utf8_lossy,
        }
    }

    /// 消耗式取出 code units(零拷贝移交所有权;utf8 视图随之丢弃)。
    /// codegen 边界把 parser 产物转成运行期 `JsString` 时使用。
    pub fn into_code_units(self) -> Vec<u16> {
        self.code_units
    }

    /// Lossy UTF-8 view for host APIs, diagnostics, and identifiers. Runtime
    /// string semantics must use `code_units()` instead.
    pub fn as_str(&self) -> &str {
        &self.utf8_lossy
    }

    pub fn code_units(&self) -> &[u16] {
        &self.code_units
    }

    pub fn len(&self) -> usize {
        self.code_units.len()
    }

    pub fn is_empty(&self) -> bool {
        self.code_units.is_empty()
    }

    /// Lossless scalar text for the RegExp grammar parsers. Valid surrogate
    /// pairs become their Unicode scalar; lone surrogates become `\uXXXX`,
    /// which the RegExp parser maps back to its internal code-unit symbol.
    pub fn regexp_pattern_text(&self) -> String {
        let mut result = String::new();
        let mut index = 0;
        while index < self.code_units.len() {
            let unit = self.code_units[index];
            if (0xd800..=0xdbff).contains(&unit)
                && self
                    .code_units
                    .get(index + 1)
                    .is_some_and(|trail| (0xdc00..=0xdfff).contains(trail))
            {
                let trail = self.code_units[index + 1];
                let scalar =
                    0x10000 + ((u32::from(unit) - 0xd800) << 10) + (u32::from(trail) - 0xdc00);
                result.push(char::from_u32(scalar).expect("valid surrogate pair"));
                index += 2;
            } else if (0xd800..=0xdfff).contains(&unit) {
                use std::fmt::Write;
                write!(result, "\\u{unit:04x}").expect("writing to String cannot fail");
                index += 1;
            } else {
                result.push(char::from_u32(u32::from(unit)).expect("BMP scalar"));
                index += 1;
            }
        }
        result
    }
}

impl From<String> for Utf16String {
    fn from(value: String) -> Self {
        Utf16String::new(value)
    }
}

impl From<&str> for Utf16String {
    fn from(value: &str) -> Self {
        Utf16String::new(value)
    }
}

impl From<&String> for Utf16String {
    fn from(value: &String) -> Self {
        Utf16String::new(value.clone())
    }
}

impl From<&Utf16String> for Utf16String {
    fn from(value: &Utf16String) -> Self {
        value.clone()
    }
}

impl Deref for Utf16String {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Utf16String {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Debug for Utf16String {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("Utf16String")
            .field(&self.utf8_lossy)
            .finish()
    }
}

impl fmt::Display for Utf16String {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl PartialEq<str> for Utf16String {
    fn eq(&self, other: &str) -> bool {
        self.code_units.iter().copied().eq(other.encode_utf16())
    }
}

impl PartialEq<&str> for Utf16String {
    fn eq(&self, other: &&str) -> bool {
        self == *other
    }
}

impl PartialEq<String> for Utf16String {
    fn eq(&self, other: &String) -> bool {
        self == other.as_str()
    }
}

// Keep well-formed strings compatible with existing AOT images. Only
// strings containing unpaired surrogates require a code-unit array.
#[cfg(feature = "serde")]
impl serde::Serialize for Utf16String {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.code_units.iter().copied().eq(self.utf8_lossy.encode_utf16()) {
            serializer.serialize_str(&self.utf8_lossy)
        } else {
            self.code_units.serialize(serializer)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Utf16String {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Text {
            Scalar(String),
            Units(Vec<u16>),
        }
        Ok(match Text::deserialize(deserializer)? {
            Text::Scalar(text) => Self::new(text),
            Text::Units(units) => Self::from_code_units(units),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Utf16String;

    #[test]
    fn preserves_lone_surrogates_and_utf16_length() {
        let value = Utf16String::from_code_units(vec![0xd800, 0x0061, 0xdc00]);
        assert_eq!(value.code_units(), &[0xd800, 0x0061, 0xdc00]);
        assert_eq!(value.len(), 3);
        assert_eq!(value.as_str(), "\u{fffd}a\u{fffd}");
    }

    #[test]
    fn regexp_pattern_text_preserves_pairs_and_escapes_lone_surrogates() {
        let value = Utf16String::from_code_units(vec![0xd800, 0x61, 0xd83d, 0xde00, 0xdc00]);
        assert_eq!(value.regexp_pattern_text(), "\\ud800a😀\\udc00");
    }
}
