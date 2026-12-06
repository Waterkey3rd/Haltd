//! Pure-static ELF & DWARF inspection without touching probe memory.

use std::cmp::Reverse;
use std::collections::HashSet;

use object::{Object, ObjectSection, SectionFlags, SectionKind};
use serde::Serialize;

use crate::db::{GlobalCompletion, SymbolDb};
use crate::expr::{
    apply_binary, apply_cast, apply_unary, offset_address, parse, Expr, Place, VirtualMembers,
};
use crate::scalar::{Number, Scalar};
use crate::types::{BaseEncoding, TypeKind, TypeRef};
use crate::{MemoryReader, Result, SymbolError};

struct NoMemory;

impl MemoryReader for NoMemory {
    fn read(&mut self, _addr: u32, _buf: &mut [u8]) -> std::result::Result<(), String> {
        Err("offline inspection cannot read target memory".to_owned())
    }
}

fn is_executable_child_name(name: &str) -> bool {
    if name == "*" || name.starts_with('<') {
        return true;
    }
    if let Some(inner) = name.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner.parse::<i64>().is_ok();
    }
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && !bytes[0].is_ascii_digit()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

const MAX_STATIC_LEAVES: usize = 64;
const MAX_STATIC_DEPTH: usize = 12;
const DEFAULT_MAX_CHILDREN: usize = 256;

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InspectNode {
    pub name: String,
    pub expr: String,
    #[serde(rename = "type")]
    pub type_name: String,
    pub address: Option<String>,
    pub raw_address: Option<u32>,
    pub size: Option<u32>,
    pub bit_range: Option<String>,
    pub scalar_kind: Option<&'static str>,
    pub expandable: bool,
    pub plottable: bool,
    pub deref_requires_target: bool,
    pub children: Vec<InspectNode>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InspectLeaf {
    pub expr: String,
    #[serde(rename = "type")]
    pub type_name: String,
    pub address: String,
    pub raw_address: u32,
    pub size: u32,
    pub bit_range: Option<String>,
    pub scalar_kind: &'static str,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SectionSize {
    pub name: String,
    pub address: String,
    pub raw_address: u32,
    pub size: u64,
    pub region: &'static str,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SymbolSizeEntry {
    pub name: String,
    pub address: String,
    pub size: u32,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ElfSizeReport {
    pub flash_bytes: u64,
    pub ram_bytes: u64,
    pub sections: Vec<SectionSize>,
    pub largest_globals: Vec<SymbolSizeEntry>,
    pub largest_functions: Vec<SymbolSizeEntry>,
}

enum StaticEval {
    Place {
        expr: String,
        name: String,
        place: Place,
    },
    Value(Number),
    Address {
        label: String,
        value: u32,
        target: TypeRef,
    },
}

fn format_bit_range(place: &Place) -> Option<String> {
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

fn joined_expr(parent: &str, child: &str) -> String {
    if child.starts_with('[') {
        format!("{parent}{child}")
    } else if child.starts_with('<') || child == "*" || child == "<anonymous>" {
        parent.to_owned()
    } else {
        format!("{parent}.{child}")
    }
}

fn classify_scalar_kind(db: &SymbolDb, place: &Place) -> Option<&'static str> {
    let _scalar = Scalar::of(db, place)?;
    let (_, info) = db.strip(place.ty).ok()?;
    Some(match &info.kind {
        TypeKind::Base(BaseEncoding::Bool) => "bool",
        TypeKind::Base(BaseEncoding::Float) => "float",
        TypeKind::Pointer(_) | TypeKind::Reference(_) => "pointer",
        TypeKind::Enum { .. } => "enum",
        TypeKind::Base(BaseEncoding::Signed | BaseEncoding::SignedChar) => "signed",
        _ => "unsigned",
    })
}

impl SymbolDb {
    fn static_eval(
        &self,
        expr: &Expr,
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<StaticEval> {
        match expr {
            Expr::Integer(value) => Ok(StaticEval::Value(Number::Int(*value))),
            Expr::Float(value) => Ok(StaticEval::Value(Number::Float(*value))),
            Expr::Unary(op, inner) => {
                let StaticEval::Value(val) = self.static_eval(inner, virtuals)? else {
                    return Err(SymbolError::Type(
                        "offline evaluation cannot read target memory".to_owned(),
                    ));
                };
                apply_unary(*op, val).map(StaticEval::Value)
            }
            Expr::Binary(op, left, right) => {
                let (StaticEval::Value(l), StaticEval::Value(r)) = (
                    self.static_eval(left, virtuals)?,
                    self.static_eval(right, virtuals)?,
                ) else {
                    return Err(SymbolError::Type(
                        "offline evaluation cannot read target memory".to_owned(),
                    ));
                };
                apply_binary(*op, l, r).map(StaticEval::Value)
            }
            Expr::Cast(cast, inner) => {
                let StaticEval::Value(val) = self.static_eval(inner, virtuals)? else {
                    return Err(SymbolError::Type(
                        "offline evaluation cannot read target memory".to_owned(),
                    ));
                };
                Ok(StaticEval::Value(apply_cast(*cast, val)))
            }
            Expr::PointerCast { type_name, expr } => {
                let addr_val = match self.static_eval(expr, virtuals)? {
                    StaticEval::Value(Number::Int(n)) => n,
                    StaticEval::Address { value, .. } => i128::from(value),
                    _ => {
                        return Err(SymbolError::Type(
                            "pointer cast requires a constant integer address offline".to_owned(),
                        ))
                    }
                };
                let addr = u32::try_from(addr_val).map_err(|_| {
                    SymbolError::Type(format!(
                        "address {addr_val:#x} is outside the 32-bit address space"
                    ))
                })?;
                let target = self.resolve_type_name(type_name)?;
                Ok(StaticEval::Address {
                    label: format!("({type_name}*){addr:#010x}"),
                    value: addr,
                    target,
                })
            }
            Expr::AddressOf(inner) => {
                let (expr_str, _, place) = self.static_place_named(inner, virtuals)?;
                if place.bits.is_some() {
                    return Err(SymbolError::Type(
                        "cannot take the address of a bit-field".to_owned(),
                    ));
                }
                Ok(StaticEval::Address {
                    label: format!("&{expr_str}"),
                    value: place.addr,
                    target: place.ty,
                })
            }
            Expr::Path(name) => {
                let variable = self.find_variable(name)?;
                let ty = self.variable_type(&variable)?.ok_or_else(|| {
                    SymbolError::Type(format!("{} has no type information", variable.name))
                })?;
                Ok(StaticEval::Place {
                    expr: variable.name.clone(),
                    name: variable.name,
                    place: Place::new(variable.addr, ty),
                })
            }
            Expr::Member(base, field) => {
                let (base_expr, _, place) = self.static_place_named(base, virtuals)?;
                let (_, info) = self.strip(place.ty)?;
                if matches!(info.kind, TypeKind::Reference(_)) {
                    return Err(SymbolError::Type(
                        "dereferencing a reference requires a connected target".to_owned(),
                    ));
                }
                let mut no_mem = NoMemory;
                let child = self.or_virtual(
                    self.member(place, field),
                    place,
                    field,
                    &mut no_mem,
                    virtuals,
                )?;
                Ok(StaticEval::Place {
                    expr: format!("{base_expr}.{field}"),
                    name: field.clone(),
                    place: child,
                })
            }
            Expr::Arrow(base, field) => match self.static_eval(base, virtuals)? {
                StaticEval::Address {
                    label,
                    value,
                    target,
                } => {
                    let pointee = Place::new(value, target);
                    let mut no_mem = NoMemory;
                    let child = self.or_virtual(
                        self.member(pointee, field),
                        pointee,
                        field,
                        &mut no_mem,
                        virtuals,
                    )?;
                    Ok(StaticEval::Place {
                        expr: format!("({label})->{field}"),
                        name: field.clone(),
                        place: child,
                    })
                }
                _ => Err(SymbolError::Type(
                    "pointer dereference requires a connected target".to_owned(),
                )),
            },
            Expr::Index(base, index) => match self.static_eval(base, virtuals)? {
                StaticEval::Address {
                    label,
                    value,
                    target,
                } => {
                    let stride = self.size_of(target, 0)?;
                    let addr = offset_address(value, *index * stride as i64)?;
                    Ok(StaticEval::Place {
                        expr: format!("({label})[{index}]"),
                        name: format!("[{index}]"),
                        place: Place::new(addr, target),
                    })
                }
                StaticEval::Place {
                    expr: base_expr,
                    place,
                    ..
                } => {
                    let (_, info) = self.strip(place.ty)?;
                    let child = match &info.kind {
                        TypeKind::Array {
                            element: Some(element),
                            dimensions,
                        } => {
                            let remaining = &dimensions[place.consumed..];
                            if let Some(Some(count)) = remaining.first() {
                                if *index < 0 || *index as u64 >= *count {
                                    return Err(SymbolError::Type(format!(
                                        "index {index} is out of range for {}",
                                        self.type_name(place.ty)
                                    )));
                                }
                            }
                            let mut stride = self.size_of(*element, 0)?;
                            for dimension in remaining.iter().skip(1) {
                                stride *= dimension.unwrap_or(0);
                            }
                            let addr = offset_address(place.addr, *index * stride as i64)?;
                            if remaining.len() <= 1 {
                                Place::new(addr, *element)
                            } else {
                                Place {
                                    addr,
                                    ty: place.ty,
                                    consumed: place.consumed + 1,
                                    bits: None,
                                }
                            }
                        }
                        TypeKind::Pointer(_) | TypeKind::Reference(_) => {
                            return Err(SymbolError::Type(
                                "indexing a pointer requires a connected target".to_owned(),
                            ));
                        }
                        _ => {
                            let mut no_mem = NoMemory;
                            self.or_virtual_index(
                                Err(SymbolError::Type(format!(
                                    "cannot index {}",
                                    self.type_name(place.ty)
                                ))),
                                place,
                                *index,
                                &mut no_mem,
                                virtuals,
                            )?
                        }
                    };
                    Ok(StaticEval::Place {
                        expr: format!("{base_expr}[{index}]"),
                        name: format!("[{index}]"),
                        place: child,
                    })
                }
                StaticEval::Value(_) => Err(SymbolError::Type(
                    "a computed value has no storage".to_owned(),
                )),
            },
            Expr::Deref(inner) => match self.static_eval(inner, virtuals)? {
                StaticEval::Address {
                    label,
                    value,
                    target,
                } => Ok(StaticEval::Place {
                    expr: format!("*{label}"),
                    name: format!("*{label}"),
                    place: Place::new(value, target),
                }),
                _ => Err(SymbolError::Type(
                    "pointer dereference requires a connected target".to_owned(),
                )),
            },
            Expr::IndexBy(_, _) => Err(SymbolError::Type(
                "dynamic indexing requires a connected target".to_owned(),
            )),
        }
    }

    fn static_place_named(
        &self,
        expr: &Expr,
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<(String, String, Place)> {
        match self.static_eval(expr, virtuals)? {
            StaticEval::Place { expr, name, place } => Ok((expr, name, place)),
            StaticEval::Address { .. } => Err(SymbolError::Type(
                "the result of '&' has no storage; dereference it first".to_owned(),
            )),
            StaticEval::Value(_) => Err(SymbolError::Type(
                "a computed value has no storage".to_owned(),
            )),
        }
    }

    /// Resolve an expression to a storage location purely from ELF/DWARF without a probe.
    pub fn static_place(&self, expr: &Expr) -> Result<(String, Place)> {
        self.static_place_virtual(expr, None)
    }

    /// Like [`Self::static_place`], also consulting virtual members (such as visualizer rules).
    pub fn static_place_virtual(
        &self,
        expr: &Expr,
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<(String, Place)> {
        let (canonical, _, place) = self.static_place_named(expr, virtuals)?;
        Ok((canonical, place))
    }

    fn raw_static_children(&self, place: &Place, limit: usize) -> Result<Vec<(String, Place)>> {
        if place.bits.is_some() {
            return Ok(Vec::new());
        }
        let (_, info) = self.strip(place.ty)?;
        let mut children = Vec::new();
        match &info.kind {
            TypeKind::Struct { members, .. } => {
                for member in members.iter().take(limit) {
                    let Some(ty) = member.ty else { continue };
                    let name = match (&member.name, member.is_base) {
                        (_, true) => format!("<{}>", self.type_name(ty)),
                        (Some(name), false) => name.clone(),
                        (None, false) => "<anonymous>".to_owned(),
                    };
                    children.push((
                        name,
                        Place {
                            addr: offset_address(place.addr, member.offset as i64)?,
                            ty,
                            consumed: 0,
                            bits: member.bits,
                        },
                    ));
                }
            }
            TypeKind::Array {
                element: Some(element),
                dimensions,
            } => {
                let remaining = &dimensions[place.consumed.min(dimensions.len())..];
                let count = remaining.first().copied().flatten().unwrap_or(0);
                let mut stride = self.size_of(*element, 0)? as u32;
                for dimension in remaining.iter().skip(1) {
                    stride = stride.saturating_mul(dimension.unwrap_or(0) as u32);
                }
                for index in 0..count.min(limit as u64) {
                    let addr = offset_address(place.addr, (index as i64) * i64::from(stride))?;
                    let child = if remaining.len() <= 1 {
                        Place::new(addr, *element)
                    } else {
                        Place {
                            addr,
                            ty: place.ty,
                            consumed: place.consumed + 1,
                            bits: None,
                        }
                    };
                    children.push((format!("[{index}]"), child));
                }
            }
            _ => {}
        }
        Ok(children)
    }

    fn static_children(
        &self,
        place: &Place,
        max_children: usize,
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<Vec<(String, Place)>> {
        if place.bits.is_some() {
            return Ok(Vec::new());
        }
        let limit = if max_children == 0 {
            DEFAULT_MAX_CHILDREN
        } else {
            max_children
        };
        if let Some(mut children) = virtuals
            .and_then(|v| {
                let mut no_mem = NoMemory;
                v.children(self, *place, &mut no_mem)
            })
            .filter(|c| !c.is_empty())
        {
            children.truncate(limit);
            return Ok(children);
        }
        self.raw_static_children(place, limit)
    }

    fn collect_static_leaves(
        &self,
        expr: &str,
        place: Place,
        depth: usize,
        virtuals: Option<&dyn VirtualMembers>,
        out: &mut Vec<InspectLeaf>,
    ) {
        if out.len() >= MAX_STATIC_LEAVES || depth > MAX_STATIC_DEPTH {
            return;
        }
        if let Some(scalar) = Scalar::of(self, &place) {
            let scalar_kind = classify_scalar_kind(self, &place).unwrap_or("unsigned");
            out.push(InspectLeaf {
                expr: expr.to_owned(),
                type_name: self.type_name(place.ty),
                address: format!("{:#010x}", place.addr),
                raw_address: place.addr,
                size: scalar.size,
                bit_range: format_bit_range(&place),
                scalar_kind,
            });
            return;
        }
        let children = match virtuals
            .and_then(|v| {
                let mut no_mem = NoMemory;
                v.children(self, place, &mut no_mem)
            })
            .filter(|c| {
                !c.is_empty()
                    && c.iter()
                        .all(|(child_name, _)| is_executable_child_name(child_name))
            }) {
            Some(mut virtual_children) => {
                virtual_children.truncate(MAX_STATIC_LEAVES);
                virtual_children
            }
            None => {
                let Ok(raw) = self.raw_static_children(&place, MAX_STATIC_LEAVES) else {
                    return;
                };
                raw
            }
        };
        for (name, child_place) in children {
            let child_expr = joined_expr(expr, &name);
            self.collect_static_leaves(&child_expr, child_place, depth + 1, virtuals, out);
        }
    }

    /// Inspect an expression's type layout and static addresses offline.
    pub fn inspect_expression(
        &self,
        expr_str: &str,
        max_depth: usize,
        max_children: usize,
    ) -> Result<InspectNode> {
        self.inspect_expression_virtual(expr_str, max_depth, max_children, None)
    }

    /// Like [`Self::inspect_expression`], also consulting virtual members.
    pub fn inspect_expression_virtual(
        &self,
        expr_str: &str,
        max_depth: usize,
        max_children: usize,
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<InspectNode> {
        let parsed = parse(expr_str)?;
        let (canonical, name, place) = self.static_place_named(&parsed, virtuals)?;
        self.build_inspect_node(name, canonical, place, 0, max_depth, max_children, virtuals)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_inspect_node(
        &self,
        name: String,
        expr: String,
        place: Place,
        depth: usize,
        max_depth: usize,
        max_children: usize,
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<InspectNode> {
        let type_name = self.type_name(place.ty);
        let size = self
            .place_size(&place)
            .ok()
            .and_then(|s| u32::try_from(s).ok());
        let bit_range = format_bit_range(&place);
        let scalar_kind = classify_scalar_kind(self, &place);
        let (_, info) = self.strip(place.ty)?;
        let deref_requires_target =
            matches!(info.kind, TypeKind::Pointer(_) | TypeKind::Reference(_));

        let display_children = if deref_requires_target {
            Vec::new()
        } else {
            self.static_children(&place, max_children, virtuals)?
        };
        let expandable = !display_children.is_empty();

        let mut leaves = Vec::new();
        self.collect_static_leaves(&expr, place, 0, virtuals, &mut leaves);
        let plottable = !leaves.is_empty() && parse(&expr).is_ok();

        let mut children = Vec::new();
        if depth < max_depth && !display_children.is_empty() {
            for (child_name, child_place) in display_children {
                let child_expr = joined_expr(&expr, &child_name);
                children.push(self.build_inspect_node(
                    child_name,
                    child_expr,
                    child_place,
                    depth + 1,
                    max_depth,
                    max_children,
                    virtuals,
                )?);
            }
        }

        Ok(InspectNode {
            name,
            expr,
            type_name,
            address: Some(format!("{:#010x}", place.addr)),
            raw_address: Some(place.addr),
            size,
            bit_range,
            scalar_kind,
            expandable,
            plottable,
            deref_requires_target,
            children,
        })
    }

    /// Extract sampleable scalar leaves from an expression purely statically.
    pub fn inspect_leaves(&self, expr_str: &str) -> Result<Vec<InspectLeaf>> {
        self.inspect_leaves_virtual(expr_str, None)
    }

    /// Like [`Self::inspect_leaves`], also consulting virtual members.
    pub fn inspect_leaves_virtual(
        &self,
        expr_str: &str,
        virtuals: Option<&dyn VirtualMembers>,
    ) -> Result<Vec<InspectLeaf>> {
        let parsed = parse(expr_str)?;
        let (canonical, _, place) = self.static_place_named(&parsed, virtuals)?;
        let mut leaves = Vec::new();
        self.collect_static_leaves(&canonical, place, 0, virtuals, &mut leaves);
        if leaves.is_empty() {
            return Err(SymbolError::Type(format!(
                "{expr_str} has no numeric value to sample"
            )));
        }
        Ok(leaves)
    }

    /// List global/static variables, optionally filtered by case-insensitive substring.
    pub fn list_globals(&self, filter: Option<&str>, limit: usize) -> Vec<GlobalCompletion> {
        let query = filter.map(str::trim).filter(|s| !s.is_empty());
        if let Some(q) = query {
            return self.complete_globals(q, if limit == 0 { 100 } else { limit });
        }
        let max_items = if limit == 0 { 200 } else { limit };
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for entry in &self.index.globals {
            let name = self.index.str(entry.name);
            if name.is_empty() || name.starts_with("_GLOBAL__") || name.starts_with('$') {
                continue;
            }
            if !seen.insert((name, entry.addr)) {
                continue;
            }
            let var = self.make_variable(entry);
            let type_name = self
                .variable_type(&var)
                .ok()
                .flatten()
                .map(|ty| self.type_name(ty))
                .unwrap_or_default();
            out.push(GlobalCompletion {
                name: name.to_owned(),
                type_name,
                addr: entry.addr,
            });
            if out.len() >= max_items {
                break;
            }
        }
        out
    }

    /// Summarize ELF Flash/RAM section usage and top-N largest globals/functions.
    pub fn section_sizes(&self, top_n: usize) -> Result<ElfSizeReport> {
        let object = object::File::parse(&*self._map)
            .map_err(|error| SymbolError::Object(error.to_string()))?;

        let mut flash_bytes = 0u64;
        let mut ram_bytes = 0u64;
        let mut sections = Vec::new();

        for section in object.sections() {
            let size = section.size();
            if size == 0 {
                continue;
            }
            let SectionFlags::Elf { sh_flags, .. } = section.flags() else {
                continue;
            };
            if (sh_flags & object::elf::SHF_ALLOC) == object::elf::SectionFlags(0) {
                continue;
            }
            let name = section.name().unwrap_or("<unknown>").to_owned();
            let raw_addr = u32::try_from(section.address()).unwrap_or(0);
            let is_write = (sh_flags & object::elf::SHF_WRITE) != object::elf::SectionFlags(0);
            let is_exec = (sh_flags & object::elf::SHF_EXECINSTR) != object::elf::SectionFlags(0);
            let region = match section.kind() {
                SectionKind::Text
                | SectionKind::ReadOnlyData
                | SectionKind::ReadOnlyString
                | SectionKind::ReadOnlyDataWithRel => {
                    flash_bytes += size;
                    "flash"
                }
                SectionKind::Data => {
                    // Initialized writable data occupies both Flash (LMA) and RAM (VMA).
                    flash_bytes += size;
                    ram_bytes += size;
                    "ram"
                }
                SectionKind::UninitializedData | SectionKind::Tls => {
                    ram_bytes += size;
                    "ram"
                }
                _ if is_exec || !is_write => {
                    flash_bytes += size;
                    "flash"
                }
                _ => {
                    ram_bytes += size;
                    "ram"
                }
            };
            sections.push(SectionSize {
                name,
                address: format!("{raw_addr:#010x}"),
                raw_address: raw_addr,
                size,
                region,
            });
        }

        let top = if top_n == 0 { 20 } else { top_n };

        let mut seen_globals = HashSet::new();
        let mut largest_globals: Vec<SymbolSizeEntry> = self
            .index
            .globals
            .iter()
            .filter(|g| g.size > 0)
            .filter_map(|g| {
                let name = self.index.str(g.name);
                seen_globals
                    .insert((name, g.addr))
                    .then(|| SymbolSizeEntry {
                        name: name.to_owned(),
                        address: format!("{:#010x}", g.addr),
                        size: g.size,
                    })
            })
            .collect();
        largest_globals.sort_by(|a, b| {
            Reverse(a.size)
                .cmp(&Reverse(b.size))
                .then_with(|| a.name.cmp(&b.name))
        });
        largest_globals.truncate(top);

        let mut func_sizes = vec![0u32; self.index.functions.len()];
        for range in &self.index.ranges {
            if let Some(slot) = func_sizes.get_mut(range.function as usize) {
                *slot = slot.saturating_add(range.high.saturating_sub(range.low));
            }
        }
        let mut seen_funcs = HashSet::new();
        let mut largest_functions: Vec<SymbolSizeEntry> = self
            .index
            .functions
            .iter()
            .zip(func_sizes)
            .filter(|(_, size)| *size > 0)
            .filter_map(|(f, size)| {
                let name = self.index.str(f.name);
                seen_funcs.insert((name, f.low)).then(|| SymbolSizeEntry {
                    name: name.to_owned(),
                    address: format!("{:#010x}", f.low),
                    size,
                })
            })
            .collect();
        largest_functions.sort_by(|a, b| {
            Reverse(a.size)
                .cmp(&Reverse(b.size))
                .then_with(|| a.name.cmp(&b.name))
        });
        largest_functions.truncate(top);

        Ok(ElfSizeReport {
            flash_bytes,
            ram_bytes,
            sections,
            largest_globals,
            largest_functions,
        })
    }
}
