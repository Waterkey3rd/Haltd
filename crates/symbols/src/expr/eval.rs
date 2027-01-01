use super::{BinaryOp, CastType, Evaluated, Expr, Place, UnaryOp, VirtualMembers};
use crate::db::SymbolDb;
use crate::scalar::{Number, Scalar};
use crate::types::{TypeKind, TypeRef};
use crate::{MemoryReader, Result, SymbolError};

impl SymbolDb {
    pub fn evaluate(&self, expr: &Expr, memory: &mut dyn MemoryReader) -> Result<Evaluated> {
        self.evaluate_with(expr, memory, &[])
    }

    /// Like [`Self::evaluate`], with names in `locals` taking priority.
    pub fn evaluate_with(
        &self,
        expr: &Expr,
        memory: &mut dyn MemoryReader,
        locals: &[(String, Place)],
    ) -> Result<Evaluated> {
        self.evaluate_with_virtual(expr, memory, locals, None)
    }

    /// Like [`Self::evaluate`], also accepting names that `virtuals` provides.
    pub fn evaluate_virtual(
        &self,
        expr: &Expr,
        memory: &mut dyn MemoryReader,
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<Evaluated> {
        self.evaluate_with_virtual(expr, memory, &[], virtuals)
    }

    /// `real` unless it failed and `virtuals` knows `name`. The original error
    /// is the one worth reporting when neither has it.
    pub(crate) fn or_virtual(
        &self,
        real: Result<Place>,
        place: Place,
        name: &str,
        memory: &mut dyn MemoryReader,
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<Place> {
        match (real, virtuals) {
            (Err(error), Some(virtuals)) => virtuals.member(self, place, name, memory).ok_or(error),
            (real, _) => real,
        }
    }

    pub(crate) fn or_virtual_index(
        &self,
        real: Result<Place>,
        place: Place,
        index: i64,
        memory: &mut dyn MemoryReader,
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<Place> {
        match (real, virtuals) {
            (Err(error), Some(virtuals)) => {
                let key = format!("[{index}]");
                if let Some(found) = virtuals.member(self, place, &key, memory) {
                    return Ok(found);
                }
                if virtuals
                    .children(self, place, memory)
                    .is_some_and(|items| items.iter().any(|(name, _)| name.starts_with('[')))
                {
                    return Err(SymbolError::Type(format!(
                        "index {index} is out of range for {}",
                        self.type_name(place.ty)
                    )));
                }
                Err(error)
            }
            (real, _) => real,
        }
    }

    /// Evaluate with both frame-local names and visualizer-projected members.
    pub fn evaluate_with_virtual(
        &self,
        expr: &Expr,
        memory: &mut dyn MemoryReader,
        locals: &[(String, Place)],
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<Evaluated> {
        match expr {
            Expr::Integer(value) => Ok(Evaluated::Value(Number::Int(*value))),
            Expr::Float(value) => Ok(Evaluated::Value(Number::Float(*value))),
            Expr::Unary(operator, inner) => {
                let value = self.number_of(inner, memory, locals, virtuals)?;
                apply_unary(*operator, value).map(Evaluated::Value)
            }
            Expr::Binary(operator, left, right) => {
                let left = self.number_of(left, memory, locals, virtuals)?;
                // The right side may only be safe to read if the left allows it.
                match (operator, left.is_true()) {
                    (BinaryOp::And, false) => return Ok(Evaluated::Value(Number::Int(0))),
                    (BinaryOp::Or, true) => return Ok(Evaluated::Value(Number::Int(1))),
                    _ => {}
                }
                let right = self.number_of(right, memory, locals, virtuals)?;
                apply_binary(*operator, left, right).map(Evaluated::Value)
            }
            Expr::Cast(cast, inner) => {
                let value = self.number_of(inner, memory, locals, virtuals)?;
                Ok(Evaluated::Value(apply_cast(*cast, value)))
            }
            Expr::Index(base, index) => self.eval_index(base, *index, memory, locals, virtuals),
            Expr::IndexBy(base, index) => {
                let Number::Int(index) = self.number_of(index, memory, locals, virtuals)? else {
                    return Err(SymbolError::Type("an index must be an integer".to_owned()));
                };
                let index = i64::try_from(index)
                    .map_err(|_| SymbolError::Type("the index is out of range".to_owned()))?;
                self.eval_index(base, index, memory, locals, virtuals)
            }
            Expr::Path(name) => {
                if let Some((_, place)) = locals.iter().find(|(local, _)| local == name) {
                    return Ok(Evaluated::Place(*place));
                }
                let variable = self.find_variable(name)?;
                let ty = self.variable_type(&variable)?.ok_or_else(|| {
                    SymbolError::Type(format!("{} has no type information", variable.name))
                })?;
                Ok(Evaluated::Place(Place::new(variable.addr, ty)))
            }
            Expr::Member(base, field) => {
                let place = self.place_of(base, memory, locals, virtuals)?;
                let place = self.through_references(place, memory)?;
                let real = self.member(place, field);
                self.or_virtual(real, place, field, memory, virtuals)
                    .map(Evaluated::Place)
            }
            Expr::Arrow(base, field) => {
                let pointee = match self.evaluate_with_virtual(base, memory, locals, virtuals)? {
                    Evaluated::Address { value, target } => Place::new(value, target),
                    Evaluated::Place(place) => self.dereference(place, memory)?,
                    Evaluated::Value(_) => {
                        return Err(SymbolError::Type(
                            "cannot use '->' on a computed value".to_owned(),
                        ))
                    }
                };
                let real = self.member(pointee, field);
                self.or_virtual(real, pointee, field, memory, virtuals)
                    .map(Evaluated::Place)
            }
            Expr::Deref(base) => {
                match self.evaluate_with_virtual(base, memory, locals, virtuals)? {
                    Evaluated::Address { value, target } => {
                        Ok(Evaluated::Place(Place::new(value, target)))
                    }
                    Evaluated::Place(place) => {
                        self.dereference(place, memory).map(Evaluated::Place)
                    }
                    Evaluated::Value(_) => Err(SymbolError::Type(
                        "cannot dereference a computed value".to_owned(),
                    )),
                }
            }
            Expr::AddressOf(base) => {
                let place = self.place_of(base, memory, locals, virtuals)?;
                let place = self.through_references(place, memory)?;
                if place.bits.is_some() {
                    return Err(SymbolError::Type(
                        "cannot take the address of a bit-field".to_owned(),
                    ));
                }
                Ok(Evaluated::Address {
                    value: place.addr,
                    target: place.ty,
                })
            }
            Expr::PointerCast { type_name, expr } => {
                let Number::Int(raw_addr) = self.number_of(expr, memory, locals, virtuals)? else {
                    return Err(SymbolError::Type(
                        "pointer cast requires an integer address".to_owned(),
                    ));
                };
                let addr = u32::try_from(raw_addr).map_err(|_| {
                    SymbolError::Type(format!(
                        "address {raw_addr:#x} is outside the 32-bit address space"
                    ))
                })?;
                let target = self.resolve_type_name(type_name)?;
                Ok(Evaluated::Address {
                    value: addr,
                    target,
                })
            }
        }
    }

    fn eval_index(
        &self,
        base: &Expr,
        index: i64,
        memory: &mut dyn MemoryReader,
        locals: &[(String, Place)],
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<Evaluated> {
        match self.evaluate_with_virtual(base, memory, locals, virtuals)? {
            Evaluated::Address { value, target } => {
                let stride = self.size_of(target, 0)?;
                let addr = offset_address(value, i128::from(index) * i128::from(stride))?;
                Ok(Evaluated::Place(Place::new(addr, target)))
            }
            Evaluated::Place(place) => {
                let place = self.through_references(place, memory)?;
                let real = self.index(place, index, memory);
                self.or_virtual_index(real, place, index, memory, virtuals)
                    .map(Evaluated::Place)
            }
            Evaluated::Value(_) => Err(SymbolError::Type(
                "a computed value has no storage".to_owned(),
            )),
        }
    }

    fn place_of(
        &self,
        expr: &Expr,
        memory: &mut dyn MemoryReader,
        locals: &[(String, Place)],
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<Place> {
        match self.evaluate_with_virtual(expr, memory, locals, virtuals)? {
            Evaluated::Place(place) => Ok(place),
            Evaluated::Address { .. } => Err(SymbolError::Type(
                "the result of '&' has no storage; dereference it first".to_owned(),
            )),
            Evaluated::Value(_) => Err(SymbolError::Type(
                "a computed value has no storage".to_owned(),
            )),
        }
    }

    /// The numeric value of an expression, for arithmetic and conditions.
    pub fn evaluate_number(
        &self,
        expr: &Expr,
        memory: &mut dyn MemoryReader,
        locals: &[(String, Place)],
    ) -> Result<Number> {
        self.number_of(expr, memory, locals, None)
    }

    /// Like [`Self::evaluate_number`], also consulting virtual members.
    pub fn evaluate_number_virtual(
        &self,
        expr: &Expr,
        memory: &mut dyn MemoryReader,
        locals: &[(String, Place)],
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<Number> {
        self.number_of(expr, memory, locals, virtuals)
    }

    fn number_of(
        &self,
        expr: &Expr,
        memory: &mut dyn MemoryReader,
        locals: &[(String, Place)],
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<Number> {
        match self.evaluate_with_virtual(expr, memory, locals, virtuals)? {
            Evaluated::Value(number) => Ok(number),
            Evaluated::Address { value, .. } => Ok(Number::Int(i128::from(value))),
            Evaluated::Place(place) => self.read_number(place, memory),
        }
    }

    fn read_number(&self, place: Place, memory: &mut dyn MemoryReader) -> Result<Number> {
        let place = self.through_references(place, memory)?;
        // An array stands for the address of its first element.
        if matches!(self.strip(place.ty)?.1.kind, TypeKind::Array { .. }) {
            return Ok(Number::Int(i128::from(place.addr)));
        }
        let scalar = Scalar::of(self, &place).ok_or_else(|| {
            SymbolError::Type(format!("{} is not a number", self.type_name(place.ty)))
        })?;
        let mut bytes = [0u8; 8];
        memory
            .read(place.addr, &mut bytes[..scalar.size as usize])
            .map_err(SymbolError::Memory)?;
        Ok(scalar.number(&bytes))
    }

    fn read_pointer(&self, addr: u32, memory: &mut dyn MemoryReader) -> Result<u32> {
        let mut bytes = [0u8; 4];
        memory.read(addr, &mut bytes).map_err(SymbolError::Memory)?;
        Ok(u32::from_le_bytes(bytes))
    }

    /// Resolve C++ references to their referent objects, stopping at ordinary
    /// pointers. Rejects null references (e.g. before global constructors run).
    pub fn through_references(
        &self,
        mut place: Place,
        memory: &mut dyn MemoryReader,
    ) -> Result<Place> {
        for _ in 0..4 {
            let (_, info) = self.strip(place.ty)?;
            let TypeKind::Reference(target) = info.kind else {
                return Ok(place);
            };
            let target = target.ok_or_else(|| SymbolError::Type("void reference".to_owned()))?;
            let addr = self.read_pointer(place.addr, memory)?;
            if addr == 0 {
                return Err(SymbolError::Memory("null reference".to_owned()));
            }
            place = Place::new(addr, target);
        }
        Err(SymbolError::Type("reference chain too deep".to_owned()))
    }

    fn dereference(&self, place: Place, memory: &mut dyn MemoryReader) -> Result<Place> {
        let original = place;
        let place = self.through_references(place, memory)?;
        let (_, info) = self.strip(place.ty)?;
        match &info.kind {
            // Variable trees show what a reference refers to as its `*` child,
            // so `*ref` names the referent when that is not itself a pointer.
            TypeKind::Struct { .. } | TypeKind::Base(_) | TypeKind::Enum { .. }
                if place != original =>
            {
                Ok(place)
            }
            TypeKind::Pointer(Some(target)) => {
                Ok(Place::new(self.read_pointer(place.addr, memory)?, *target))
            }
            TypeKind::Pointer(None) => {
                Err(SymbolError::Type("cannot dereference void*".to_owned()))
            }
            TypeKind::Array { .. } => self.index(place, 0, memory),
            _ => Err(SymbolError::Type(format!(
                "{} is not a pointer",
                self.type_name(place.ty)
            ))),
        }
    }

    pub(crate) fn member(&self, place: Place, field: &str) -> Result<Place> {
        let (offset, member) = self.find_member(place.ty, field)?.ok_or_else(|| {
            SymbolError::Type(format!(
                "{} has no member named {field:?}",
                self.type_name(place.ty)
            ))
        })?;
        let ty = member
            .ty
            .ok_or_else(|| SymbolError::Type(format!("member {field} has no type")))?;
        Ok(Place {
            addr: offset_address(place.addr, i128::from(offset))?,
            ty,
            consumed: 0,
            bits: member.bits,
        })
    }

    /// Compute the stride once when enumerating an entire dimension.
    pub(crate) fn array_elements(
        &self,
        place: Place,
        element: TypeRef,
        dimensions: &[Option<u64>],
    ) -> Result<impl Fn(i64) -> Result<Place> + '_> {
        let remaining = &dimensions[place.consumed.min(dimensions.len())..];
        let count = remaining.first().copied().flatten();
        let stride =
            remaining
                .iter()
                .skip(1)
                .try_fold(self.size_of(element, 0)?, |size, dim| {
                    size.checked_mul(dim.unwrap_or(0))
                        .ok_or_else(|| SymbolError::Type("array stride overflow".into()))
                })?;
        let child = if remaining.len() <= 1 {
            Place::new(place.addr, element)
        } else {
            Place {
                consumed: place.consumed + 1,
                bits: None,
                ..place
            }
        };
        Ok(move |index| {
            if count.is_some_and(|n| index < 0 || index as u64 >= n) {
                return Err(SymbolError::Type(format!(
                    "index {index} is out of range for {}",
                    self.type_name(place.ty)
                )));
            }
            Ok(Place {
                addr: offset_address(place.addr, i128::from(index) * i128::from(stride))?,
                ..child
            })
        })
    }

    fn index(&self, place: Place, index: i64, memory: &mut dyn MemoryReader) -> Result<Place> {
        let (_, info) = self.strip(place.ty)?;
        match &info.kind {
            TypeKind::Array {
                element: Some(element),
                dimensions,
            } => self.array_elements(place, *element, dimensions)?(index),
            TypeKind::Pointer(Some(target)) => {
                let base = self.read_pointer(place.addr, memory)?;
                let stride = self.size_of(*target, 0)?;
                let addr = offset_address(base, i128::from(index) * i128::from(stride))?;
                Ok(Place::new(addr, *target))
            }
            _ => Err(SymbolError::Type(format!(
                "cannot index {}",
                self.type_name(place.ty)
            ))),
        }
    }
}

pub(crate) fn apply_unary(operator: UnaryOp, value: Number) -> Result<Number> {
    Ok(match (operator, value) {
        (UnaryOp::Not, value) => Number::Int(i128::from(!value.is_true())),
        (UnaryOp::Negate, Number::Int(value)) => Number::Int(-value),
        (UnaryOp::Negate, Number::Float(value)) => Number::Float(-value),
        (UnaryOp::BitNot, Number::Int(value)) => Number::Int(!value),
        (UnaryOp::BitNot, Number::Float(_)) => {
            return Err(SymbolError::Type("'~' needs an integer".to_owned()))
        }
    })
}

pub(crate) fn apply_binary(operator: BinaryOp, left: Number, right: Number) -> Result<Number> {
    use BinaryOp::*;
    let truth = |value: bool| Number::Int(i128::from(value));
    if let (Number::Int(a), Number::Int(b)) = (left, right) {
        return Ok(match operator {
            Or | And => truth(b != 0),
            Equal => truth(a == b),
            NotEqual => truth(a != b),
            Less => truth(a < b),
            LessEqual => truth(a <= b),
            Greater => truth(a > b),
            GreaterEqual => truth(a >= b),
            BitOr => Number::Int(a | b),
            BitXor => Number::Int(a ^ b),
            BitAnd => Number::Int(a & b),
            Add => Number::Int(a + b),
            Subtract => Number::Int(a - b),
            Multiply => Number::Int(a.saturating_mul(b)),
            Divide | Remainder if b == 0 => {
                return Err(SymbolError::Type("division by zero".to_owned()))
            }
            Divide => Number::Int(a / b),
            Remainder => Number::Int(a % b),
            ShiftLeft | ShiftRight if !(0..64).contains(&b) => {
                return Err(SymbolError::Type(format!("cannot shift by {b}")))
            }
            ShiftLeft => Number::Int(a << b),
            ShiftRight => Number::Int(a >> b),
        });
    }
    let (a, b) = (left.as_f64(), right.as_f64());
    Ok(match operator {
        Or | And => truth(b != 0.0),
        Equal => truth(a == b),
        NotEqual => truth(a != b),
        Less => truth(a < b),
        LessEqual => truth(a <= b),
        Greater => truth(a > b),
        GreaterEqual => truth(a >= b),
        Add => Number::Float(a + b),
        Subtract => Number::Float(a - b),
        Multiply => Number::Float(a * b),
        Divide => Number::Float(a / b),
        BitOr | BitXor | BitAnd | Remainder | ShiftLeft | ShiftRight => {
            return Err(SymbolError::Type("this operator needs integers".to_owned()))
        }
    })
}

pub(crate) fn apply_cast(cast: CastType, value: Number) -> Number {
    match cast {
        CastType::Bool => Number::Int(i128::from(value.is_true())),
        CastType::Float => Number::Float(f64::from(value.as_f64() as f32)),
        CastType::Double => Number::Float(value.as_f64()),
        CastType::Integer { bits, signed } => {
            let whole = match value {
                Number::Int(value) => value,
                Number::Float(value) => value as i128,
            };
            let truncated = whole & ((1i128 << bits) - 1);
            let negative = signed && truncated >> (bits - 1) != 0;
            Number::Int(if negative {
                truncated - (1i128 << bits)
            } else {
                truncated
            })
        }
    }
}

pub(crate) fn offset_address(base: u32, offset: i128) -> Result<u32> {
    u32::try_from(i128::from(base) + offset).map_err(|_| {
        SymbolError::Type(format!(
            "address {base:#x} + {offset} is outside the address space"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::super::parse;
    use super::*;

    fn compute(text: &str) -> Number {
        fn run(expr: &Expr) -> Result<Number> {
            Ok(match expr {
                Expr::Integer(value) => Number::Int(*value),
                Expr::Float(value) => Number::Float(*value),
                Expr::Unary(operator, inner) => apply_unary(*operator, run(inner)?)?,
                Expr::Binary(operator, left, right) => {
                    apply_binary(*operator, run(left)?, run(right)?)?
                }
                Expr::Cast(cast, inner) => apply_cast(*cast, run(inner)?),
                other => panic!("not constant: {other:?}"),
            })
        }
        run(&parse(text).unwrap()).unwrap()
    }

    #[test]
    fn integer_arithmetic_matches_c() {
        assert_eq!(compute("7 / 2"), Number::Int(3));
        assert_eq!(compute("-7 % 3"), Number::Int(-1));
        assert_eq!(compute("1 << 4 | 1"), Number::Int(17));
        assert_eq!(compute("(uint8_t)300"), Number::Int(44));
        assert_eq!(compute("(int8_t)200"), Number::Int(-56));
        assert_eq!(compute("(uint32_t)-1"), Number::Int(0xFFFF_FFFF));
    }

    #[test]
    fn floats_mix_with_integers() {
        assert_eq!(compute("1 / 2.0"), Number::Float(0.5));
        assert_eq!(compute("1.5 > 1"), Number::Int(1));
        assert_eq!(compute("(int)2.9"), Number::Int(2));
    }

    #[test]
    fn invalid_arithmetic_is_an_error() {
        assert!(apply_binary(BinaryOp::Divide, Number::Int(1), Number::Int(0)).is_err());
        assert!(apply_binary(BinaryOp::BitAnd, Number::Float(1.0), Number::Int(1)).is_err());
        assert!(apply_binary(BinaryOp::ShiftLeft, Number::Int(1), Number::Int(200)).is_err());
    }

    #[test]
    fn address_arithmetic_is_checked() {
        assert_eq!(offset_address(0x100, -0x10).unwrap(), 0xF0);
        assert!(offset_address(0x10, -0x20).is_err());
        assert!(offset_address(u32::MAX, 1).is_err());
        assert!(offset_address(1, i128::from(u64::MAX)).is_err());
    }
}
