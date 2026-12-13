use symbols::{classify_scalar, Evaluated, Expr, FormatOptions, MemoryReader, Number, Place};

use crate::codec::Scalar;
use crate::Bound;

/// Largest object summarized on every refresh.
const SUMMARY_LIMIT: u64 = 4096;
const SUMMARY_OPTIONS: FormatOptions = FormatOptions {
    max_elements: 8,
    max_depth: 2,
};

pub(super) fn is_dynamic_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Deref(_)
        | Expr::Arrow(_, _)
        | Expr::IndexBy(_, _)
        | Expr::Unary(_, _)
        | Expr::Binary(_, _, _)
        | Expr::Cast(_, _)
        | Expr::PointerCast { .. }
        | Expr::AddressOf(_) => true,
        Expr::Member(inner, _) | Expr::Index(inner, _) => is_dynamic_expr(inner),
        Expr::Path(_) | Expr::Integer(_) | Expr::Float(_) => false,
    }
}

pub(super) fn format_hex_addr(addr: u32) -> String {
    format!("{addr:#010x}")
}

pub(super) struct RenderedWatch {
    pub(super) value: String,
    pub(super) raw_hex: Option<String>,
    pub(super) scalar_kind: Option<&'static str>,
    pub(super) size: Option<u32>,
    pub(super) error: Option<String>,
}

pub(super) fn render_place_full(
    bound: &Bound,
    place: Place,
    memory: &mut dyn MemoryReader,
) -> RenderedWatch {
    let db = &bound.binding.db;
    let size = db.place_size(&place).ok().map(|s| s as u32);
    let (raw_hex, scalar_kind) = match classify_scalar(db, &place) {
        Some((scalar, kind)) => (scalar.read_raw_hex(&place, memory), Some(kind)),
        None => (None, None),
    };

    let visualized = bound
        .rules
        .lock()
        .expect("rules lock")
        .as_ref()
        .and_then(|rules| rules.apply(db, memory, place))
        .and_then(|result| result.summary);
    if let Some(summary) = visualized {
        return RenderedWatch {
            value: summary,
            raw_hex,
            scalar_kind,
            size,
            error: None,
        };
    }
    if db
        .place_size(&place)
        .map_or(true, |len| len > SUMMARY_LIMIT)
    {
        return RenderedWatch {
            value: "{...}".to_owned(),
            raw_hex,
            scalar_kind,
            size,
            error: None,
        };
    }
    match db.render_place(&place, memory, &SUMMARY_OPTIONS) {
        Ok(value) => RenderedWatch {
            value,
            raw_hex,
            scalar_kind,
            size,
            error: None,
        },
        Err(error) => RenderedWatch {
            value: String::new(),
            raw_hex: None,
            scalar_kind,
            size,
            error: Some(error.to_string()),
        },
    }
}

pub(super) fn children_of(
    bound: &Bound,
    place: Place,
    memory: &mut dyn MemoryReader,
) -> Vec<(String, Place)> {
    let db = &bound.binding.db;
    let shaped = bound
        .rules
        .lock()
        .expect("rules lock")
        .as_ref()
        .and_then(|rules| rules.apply(db, memory, place))
        .and_then(|result| result.children);
    match shaped {
        Some(children) => children,
        None => db.children(&place, memory).unwrap_or_default(),
    }
}

pub(super) fn is_expandable(bound: &Bound, place: Place, memory: &mut dyn MemoryReader) -> bool {
    !children_of(bound, place, memory).is_empty()
}

pub(super) fn resolve_evaluated(
    bound: &Bound,
    expression: &str,
    memory: &mut dyn MemoryReader,
) -> Result<Evaluated, String> {
    let parsed = symbols::parse(expression).map_err(|e| e.to_string())?;
    let rules = bound.rules.lock().expect("rules lock");
    let virtuals = rules
        .as_ref()
        .map(|rules| rules as &dyn symbols::VirtualMembers);
    bound
        .binding
        .db
        .evaluate_virtual(&parsed, memory, virtuals)
        .map_err(|e| e.to_string())
}

pub(super) enum EvaluatedTick {
    Place {
        place: Place,
        rendered: RenderedWatch,
        expandable: bool,
        writable: bool,
        type_name: String,
    },
    Computed {
        type_name: String,
        value: String,
        raw_hex: Option<String>,
        scalar_kind: Option<&'static str>,
        size: Option<u32>,
    },
}

pub(super) fn eval_for_watch(
    bound: &Bound,
    expression: &str,
    memory: &mut dyn MemoryReader,
    with_children_check: bool,
) -> Result<EvaluatedTick, String> {
    let db = &bound.binding.db;
    match resolve_evaluated(bound, expression, memory)? {
        Evaluated::Place(place) => {
            let rendered = render_place_full(bound, place, memory);
            let expandable = if with_children_check {
                is_expandable(bound, place, memory)
            } else {
                false
            };
            Ok(EvaluatedTick::Place {
                place,
                rendered,
                expandable,
                writable: Scalar::of(db, &place).is_some(),
                type_name: db.type_name(place.ty),
            })
        }
        Evaluated::Address { value, target } => Ok(EvaluatedTick::Computed {
            type_name: format!("{}*", db.type_name(target)),
            value: format_hex_addr(value),
            raw_hex: Some(format_hex_addr(value)),
            scalar_kind: Some("pointer"),
            size: Some(4),
        }),
        Evaluated::Value(Number::Int(n)) => {
            let fits_u32 = n >= i128::from(i32::MIN) && n <= i128::from(u32::MAX);
            let raw_hex = if fits_u32 {
                format!("{:#010x}", n as u32)
            } else {
                format!("{:#018x}", n as u64)
            };
            Ok(EvaluatedTick::Computed {
                type_name: "int".to_owned(),
                value: n.to_string(),
                raw_hex: Some(raw_hex),
                scalar_kind: Some(if n < 0 { "signed" } else { "unsigned" }),
                size: Some(if fits_u32 { 4 } else { 8 }),
            })
        }
        Evaluated::Value(Number::Float(f)) => Ok(EvaluatedTick::Computed {
            type_name: "double".to_owned(),
            value: f.to_string(),
            raw_hex: Some(format!("{:#018x}", f.to_bits())),
            scalar_kind: Some("float"),
            size: Some(8),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_expression_detection() {
        assert!(!is_dynamic_expr(&symbols::parse("g_a.b[2]").unwrap()));
        assert!(is_dynamic_expr(&symbols::parse("*g_ptr").unwrap()));
        assert!(is_dynamic_expr(&symbols::parse("g_ptr->x").unwrap()));
        assert!(is_dynamic_expr(&symbols::parse("g_arr[g_idx]").unwrap()));
        assert!(is_dynamic_expr(&symbols::parse("g_adc * 3.3").unwrap()));
        assert!(is_dynamic_expr(&symbols::parse("&g_a").unwrap()));
    }
}
