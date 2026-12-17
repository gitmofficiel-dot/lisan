use crate::runtime::Value;
use std::iter::Peekable;
use std::str::Chars;

/// تحليل نص بتنسيق JSON إلى قيم لسان
pub fn parse_json(source: &str) -> Result<Value, String> {
    let mut parser = JsonParser::new(source);
    let val = parser.parse_value()?;
    parser.skip_whitespace();
    if parser.chars.peek().is_some() {
        return Err("خطأ في تحليل JSON: رموز إضافية بعد نهاية بنية البيانات".into());
    }
    Ok(val)
}

/// تحويل قيمة لسان إلى نص بتنسيق JSON
pub fn to_json_string(value: &Value) -> Result<String, String> {
    let mut out = String::new();
    serialize_value(value, &mut out)?;
    Ok(out)
}

struct JsonParser<'a> {
    chars: Peekable<Chars<'a>>,
}

impl<'a> JsonParser<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            chars: source.chars().peekable(),
        }
    }

    fn skip_whitespace(&mut self) {
        while let Some(&c) = self.chars.peek() {
            if c.is_whitespace() {
                self.chars.next();
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self) -> Result<Value, String> {
        self.skip_whitespace();
        let &first = self.chars.peek().ok_or_else(|| "خطأ في تحليل JSON: نص فارغ أو غير مكتمل".to_string())?;

        match first {
            '{' => self.parse_object(),
            '[' => self.parse_array(),
            '"' => self.parse_string().map(Value::Text),
            't' => self.parse_literal("true", Value::Bool(true)),
            'f' => self.parse_literal("false", Value::Bool(false)),
            'n' => self.parse_literal("null", Value::Null),
            'ص' => self.parse_literal("صحيح", Value::Bool(true)),
            'خ' => self.parse_literal("خطأ", Value::Bool(false)),
            'ل' => self.parse_literal("لاشيء", Value::Null),
            '-' | '0'..='9' => self.parse_number(),
            other => Err(format!("خطأ في تحليل JSON: رمز غير متوقع '{}'", other)),
        }
    }

    fn parse_literal(&mut self, expected: &str, value: Value) -> Result<Value, String> {
        for ch in expected.chars() {
            match self.chars.next() {
                Some(c) if c == ch => {}
                _ => return Err(format!("خطأ في تحليل JSON: قيمة غير صالحة، متوقع '{}'", expected)),
            }
        }
        Ok(value)
    }

    fn parse_hex_u16(&mut self) -> Result<u16, String> {
        let mut hex = String::with_capacity(4);
        for _ in 0..4 {
            hex.push(self.chars.next().ok_or("رمز Unicode في JSON غير مكتمل")?);
        }
        u16::from_str_radix(&hex, 16).map_err(|_| "رمز Unicode في JSON غير صحيح".to_string())
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.chars.next() != Some('"') {
            return Err("خطأ في تحليل JSON: متوقع علامة اقتباس بداية النص".into());
        }
        let mut s = String::new();
        while let Some(c) = self.chars.next() {
            match c {
                '"' => return Ok(s),
                '\\' => {
                    let esc = self.chars.next().ok_or("خطأ في تحليل JSON: رمز هروب غير مكتمل")?;
                    match esc {
                        '"' => s.push('"'),
                        '\\' => s.push('\\'),
                        '/' => s.push('/'),
                        'b' => s.push('\x08'),
                        'f' => s.push('\x0c'),
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        'u' => {
                            let code = self.parse_hex_u16()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                if self.chars.next() != Some('\\') || self.chars.next() != Some('u') {
                                    return Err("رمز Unicode في JSON غير صالح: زوج بديل غير مكتمل".into());
                                }
                                let low = self.parse_hex_u16()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err("رمز Unicode في JSON غير صالح: بديل منخفض غير صحيح".into());
                                }
                                let combined = 0x10000 + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                let ch = char::from_u32(combined).ok_or("رمز Unicode في JSON غير صالح")?;
                                s.push(ch);
                            } else {
                                let ch = char::from_u32(code as u32).ok_or("رمز Unicode في JSON غير صالح")?;
                                s.push(ch);
                            }
                        }
                        other => return Err(format!("رمز هروب غير معروف '\\{}' في JSON", other)),
                    }
                }
                normal => s.push(normal),
            }
        }
        Err("خطأ في تحليل JSON: نص غير مغلق".into())
    }

    fn parse_number(&mut self) -> Result<Value, String> {
        let mut num_str = String::new();
        while let Some(&c) = self.chars.peek() {
            if c.is_ascii_digit() || c == '.' || c == '-' || c == '+' || c == 'e' || c == 'E' {
                num_str.push(c);
                self.chars.next();
            } else {
                break;
            }
        }
        let n: f64 = num_str.parse().map_err(|_| format!("رقم غير صالح في JSON: '{}'", num_str))?;
        if !n.is_finite() {
            return Err("الرقم في JSON خارج النطاق المسموح".into());
        }
        Ok(Value::Number(n))
    }

    fn parse_array(&mut self) -> Result<Value, String> {
        self.chars.next(); // skip '['
        let mut items = Vec::new();
        self.skip_whitespace();
        if let Some(&']') = self.chars.peek() {
            self.chars.next();
            return Ok(Value::list(items));
        }

        loop {
            let item = self.parse_value()?;
            items.push(item);
            self.skip_whitespace();
            match self.chars.next() {
                Some(',') => self.skip_whitespace(),
                Some(']') => break,
                Some(other) => return Err(format!("خطأ في مصفوفة JSON: متوقع ',' أو ']' ولكن وُجد '{}'", other)),
                None => return Err("خطأ في مصفوفة JSON: مصفوفة غير مغلقة بـ ']'".into()),
            }
        }
        Ok(Value::list(items))
    }

    fn parse_object(&mut self) -> Result<Value, String> {
        self.chars.next(); // skip '{'
        let mut pairs = Vec::new();
        self.skip_whitespace();
        if let Some(&'}') = self.chars.peek() {
            self.chars.next();
            return Ok(Value::map(pairs));
        }

        loop {
            self.skip_whitespace();
            let key = self.parse_string()?;
            self.skip_whitespace();
            match self.chars.next() {
                Some(':') => {}
                Some(other) => return Err(format!("خطأ في كائن JSON: متوقع ':' بعد المفتاح ولكن وُجد '{}'", other)),
                None => return Err("خطأ في كائن JSON: غير مكتمل".into()),
            }
            let val = self.parse_value()?;
            pairs.push((key, val));

            self.skip_whitespace();
            match self.chars.next() {
                Some(',') => self.skip_whitespace(),
                Some('}') => break,
                Some(other) => return Err(format!("خطأ في كائن JSON: متوقع ',' أو '}}' ولكن وُجد '{}'", other)),
                None => return Err("خطأ في كائن JSON: كائن غير مغلق بـ '}}'".into()),
            }
        }
        Ok(Value::map(pairs))
    }
}

fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

fn serialize_object<'a, I>(pairs: I, out: &mut String) -> Result<(), String>
where
    I: Iterator<Item = &'a (String, Value)>,
{
    out.push('{');
    for (i, (key, val)) in pairs.enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write_json_string(key, out);
        out.push_str(": ");
        serialize_value(val, out)?;
    }
    out.push('}');
    Ok(())
}

fn serialize_value(value: &Value, out: &mut String) -> Result<(), String> {
    match value {
        Value::LambdaRef(_) => return Err("لا يمكن ترميز دالة مجهولة إلى JSON".into()),
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => {
            if !n.is_finite() {
                return Err("لا يمكن تحويل قيمة عددية غير منتهية إلى JSON".into());
            }
            if n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 {
                out.push_str(&format!("{}", *n as i64));
            } else {
                out.push_str(&format!("{}", n));
            }
        }
        Value::Text(s) => write_json_string(s, out),
        Value::List(items) => {
            out.push('[');
            let borrowed = items.borrow();
            for (i, item) in borrowed.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                serialize_value(item, out)?;
            }
            out.push(']');
        }
        Value::Tuple(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                serialize_value(item, out)?;
            }
            out.push(']');
        }
        Value::Set(items) => {
            out.push('[');
            let borrowed = items.borrow();
            for (i, item) in borrowed.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                serialize_value(item, out)?;
            }
            out.push(']');
        }
        Value::Map(pairs) => {
            let borrowed = pairs.borrow();
            serialize_object(borrowed.iter(), out)?;
        }
        Value::Instance { fields, .. } => {
            let borrowed = fields.borrow();
            serialize_object(borrowed.iter(), out)?;
        }
        Value::Lambda { .. } => {
            return Err("لا يمكن تحويل دالة مجهولة إلى JSON".into());
        }
        Value::Module { name, .. } => {
            return Err(format!("لا يمكن تحويل الوحدة '{}' إلى JSON", name));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_json_roundtrip_primitives() {
        assert_eq!(parse_json("123.5").unwrap(), Value::Number(123.5));
        assert_eq!(parse_json("\"مرحبا بك\"").unwrap(), Value::Text("مرحبا بك".into()));
        assert_eq!(parse_json("true").unwrap(), Value::Bool(true));
        assert_eq!(parse_json("false").unwrap(), Value::Bool(false));
        assert_eq!(parse_json("null").unwrap(), Value::Null);
    }

    #[test]
    fn test_json_roundtrip_complex() {
        let json = r#"{"اسم": "لسان", "الإصدار": 0.9, "مزايا": ["سريع", "عربي", true], "نشط": true}"#;
        let parsed = parse_json(json).unwrap();
        let serialized = to_json_string(&parsed).unwrap();
        let reparsed = parse_json(&serialized).unwrap();
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn test_json_escapes_all_32_control_chars_in_values_and_keys() {
        let all_controls: String = (0u8..=31u8).map(|b| b as char).collect();

        // Value::Text
        let val = Value::Text(all_controls.clone());
        let json_val = to_json_string(&val).unwrap();
        assert!(json_val.chars().all(|c| (c as u32) >= 0x20));
        assert_eq!(parse_json(&json_val).unwrap(), val);

        // Individual control chars in Value::Text, Value::Map keys, and Value::Instance keys
        for code in 0u8..=31u8 {
            let ch = code as char;
            let key = format!("مفتاح_{}_{}", code, ch);
            let txt = format!("قيمة_{}_{}", code, ch);

            let map_val = Value::map(vec![(key.clone(), Value::Text(txt.clone()))]);
            let map_json = to_json_string(&map_val).unwrap();
            assert!(
                map_json.chars().all(|c| (c as u32) >= 0x20),
                "raw control char {:#04x} leaked in Map JSON: {}",
                code,
                map_json
            );
            assert_eq!(parse_json(&map_json).unwrap(), map_val);

            let inst_val = Value::Instance {
                class_name: "كائن".into(),
                fields: std::rc::Rc::new(std::cell::RefCell::new(vec![(
                    key.clone(),
                    Value::Text(txt.clone()),
                )])),
            };
            let inst_json = to_json_string(&inst_val).unwrap();
            assert!(
                inst_json.chars().all(|c| (c as u32) >= 0x20),
                "raw control char {:#04x} leaked in Instance JSON: {}",
                code,
                inst_json
            );
            assert_eq!(parse_json(&inst_json).unwrap(), map_val);
        }

        // Combined all-32-control-char key in Map and Instance
        let map_all = Value::map(vec![(all_controls.clone(), Value::Text(all_controls.clone()))]);
        let map_all_json = to_json_string(&map_all).unwrap();
        assert!(map_all_json.chars().all(|c| (c as u32) >= 0x20));
        assert_eq!(parse_json(&map_all_json).unwrap(), map_all);

        let inst_all = Value::Instance {
            class_name: "تجربة".into(),
            fields: std::rc::Rc::new(std::cell::RefCell::new(vec![(
                all_controls.clone(),
                Value::Text(all_controls),
            )])),
        };
        let inst_all_json = to_json_string(&inst_all).unwrap();
        assert!(inst_all_json.chars().all(|c| (c as u32) >= 0x20));
        assert_eq!(parse_json(&inst_all_json).unwrap(), map_all);
    }

    #[test]
    fn test_json_decodes_valid_utf16_surrogate_pairs() {
        assert_eq!(parse_json(r#""\uD83D\uDE00""#).unwrap(), Value::Text("😀".into()));
        assert_eq!(parse_json(r#""\ud834\udd1e""#).unwrap(), Value::Text("𝄞".into()));
        assert_eq!(
            parse_json(r#""\uD800\uDC00-\uDBFF\uDFFF""#).unwrap(),
            Value::Text("\u{10000}-\u{10FFFF}".into())
        );
        assert_eq!(
            parse_json(r#""مرحبا \uD83C\uDDF8\uD83C\uDDE6!""#).unwrap(),
            Value::Text("مرحبا 🇸🇦!".into())
        );
        assert_eq!(
            parse_json(r#"{"\uD83D\uDE80": "\uD83C\uDF1F"}"#).unwrap(),
            Value::map(vec![("🚀".into(), Value::Text("🌟".into()))])
        );
    }

    #[test]
    fn test_json_rejects_malformed_utf16_surrogate_pairs() {
        let invalid_cases = [
            r#""\uD83D""#,         // lone high surrogate at end of string
            r#""\uD83Dabc""#,      // high surrogate followed by plain characters
            r#""\uD83D\n""#,       // high surrogate followed by non-\u escape
            r#""\uD83D\u12""#,     // high surrogate followed by truncated \u escape
            r#""\uD83D\uZZZZ""#,   // high surrogate followed by invalid hex
            r#""\uD83D\u0041""#,   // high surrogate followed by BMP code unit
            r#""\uD83D\uD83D""#,   // two high surrogates
            r#""\uDE00""#,         // lone low surrogate
            r#""\uDC00\uD800""#,   // reversed surrogate pair
        ];
        for case in invalid_cases {
            assert!(
                parse_json(case).is_err(),
                "expected error for malformed surrogate input: {}",
                case
            );
        }
    }

    #[test]
    fn test_json_preserves_arabic_extensions() {
        let raw = r#"{"نشط": صحيح، "معطل": خطأ}"#;
        // Standard JSON commas with Arabic boolean/null literals
        let arabic_json = r#"{"متاح": صحيح, "محذوف": خطأ, "قيمة": لاشيء, "ملاحظة": "\uD83D\uDC4D\tتم"}"#;
        let parsed = parse_json(arabic_json).unwrap();
        let expected = Value::map(vec![
            ("متاح".into(), Value::Bool(true)),
            ("محذوف".into(), Value::Bool(false)),
            ("قيمة".into(), Value::Null),
            ("ملاحظة".into(), Value::Text("👍\tتم".into())),
        ]);
        assert_eq!(parsed, expected);

        let serialized = to_json_string(&parsed).unwrap();
        assert_eq!(parse_json(&serialized).unwrap(), expected);
        assert!(parse_json(raw).is_err());
    }
}
