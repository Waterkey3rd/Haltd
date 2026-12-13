//! Parser and evaluator for variable path expressions such as
//! `ns::g_state.items[2].gain` or `*g_ptr->next`.
//!
//! Conditions can also use C arithmetic, comparisons, logic and casts to
//! scalar types. Integers are computed without wrapping, so `count - 1` is -1
//! when an unsigned `count` is 0; write a cast to get the C result.

mod eval;
mod parser;
mod resolve;

pub(crate) use eval::{apply_binary, apply_cast, apply_unary, offset_address};
pub use parser::parse;

use crate::db::SymbolDb;
use crate::scalar::Number;
use crate::types::{BitField, TypeRef};
use crate::MemoryReader;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Negate,
    Not,
    BitNot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Or,
    And,
    BitOr,
    BitXor,
    BitAnd,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    ShiftLeft,
    ShiftRight,
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
}

/// A scalar type named in a cast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CastType {
    Bool,
    Float,
    Double,
    Integer { bits: u32, signed: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Integer(i128),
    Float(f64),
    Unary(UnaryOp, Box<Expr>),
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
    Cast(CastType, Box<Expr>),
    /// `a[i]` where the index is not a literal.
    IndexBy(Box<Expr>, Box<Expr>),
    Path(String),
    Member(Box<Expr>, String),
    Arrow(Box<Expr>, String),
    Index(Box<Expr>, i64),
    Deref(Box<Expr>),
    AddressOf(Box<Expr>),
    PointerCast {
        type_name: String,
        expr: Box<Expr>,
    },
}

/// An object in target memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub addr: u32,
    pub ty: TypeRef,
    /// Array dimensions already consumed by indexing.
    pub consumed: usize,
    pub bits: Option<BitField>,
}

impl Place {
    pub fn new(addr: u32, ty: TypeRef) -> Self {
        Self {
            addr,
            ty,
            consumed: 0,
            bits: None,
        }
    }
}

/// Names a value shows without having them as C++ members, such as the `value`
/// of a `std::optional`. Consulted only after the real lookup fails.
pub trait VirtualMembers {
    /// `name` is a member name or an index written as `[3]`.
    fn member(
        &self,
        db: &SymbolDb,
        place: Place,
        name: &str,
        memory: &mut dyn MemoryReader,
    ) -> Option<Place>;

    /// Logical children for inspection and indexing checks.
    fn children(
        &self,
        _db: &SymbolDb,
        _place: Place,
        _memory: &mut dyn MemoryReader,
    ) -> Option<Vec<(String, Place)>> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Evaluated {
    Place(Place),
    /// A computed number with no storage.
    Value(Number),
    /// The result of `&expr`: a pointer value with no storage of its own.
    Address {
        value: u32,
        target: TypeRef,
    },
}

/// Result of resolving an ordered list of scoped candidate expressions against DWARF symbols.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedSymbolExpr {
    pub resolved: String,
    pub matched: bool,
    pub address: Option<u32>,
    pub type_name: Option<String>,
}
