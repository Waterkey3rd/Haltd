//! Live expression inspection over [`SymbolDb`] + [`PureVisualizers`] + [`AdmittedMemoryReader`].

use symbols::{
    child_expr, classify_scalar_kind, format_bit_range, parse, Evaluated, FormatOptions,
    InspectNode, MemoryReader, Place, Scalar, SymbolDb, SymbolError, TypeKind,
};

use super::{AdmittedMemoryReader, PureVisualizers, ReadAdmissionBudget, RenderMode};
use crate::CatalogResult;

const SUMMARY_LIMIT: u64 = 128;
const SUMMARY_OPTIONS: FormatOptions = FormatOptions {
    max_elements: 8,
    max_depth: 1,
};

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
        let parsed = parse(expr)?;
        let mut reader = AdmittedMemoryReader::new(memory, budget);
        let evaluated = db.evaluate_virtual(&parsed, &mut reader, Some(self));
        if let Some(err) = reader.take_budget_error() {
            return Err(err);
        }
        match evaluated? {
            Evaluated::Value(number) => {
                if !path.is_empty() {
                    return Err(SymbolError::Type("computed value has no children".into()).into());
                }
                let (raw_hex, size, scalar_kind) = number.display_meta();
                Ok(InspectNode {
                    name: expr.to_owned(),
                    expr: expr.to_owned(),
                    size: Some(size),
                    scalar_kind: Some(scalar_kind),
                    value: Some(number.to_string()),
                    raw_hex: Some(raw_hex),
                    dynamic: true,
                    ..InspectNode::default()
                })
            }
            Evaluated::Address { value, target } => {
                if !path.is_empty() {
                    return Err(SymbolError::Type("address value has no children".into()).into());
                }
                let hex = format!("{value:#010x}");
                Ok(InspectNode {
                    name: expr.to_owned(),
                    expr: expr.to_owned(),
                    type_name: format!("{}*", db.type_name(target)),
                    size: Some(4),
                    scalar_kind: Some("pointer"),
                    value: Some(hex.clone()),
                    raw_hex: Some(hex),
                    ..InspectNode::default()
                })
            }
            Evaluated::Place(place) => {
                self.inspect_live_place(db, &mut reader, expr, place, path, max_depth, max_children)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn inspect_live_place(
        &self,
        db: &SymbolDb,
        reader: &mut AdmittedMemoryReader<'_>,
        expr: &str,
        mut place: Place,
        path: &[String],
        max_depth: usize,
        max_children: usize,
    ) -> CatalogResult<InspectNode> {
        let mut expression = expr.to_owned();
        for seg in path {
            place = self
                .live_children_inner(db, reader, place)?
                .into_iter()
                .find(|(n, _)| n == seg)
                .ok_or_else(|| SymbolError::Type(format!("inactive or missing child {seg}")))?
                .1;
            expression = child_expr(&expression, seg);
        }
        let name = path.last().map_or(expr, String::as_str).to_owned();
        let declared_type = db.type_name(place.ty);
        let is_ref = matches!(db.strip(place.ty)?.1.kind, TypeKind::Reference(_));
        place = db.through_references(place, reader)?;
        let dynamic = is_ref || reader.reads_used() > 0;

        let mut node = describe_place(db, name, expression, place, declared_type, dynamic)?;
        let mut kids: Option<Vec<(String, Place)>> = None;

        if let Some(scalar) = Scalar::of(db, &place) {
            node.plottable = !dynamic
                && place.bits.is_none()
                && parse(&node.expr)
                    .ok()
                    .and_then(|e| db.static_place_virtual(&e, Some(self)).ok())
                    .is_some_and(|(_, p)| p == place);
            node.raw_hex = scalar.read_raw_hex(&place, reader);
            node.value = Some(db.render_place(&place, reader, &FormatOptions::default())?);
            if node.scalar_kind == Some("pointer") {
                let list = db.children(&place, reader)?;
                node.expandable = !list.is_empty();
                kids = Some(list);
            } else {
                node.expandable = false;
            }
        } else {
            let vis = self.run(db, reader, place, RenderMode::Display, 0);
            if let Some(err) = reader.take_budget_error() {
                return Err(err);
            }
            let (summary, vis_children) = vis.map_or((None, None), |v| (v.summary, v.children));
            let list = match vis_children {
                Some(list) => list,
                None => db.children(&place, reader)?,
            };
            node.expandable = !list.is_empty();
            node.value = Some(match summary {
                Some(text) => text,
                None if db.place_size(&place).is_ok_and(|sz| sz <= SUMMARY_LIMIT) => db
                    .render_place(&place, reader, &SUMMARY_OPTIONS)
                    .unwrap_or_else(|_| if node.expandable { "{...}" } else { "{}" }.to_owned()),
                None => if node.expandable { "{...}" } else { "{}" }.to_owned(),
            });
            node.dynamic = dynamic || reader.reads_used() > 0;
            kids = Some(list);
        }

        if let Some(err) = reader.take_budget_error() {
            return Err(err);
        }
        if max_depth > 0 {
            let limit = if max_children == 0 { 128 } else { max_children };
            let list = match kids {
                Some(list) => list,
                None => self.live_children_inner(db, reader, place)?,
            };
            node.children = list
                .into_iter()
                .take(limit)
                .map(|(cname, cplace)| {
                    let cexpr = child_expr(&node.expr, &cname);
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
