//! Live expression inspection over [`SymbolDb`] + [`PureVisualizers`] + [`AdmittedMemoryReader`].

use std::collections::HashMap;

use symbols::{
    child_expr_at, classify_scalar_kind, format_bit_range, parse, Evaluated, FormatOptions,
    InspectNode, MemoryReader, Place, Scalar, SymbolDb, SymbolError, TypeKind,
};

use super::{AdmittedMemoryReader, PureVisualizers, ReadAdmissionBudget, RenderMode};
use crate::CatalogResult;

const SUMMARY_LIMIT: u64 = 128;
const COALESCE_LIMIT: usize = 256;
const SUMMARY_OPTIONS: FormatOptions = FormatOptions {
    max_elements: 8,
    max_depth: 1,
};

/// Caches one pre-fetched contiguous object block so multi-element visualizers
/// (e.g. `Eigen::Matrix<float, 6, 7>`, `std::array<unit_t, 7>`) execute 1 bus
/// read instead of N per-element reads.
struct CoalescedReader<'a, 'b> {
    inner: &'a mut AdmittedMemoryReader<'b>,
    block: Option<(u32, Vec<u8>)>,
}

impl<'a, 'b> CoalescedReader<'a, 'b> {
    fn new(inner: &'a mut AdmittedMemoryReader<'b>, db: &SymbolDb, place: Place) -> Self {
        let block = db
            .place_size(&place)
            .ok()
            .and_then(|sz| usize::try_from(sz).ok())
            .filter(|&len| (1..=COALESCE_LIMIT).contains(&len))
            .and_then(|len| {
                let mut buf = vec![0u8; len];
                inner
                    .read(place.addr, &mut buf)
                    .ok()
                    .map(|()| (place.addr, buf))
            });
        Self { inner, block }
    }
}

impl MemoryReader for CoalescedReader<'_, '_> {
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), String> {
        if let Some((base, bytes)) = &self.block {
            if let Some(off) = addr.checked_sub(*base).map(|s| s as usize) {
                if off.checked_add(buf.len()).is_some_and(|e| e <= bytes.len()) {
                    buf.copy_from_slice(&bytes[off..off + buf.len()]);
                    return Ok(());
                }
            }
        }
        self.inner.read(addr, buf)
    }
}

/// Scratch values are scoped to one database and one memory snapshot.
#[derive(Default)]
pub struct LivePaths {
    roots: HashMap<String, (Evaluated, bool)>,
    children: HashMap<(String, Vec<String>), Children>,
}

struct Children {
    arrow: bool,
    dynamic: bool,
    fields: Vec<(String, Place)>,
}

/// Resolved descriptor. Only fixed locations may survive a refresh.
#[derive(Clone)]
pub struct PreparedInspect {
    node: InspectNode,
    place: Option<Place>,
    remaining: ReadAdmissionBudget,
}

impl PreparedInspect {
    pub fn place(&self) -> Option<Place> {
        self.place
    }
    pub fn fixed(&self) -> bool {
        self.place.is_some() && !self.node.dynamic
    }
    pub fn span(&self) -> Option<(u32, usize)> {
        Some((self.place?.addr, self.node.size? as usize))
    }
}

impl PureVisualizers {
    /// Evaluate `expr` (and optional child `path`) against a bounded `memory` reader,
    /// rendering its live value and optional one-level children into [`InspectNode`].
    #[allow(clippy::too_many_arguments)]
    pub fn inspect_live(
        &self,
        db: &SymbolDb,
        memory: &mut dyn MemoryReader,
        expr: &str,
        path: &[String],
        max_depth: usize,
        max_children: usize,
        budget: ReadAdmissionBudget,
    ) -> CatalogResult<InspectNode> {
        let prepared =
            self.prepare_live(db, memory, expr, path, budget, &mut LivePaths::default())?;
        self.render_live(db, memory, prepared, max_depth, max_children)
    }

    pub fn prepare_live(
        &self,
        db: &SymbolDb,
        memory: &mut dyn MemoryReader,
        expr: &str,
        path: &[String],
        budget: ReadAdmissionBudget,
        paths: &mut LivePaths,
    ) -> CatalogResult<PreparedInspect> {
        let mut reader = AdmittedMemoryReader::new(memory, budget);
        let (evaluated, mut dynamic) = if let Some(root) = paths.roots.get(expr) {
            *root
        } else {
            let result = db.evaluate_virtual(&parse(expr)?, &mut reader, Some(self));
            if let Some(err) = reader.take_budget_error() {
                return Err(err);
            }
            let root = (result?, reader.reads_used() > 0);
            paths.roots.insert(expr.to_owned(), root);
            root
        };
        let mut location = None;
        let node = match evaluated {
            Evaluated::Value(number) => {
                if !path.is_empty() {
                    return Err(SymbolError::Type("computed value has no children".into()).into());
                }
                let (raw_hex, size, scalar_kind) = number.display_meta();
                InspectNode {
                    name: expr.to_owned(),
                    expr: expr.to_owned(),
                    size: Some(size),
                    scalar_kind: Some(scalar_kind),
                    value: Some(number.to_string()),
                    raw_hex: Some(raw_hex),
                    dynamic: true,
                    ..InspectNode::default()
                }
            }
            Evaluated::Address { value, target } => {
                if !path.is_empty() {
                    return Err(SymbolError::Type("address value has no children".into()).into());
                }
                let hex = format!("{value:#010x}");
                InspectNode {
                    name: expr.to_owned(),
                    expr: expr.to_owned(),
                    type_name: format!("{}*", db.type_name(target)),
                    size: Some(4),
                    scalar_kind: Some("pointer"),
                    value: Some(hex.clone()),
                    raw_hex: Some(hex),
                    ..InspectNode::default()
                }
            }
            Evaluated::Place(mut place) => {
                let mut expression = expr.to_owned();
                for (depth, seg) in path.iter().enumerate() {
                    let key = (expr.to_owned(), path[..depth].to_vec());
                    let children = match paths.children.entry(key) {
                        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            let cur = db.through_references(place, &mut reader)?;
                            let arrow = matches!(db.strip(cur.ty)?.1.kind, TypeKind::Pointer(_));
                            let fields = self.live_children_inner(db, &mut reader, cur)?;
                            if let Some(err) = reader.take_budget_error() {
                                return Err(err);
                            }
                            entry.insert(Children {
                                arrow,
                                fields,
                                dynamic: dynamic || reader.reads_used() > 0,
                            })
                        }
                    };
                    dynamic |= children.dynamic;
                    place = children
                        .fields
                        .iter()
                        .find(|(name, _)| name == seg)
                        .ok_or_else(|| {
                            SymbolError::Type(format!("inactive or missing child {seg}"))
                        })?
                        .1;
                    expression = child_expr_at(&expression, seg, children.arrow);
                }
                let name = path.last().map_or(expr, String::as_str).to_owned();
                let declared_type = db.type_name(place.ty);
                dynamic |= matches!(db.strip(place.ty)?.1.kind, TypeKind::Reference(_));
                place = db.through_references(place, &mut reader)?;
                dynamic |= reader.reads_used() > 0;
                let mut node = describe_place(db, name, expression, place, declared_type, dynamic)?;
                if Scalar::of(db, &place).is_some() {
                    node.plottable = !dynamic
                        && place.bits.is_none()
                        && parse(&node.expr)
                            .ok()
                            .and_then(|e| db.static_place_virtual(&e, Some(self)).ok())
                            .is_some_and(|(_, p)| p == place);
                }
                location = Some(place);
                node
            }
        };
        if let Some(err) = reader.take_budget_error() {
            return Err(err);
        }
        Ok(PreparedInspect {
            node,
            place: location,
            remaining: ReadAdmissionBudget {
                max_reads: budget.max_reads - reader.reads_used(),
                max_bytes: budget.max_bytes - reader.bytes_used(),
            },
        })
    }

    pub fn render_live(
        &self,
        db: &SymbolDb,
        memory: &mut dyn MemoryReader,
        prepared: PreparedInspect,
        max_depth: usize,
        max_children: usize,
    ) -> CatalogResult<InspectNode> {
        let PreparedInspect {
            mut node,
            place,
            remaining,
        } = prepared;
        let Some(place) = place else { return Ok(node) };
        let reader = &mut AdmittedMemoryReader::new(memory, remaining);
        let mut kids: Option<Vec<(String, Place)>> = None;
        if let Some(scalar) = Scalar::of(db, &place) {
            node.raw_hex = scalar.read_raw_hex(&place, reader);
            node.value = Some(db.render_place(&place, reader, &FormatOptions::default())?);
            if node.scalar_kind == Some("pointer") {
                let list = self.live_children_inner(db, reader, place)?;
                node.expandable = !list.is_empty();
                kids = Some(list);
            } else {
                node.expandable = false;
            }
        } else {
            let mut coalesced = CoalescedReader::new(reader, db, place);
            let vis = self.run(db, &mut coalesced, place, RenderMode::Display, 0);
            let (summary, vis_children) = vis.map_or((None, None), |v| (v.summary, v.children));
            let list = match vis_children {
                Some(list) => list,
                None => db.children(&place, &mut coalesced)?,
            };
            node.expandable = !list.is_empty();
            node.value = Some(match summary {
                Some(text) => text,
                None if db.place_size(&place).is_ok_and(|sz| sz <= SUMMARY_LIMIT) => db
                    .render_place(&place, &mut coalesced, &SUMMARY_OPTIONS)
                    .unwrap_or_else(|_| if node.expandable { "{...}" } else { "{}" }.to_owned()),
                None => if node.expandable { "{...}" } else { "{}" }.to_owned(),
            });
            drop(coalesced);
            if let Some(err) = reader.take_budget_error() {
                return Err(err);
            }
            // A summary read does not make a fixed object address dynamic.
            // Descendants are resolved again if their path reads memory.
            kids = Some(list);
        }

        if let Some(err) = reader.take_budget_error() {
            return Err(err);
        }
        if max_depth > 0 {
            let limit = if max_children == 0 { 128 } else { max_children };
            let deref_ptr = matches!(db.strip(place.ty)?.1.kind, TypeKind::Pointer(_));
            let list = match kids {
                Some(list) => list,
                None => self.live_children_inner(db, reader, place)?,
            };
            node.children = list
                .into_iter()
                .take(limit)
                .map(|(cname, cplace)| {
                    let cexpr = child_expr_at(&node.expr, &cname, deref_ptr);
                    let ctype = db.type_name(cplace.ty);
                    describe_place(db, cname, cexpr, cplace, ctype, node.dynamic)
                })
                .collect::<CatalogResult<Vec<_>>>()?;
        }
        if let Some(err) = reader.take_budget_error() {
            return Err(err);
        }
        Ok(node)
    }
}

fn describe_place(
    db: &SymbolDb,
    name: String,
    expr: String,
    place: Place,
    type_name: String,
    dynamic: bool,
) -> CatalogResult<InspectNode> {
    let (_, info) = db.strip(place.ty)?;
    let is_ref = matches!(info.kind, TypeKind::Reference(_));
    let raw_address = (!is_ref).then_some(place.addr);
    Ok(InspectNode {
        name,
        expr,
        type_name,
        address: raw_address.map(|a| format!("{a:#010x}")),
        raw_address,
        size: raw_address.and_then(|_| db.place_size(&place).ok()?.try_into().ok()),
        bit_range: format_bit_range(&place),
        scalar_kind: (!is_ref)
            .then(|| classify_scalar_kind(db, &place))
            .flatten(),
        expandable: place.bits.is_none()
            && matches!(
                info.kind,
                TypeKind::Pointer(Some(_))
                    | TypeKind::Reference(Some(_))
                    | TypeKind::Struct { .. }
                    | TypeKind::Array { .. }
            ),
        deref_requires_target: matches!(info.kind, TypeKind::Pointer(_) | TypeKind::Reference(_)),
        dynamic: dynamic || is_ref,
        ..InspectNode::default()
    })
}
