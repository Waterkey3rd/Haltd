use super::{BinaryOp, CastType, Expr, UnaryOp};
use crate::{Result, SymbolError};

/// Longest spellings first, so `<=` is not read as `<`.
const BINARY_OPERATORS: [(&str, BinaryOp, u8); 18] = [
    ("||", BinaryOp::Or, 1),
    ("&&", BinaryOp::And, 2),
    ("==", BinaryOp::Equal, 6),
    ("!=", BinaryOp::NotEqual, 6),
    ("<=", BinaryOp::LessEqual, 7),
    (">=", BinaryOp::GreaterEqual, 7),
    ("<<", BinaryOp::ShiftLeft, 8),
    (">>", BinaryOp::ShiftRight, 8),
    ("|", BinaryOp::BitOr, 3),
    ("^", BinaryOp::BitXor, 4),
    ("&", BinaryOp::BitAnd, 5),
    ("<", BinaryOp::Less, 7),
    (">", BinaryOp::Greater, 7),
    ("+", BinaryOp::Add, 9),
    ("-", BinaryOp::Subtract, 9),
    ("*", BinaryOp::Multiply, 10),
    ("/", BinaryOp::Divide, 10),
    ("%", BinaryOp::Remainder, 10),
];

fn cast_type(words: &str) -> Option<CastType> {
    let integer = |bits, signed| Some(CastType::Integer { bits, signed });
    match words {
        "bool" | "_Bool" => Some(CastType::Bool),
        "float" => Some(CastType::Float),
        "double" => Some(CastType::Double),
        // Plain char is unsigned on ARM.
        "char" | "unsigned char" | "uint8_t" => integer(8, false),
        "signed char" | "int8_t" => integer(8, true),
        "short" | "short int" | "int16_t" => integer(16, true),
        "unsigned short" | "uint16_t" => integer(16, false),
        "int" | "long" | "int32_t" => integer(32, true),
        "unsigned" | "unsigned int" | "unsigned long" | "uint32_t" => integer(32, false),
        "long long" | "int64_t" => integer(64, true),
        "unsigned long long" | "uint64_t" => integer(64, false),
        _ => None,
    }
}

pub fn parse(text: &str) -> Result<Expr> {
    let mut parser = Parser {
        text: text.as_bytes(),
        position: 0,
    };
    let expression = parser.expression(0)?;
    parser.skip_spaces();
    if parser.position != parser.text.len() {
        return Err(parser.error("unexpected trailing text"));
    }
    Ok(expression)
}

struct Parser<'a> {
    text: &'a [u8],
    position: usize,
}

impl Parser<'_> {
    fn error(&self, message: &str) -> SymbolError {
        SymbolError::Parse(format!("{message} at offset {}", self.position))
    }

    fn skip_spaces(&mut self) {
        while self.text.get(self.position) == Some(&b' ') {
            self.position += 1;
        }
    }

    fn eat(&mut self, token: &str) -> bool {
        self.skip_spaces();
        if self.text[self.position..].starts_with(token.as_bytes()) {
            self.position += token.len();
            true
        } else {
            false
        }
    }

    fn peek_binary(&mut self) -> Option<(&'static str, BinaryOp, u8)> {
        self.skip_spaces();
        BINARY_OPERATORS
            .into_iter()
            .find(|(token, _, _)| self.text[self.position..].starts_with(token.as_bytes()))
    }

    /// Precedence climbing: every operator here is left-associative.
    fn expression(&mut self, minimum: u8) -> Result<Expr> {
        let mut left = self.unary()?;
        while let Some((token, operator, precedence)) = self.peek_binary() {
            if precedence <= minimum {
                break;
            }
            self.position += token.len();
            let right = self.expression(precedence)?;
            left = Expr::Binary(operator, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    /// `(unsigned int)` and the like, leaving the position alone otherwise.
    fn try_cast(&mut self) -> Option<CastType> {
        let start = self.position;
        if self.eat("(") {
            let mut words = Vec::new();
            while let Ok(word) = self.identifier() {
                words.push(word);
            }
            if self.eat(")") {
                if let Some(cast) = cast_type(&words.join(" ")) {
                    return Some(cast);
                }
            }
        }
        self.position = start;
        None
    }

    /// `(struct ns::Type *)` / `(float *)` / `(const uint32_t *)`, leaving the
    /// position untouched if this is not a pointer cast (e.g. `(a * b)`).
    fn try_pointer_cast(&mut self) -> Option<String> {
        let start = self.position;
        if !self.eat("(") {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        loop {
            self.skip_spaces();
            if self.text.get(self.position) == Some(&b'*') {
                break;
            }
            let Ok(segment) = self.path_for_cast() else {
                self.position = start;
                return None;
            };
            parts.push(segment);
        }
        if parts.is_empty() {
            self.position = start;
            return None;
        }
        self.position += 1; // '*'
        loop {
            self.skip_spaces();
            let saved = self.position;
            if let Ok(word) = self.identifier() {
                if matches!(word.as_str(), "const" | "volatile" | "restrict") {
                    continue;
                }
                self.position = saved;
            }
            break;
        }
        if !self.eat(")") {
            self.position = start;
            return None;
        }
        Some(parts.join(" "))
    }

    fn unary(&mut self) -> Result<Expr> {
        if let Some(cast) = self.try_cast() {
            return Ok(Expr::Cast(cast, Box::new(self.unary()?)));
        }
        if let Some(type_name) = self.try_pointer_cast() {
            return Ok(Expr::PointerCast {
                type_name,
                expr: Box::new(self.unary()?),
            });
        }
        if self.eat("!") {
            return Ok(Expr::Unary(UnaryOp::Not, Box::new(self.unary()?)));
        }
        if self.eat("~") {
            return Ok(Expr::Unary(UnaryOp::BitNot, Box::new(self.unary()?)));
        }
        if self.eat("-") {
            return Ok(match self.unary()? {
                Expr::Integer(value) => Expr::Integer(-value),
                Expr::Float(value) => Expr::Float(-value),
                other => Expr::Unary(UnaryOp::Negate, Box::new(other)),
            });
        }
        if self.eat("*") {
            return Ok(Expr::Deref(Box::new(self.unary()?)));
        }
        if self.eat("&") {
            return Ok(Expr::AddressOf(Box::new(self.unary()?)));
        }
        self.postfix()
    }

    fn postfix(&mut self) -> Result<Expr> {
        let mut expression = self.primary()?;
        loop {
            if self.eat("->") {
                expression = Expr::Arrow(Box::new(expression), self.identifier()?);
            } else if self.eat(".") {
                expression = Expr::Member(Box::new(expression), self.identifier()?);
            } else if self.eat("[") {
                let index = self.expression(0)?;
                if !self.eat("]") {
                    return Err(self.error("expected ']'"));
                }
                expression = match index {
                    Expr::Integer(value) => {
                        let value = i64::try_from(value)
                            .map_err(|_| self.error("the index is out of range"))?;
                        Expr::Index(Box::new(expression), value)
                    }
                    other => Expr::IndexBy(Box::new(expression), Box::new(other)),
                };
            } else {
                return Ok(expression);
            }
        }
    }

    fn primary(&mut self) -> Result<Expr> {
        if self.eat("(") {
            let inner = self.expression(0)?;
            if !self.eat(")") {
                return Err(self.error("expected ')'"));
            }
            return Ok(inner);
        }
        self.skip_spaces();
        if self.text.get(self.position).is_some_and(u8::is_ascii_digit) {
            return self.number();
        }
        let path = self.path()?;
        Ok(match path.as_str() {
            "true" => Expr::Integer(1),
            "false" => Expr::Integer(0),
            _ => Expr::Path(path),
        })
    }

    fn identifier(&mut self) -> Result<String> {
        self.skip_spaces();
        let start = self.position;
        while self
            .text
            .get(self.position)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
        {
            self.position += 1;
        }
        if start == self.position || self.text[start].is_ascii_digit() {
            self.position = start;
            return Err(self.error("expected an identifier"));
        }
        Ok(String::from_utf8_lossy(&self.text[start..self.position]).into_owned())
    }

    /// Like [`Self::path`], also allowing trailing `*` after template arguments
    /// inside a pointer cast such as `(ns::Vec<float, 4>*)0x20000000`.
    fn path_for_cast(&mut self) -> Result<String> {
        self.skip_spaces();
        let start = self.position;
        if self.text[self.position..].starts_with(b"::") {
            self.position += 2;
        }
        loop {
            if let Err(error) = self.identifier() {
                self.position = start;
                return Err(error);
            }
            if self.text.get(self.position) == Some(&b'<') {
                let mut depth = 0usize;
                for (offset, byte) in self.text[self.position..].iter().enumerate() {
                    match byte {
                        b'<' => depth += 1,
                        b'>' => {
                            depth -= 1;
                            if depth == 0 {
                                let end = self.position + offset + 1;
                                let rest = &self.text[end..];
                                let trimmed = rest
                                    .iter()
                                    .position(|b| *b != b' ')
                                    .map_or(&[][..], |idx| &rest[idx..]);
                                if rest.starts_with(b"::") || trimmed.starts_with(b"*") {
                                    self.position = end;
                                }
                                break;
                            }
                        }
                        b';' | b'{' | b'}' => break,
                        _ => {}
                    }
                }
            }
            if self.text[self.position..].starts_with(b"::") {
                self.position += 2;
            } else {
                break;
            }
        }
        Ok(String::from_utf8_lossy(&self.text[start..self.position]).into_owned())
    }

    /// `::a::b<int, 3>::c`, keeping template arguments and optional leading `::`.
    fn path(&mut self) -> Result<String> {
        self.skip_spaces();
        let start = self.position;
        if self.text[self.position..].starts_with(b"::") {
            self.position += 2;
        }
        loop {
            if let Err(error) = self.identifier() {
                self.position = start;
                return Err(error);
            }
            self.skip_template_arguments();
            if self.text[self.position..].starts_with(b"::") {
                self.position += 2;
            } else {
                break;
            }
        }
        Ok(String::from_utf8_lossy(&self.text[start..self.position]).into_owned())
    }

    /// Only `<...>` followed by `::` or the end of the text is a template;
    /// anything else is a comparison such as `a<3 && b>2`.
    fn skip_template_arguments(&mut self) {
        if self.text.get(self.position) != Some(&b'<') {
            return;
        }
        let mut depth = 0usize;
        for (offset, byte) in self.text[self.position..].iter().enumerate() {
            match byte {
                b'<' => depth += 1,
                b'>' => {
                    depth -= 1;
                    if depth == 0 {
                        let end = self.position + offset + 1;
                        let rest = &self.text[end..];
                        if rest.is_empty() || rest.starts_with(b"::") {
                            self.position = end;
                        }
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    /// Decimal, `0x` or `0b` integers with C suffixes, and floats.
    fn number(&mut self) -> Result<Expr> {
        let start = self.position;
        let rest = &self.text[start..];
        let radix = match rest.get(..2) {
            Some(b"0x" | b"0X") => 16,
            Some(b"0b" | b"0B") => 2,
            _ => 10,
        };
        if radix != 10 {
            self.position += 2;
        }
        let digits_start = self.position;
        while self
            .text
            .get(self.position)
            .is_some_and(|c| char::from(*c).is_digit(radix))
        {
            self.position += 1;
        }
        let mut is_float = false;
        if radix == 10 {
            if self.text.get(self.position) == Some(&b'.') {
                is_float = true;
                self.position += 1;
                self.skip_digits();
            }
            if matches!(self.text.get(self.position), Some(b'e' | b'E')) {
                is_float = true;
                self.position += 1;
                if matches!(self.text.get(self.position), Some(b'+' | b'-')) {
                    self.position += 1;
                }
                self.skip_digits();
            }
        }
        let digits = String::from_utf8_lossy(&self.text[digits_start..self.position]).into_owned();
        let parsed = if is_float {
            digits.parse().ok().map(Expr::Float)
        } else {
            i128::from_str_radix(&digits, radix).ok().map(Expr::Integer)
        };
        let suffixes: &[u8] = if is_float { b"fFlL" } else { b"uUlL" };
        while self
            .text
            .get(self.position)
            .is_some_and(|c| suffixes.contains(c))
        {
            self.position += 1;
        }
        let glued = self
            .text
            .get(self.position)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_');
        match parsed {
            Some(number) if !glued => Ok(number),
            _ => {
                self.position = start;
                Err(self.error("expected a number"))
            }
        }
    }

    fn skip_digits(&mut self) {
        while self.text.get(self.position).is_some_and(u8::is_ascii_digit) {
            self.position += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> Box<Expr> {
        Box::new(Expr::Path(name.to_owned()))
    }

    #[test]
    fn parses_chains() {
        assert_eq!(
            parse("a.b[2]").unwrap(),
            Expr::Index(Box::new(Expr::Member(path("a"), "b".to_owned())), 2)
        );
        assert_eq!(
            parse("ns::x->y").unwrap(),
            Expr::Arrow(path("ns::x"), "y".to_owned())
        );
    }

    #[test]
    fn parses_unary_and_parentheses() {
        assert_eq!(parse("*p").unwrap(), Expr::Deref(path("p")));
        assert_eq!(
            parse("&(*p).x").unwrap(),
            Expr::AddressOf(Box::new(Expr::Member(
                Box::new(Expr::Deref(path("p"))),
                "x".to_owned()
            )))
        );
    }

    #[test]
    fn keeps_template_arguments_in_paths() {
        assert_eq!(
            parse("ns::Buf<float, 4>::s_count").unwrap(),
            Expr::Path("ns::Buf<float, 4>::s_count".to_owned())
        );
        assert_eq!(
            parse("::g_counter.count").unwrap(),
            Expr::Member(path("::g_counter"), "count".to_owned())
        );
        assert!(parse("::").is_err());
        assert!(parse("ns::").is_err());
    }

    #[test]
    fn accepts_hex_and_negative_indices() {
        assert_eq!(parse("a[0x10]").unwrap(), Expr::Index(path("a"), 16));
        assert_eq!(parse("a[-1]").unwrap(), Expr::Index(path("a"), -1));
    }

    #[test]
    fn rejects_malformed_input() {
        for bad in ["", "a.", "a[", "a[]", "a[1", "1a", "a b", "(a", "a.1"] {
            assert!(parse(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn operators_follow_c_precedence() {
        let parsed = parse("a + 2 * 3 == 7 && !b").unwrap();
        let sum = Expr::Binary(
            BinaryOp::Add,
            path("a"),
            Box::new(Expr::Binary(
                BinaryOp::Multiply,
                Box::new(Expr::Integer(2)),
                Box::new(Expr::Integer(3)),
            )),
        );
        let equal = Expr::Binary(BinaryOp::Equal, Box::new(sum), Box::new(Expr::Integer(7)));
        let not = Expr::Unary(UnaryOp::Not, path("b"));
        assert_eq!(
            parsed,
            Expr::Binary(BinaryOp::And, Box::new(equal), Box::new(not))
        );
    }

    #[test]
    fn comparisons_are_not_mistaken_for_templates() {
        assert_eq!(
            parse("a<3").unwrap(),
            Expr::Binary(BinaryOp::Less, path("a"), Box::new(Expr::Integer(3)))
        );
        assert!(matches!(
            parse("a<3 && b>2").unwrap(),
            Expr::Binary(BinaryOp::And, _, _)
        ));
    }

    #[test]
    fn subtraction_and_arrows_are_told_apart() {
        assert_eq!(
            parse("a-1").unwrap(),
            Expr::Binary(BinaryOp::Subtract, path("a"), Box::new(Expr::Integer(1)))
        );
        assert_eq!(
            parse("a->b").unwrap(),
            Expr::Arrow(path("a"), "b".to_owned())
        );
    }

    #[test]
    fn numbers_take_c_forms() {
        assert_eq!(parse("0b101").unwrap(), Expr::Integer(5));
        assert_eq!(parse("10u").unwrap(), Expr::Integer(10));
        assert_eq!(parse("1.5f").unwrap(), Expr::Float(1.5));
        assert_eq!(parse("true").unwrap(), Expr::Integer(1));
    }

    #[test]
    fn casts_need_a_known_scalar_type() {
        assert_eq!(
            parse("(uint8_t)a").unwrap(),
            Expr::Cast(
                CastType::Integer {
                    bits: 8,
                    signed: false
                },
                path("a")
            )
        );
        assert_eq!(parse("(a)").unwrap(), Expr::Path("a".to_owned()));
    }

    #[test]
    fn pointer_casts_parse_without_breaking_multiplication() {
        assert_eq!(
            parse("*(float*)0x20001fd4").unwrap(),
            Expr::Deref(Box::new(Expr::PointerCast {
                type_name: "float".to_owned(),
                expr: Box::new(Expr::Integer(0x2000_1fd4)),
            }))
        );
        assert_eq!(
            parse("((const ns::Pid *)0x20000100)->kp").unwrap(),
            Expr::Arrow(
                Box::new(Expr::PointerCast {
                    type_name: "const ns::Pid".to_owned(),
                    expr: Box::new(Expr::Integer(0x2000_0100)),
                }),
                "kp".to_owned(),
            )
        );
        assert_eq!(
            parse("(a * b)").unwrap(),
            Expr::Binary(BinaryOp::Multiply, path("a"), path("b"))
        );
    }

    #[test]
    fn variable_indices_parse() {
        assert_eq!(parse("a[i]").unwrap(), Expr::IndexBy(path("a"), path("i")));
    }
}
