//! Pure-Rust built-in math/unit visualizers and template renderer (zero Lua).

use symbols::{BaseEncoding, FormatOptions, MemoryReader, Place, SymbolDb, TypeKind};

use super::containers;
use crate::pretty::PureVisualized;

const NESTED_RENDER: FormatOptions = FormatOptions {
    max_elements: 8,
    max_depth: 1,
};

pub(super) fn apply_builtin(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    type_name: &str,
    context: super::RenderContext<'_>,
) -> Option<PureVisualized> {
    if let Some(args) = strip_template(type_name, "units::unit_t<") {
        return visualize_unit(db, memory, place, args, context);
    }
    if type_name.starts_with("Eigen::Matrix<") {
        return visualize_eigen_matrix(db, memory, place, type_name, context);
    }
    if type_name.starts_with("Eigen::Quaternion<") {
        return visualize_eigen_quaternion(db, memory, place, context);
    }
    if type_name.starts_with("std::array<") {
        return containers::visualize_array_field(db, memory, place, "_M_elems", context);
    }
    if type_name.starts_with("std::__1::array<") {
        return containers::visualize_array_field(db, memory, place, "__elems_", context);
    }
    if type_name.starts_with("etl::array<") {
        return containers::visualize_array_field(db, memory, place, "_buffer", context);
    }
    if type_name.starts_with("std::tuple<") {
        return containers::visualize_tuple(db, memory, place, context);
    }
    if type_name.starts_with("std::optional<") {
        return containers::visualize_libstdcxx_optional(db, memory, place, context);
    }
    if type_name.starts_with("std::__1::optional<") {
        return containers::visualize_libcxx_optional(db, memory, place, context);
    }
    if type_name.starts_with("std::variant<") {
        return containers::visualize_variant(db, memory, place, context);
    }
    if type_name.starts_with("std::span<") {
        return containers::visualize_span(db, memory, place, type_name, context);
    }
    if type_name.starts_with("std::basic_string_view<char") {
        return containers::visualize_string_view(db, memory, place, "_M_len", "_M_str", context);
    }
    if type_name.starts_with("etl::vector<") || type_name.starts_with("etl::ivector<") {
        return containers::visualize_etl_vector(db, memory, place, context);
    }
    if type_name.starts_with("etl::string") || type_name.starts_with("etl::istring") {
        return containers::visualize_string_view(
            db,
            memory,
            place,
            "current_size",
            "p_buffer",
            context,
        );
    }
    None
}

pub(super) fn follow_field_path(db: &SymbolDb, start: Place, path: &str) -> Option<Place> {
    let mut cur = start;
    for seg in path.split('.') {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        cur = field(db, cur, seg)?;
    }
    Some(cur)
}

pub(super) fn render_template(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    template: &str,
) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push('{');
            out.push_str(after);
            return out;
        };
        let path = &after[..close];
        if let Some(p) = follow_field_path(db, place, path) {
            if let Some(v) = read_number(db, memory, p) {
                out.push_str(&fmt_g5(v));
            } else {
                let txt = db
                    .render_place(&p, memory, &NESTED_RENDER)
                    .unwrap_or_else(|e| format!("<{e}>"));
                out.push_str(&txt);
            }
        } else {
            out.push_str("<missing>");
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

pub(super) fn strip_template<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
    let inner = name.strip_prefix(prefix)?;
    inner.strip_suffix('>')
}

pub(super) fn field(db: &SymbolDb, place: Place, name: &str) -> Option<Place> {
    let (offset, member) = db.find_member(place.ty, name).ok()??;
    let addr = u32::try_from(i64::from(place.addr) + offset as i64).ok()?;
    Some(Place {
        addr,
        ty: member.ty?,
        consumed: 0,
        bits: member.bits,
    })
}

pub(super) fn read_number(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
) -> Option<f64> {
    let (_, info) = db.strip(place.ty).ok()?;
    let size = db.place_size(&place).ok()? as usize;
    if size == 0 || size > 8 {
        return None;
    }
    let mut bytes = [0u8; 8];
    memory.read(place.addr, &mut bytes[..size]).ok()?;
    let raw = u64::from_le_bytes(bytes);
    Some(match &info.kind {
        TypeKind::Base(BaseEncoding::Float) if size == 4 => f64::from(f32::from_bits(raw as u32)),
        TypeKind::Base(BaseEncoding::Float) if size == 8 => f64::from_bits(raw),
        TypeKind::Base(BaseEncoding::Signed | BaseEncoding::SignedChar) => {
            let shift = 64 - (size as u32) * 8;
            (((raw << shift) as i64) >> shift) as f64
        }
        _ => raw as f64,
    })
}

pub(super) fn pointer_value(memory: &mut dyn MemoryReader, place: Place) -> Option<u32> {
    let mut bytes = [0u8; 4];
    memory.read(place.addr, &mut bytes).ok()?;
    Some(u32::from_le_bytes(bytes))
}

pub(super) fn pointee(db: &SymbolDb, place: Place) -> Option<symbols::TypeRef> {
    let (_, info) = db.strip(place.ty).ok()?;
    match info.kind {
        TypeKind::Pointer(target) | TypeKind::Reference(target) => target,
        _ => None,
    }
}

pub(super) fn pointer_at(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    ptr: Place,
    index: i64,
) -> Option<Place> {
    let target = pointee(db, ptr)?;
    let base = pointer_value(memory, ptr)?;
    let stride = db.size_of(target, 0).ok()? as i64;
    let addr = u32::try_from(i64::from(base) + index * stride).ok()?;
    Some(Place::new(addr, target))
}

fn fmt_g5(val: f64) -> String {
    if !val.is_finite() {
        return format!("{val}");
    }
    if val == 0.0 {
        return "0".to_owned();
    }
    let abs = val.abs();
    if !(1e-4..1e5).contains(&abs) {
        let s = format!("{val:.4e}");
        return trim_sci(s);
    }
    let exp = abs.log10().floor() as i32;
    let decimals = (4 - exp).max(0) as usize;
    let s = format!("{val:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        s
    }
}

fn trim_sci(s: String) -> String {
    if let Some((mant, exp)) = s.split_once('e') {
        let m = mant.trim_end_matches('0').trim_end_matches('.');
        format!("{m}e{exp}")
    } else {
        s
    }
}

fn visualize_unit(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    args: &str,
    context: super::RenderContext<'_>,
) -> Option<PureVisualized> {
    if context.mode != super::RenderMode::Display {
        return Some(PureVisualized {
            summary: None,
            children: Some(Vec::new()),
        });
    }
    let val = read_number(db, memory, field(db, place, "m_value")?)?;
    let suffix = parse_unit_suffix(args);
    let num = fmt_g5(val);
    let summary = if suffix.is_empty() {
        num
    } else {
        format!("{num} {suffix}")
    };
    Some(PureVisualized {
        summary: Some(summary),
        children: Some(Vec::new()),
    })
}

fn parse_unit_suffix(arguments: &str) -> String {
    const BASE_NAMES: [&str; 9] = ["m", "kg", "s", "rad", "A", "K", "mol", "cd", "byte"];
    let Some((_, base)) = arguments.split_once("base_unit<") else {
        return String::new();
    };
    let mut num = Vec::new();
    let mut den = Vec::new();
    let mut rest = base;
    let mut idx = 0usize;
    while let Some((_, after)) = rest.split_once("std::ratio<") {
        let Some((pair, next)) = after.split_once('>') else {
            break;
        };
        rest = next;
        idx += 1;
        let Some((top_s, bot_s)) = pair.split_once(',') else {
            continue;
        };
        let (Ok(top), Ok(bot)) = (top_s.trim().parse::<f64>(), bot_s.trim().parse::<f64>()) else {
            continue;
        };
        if bot == 0.0 {
            continue;
        }
        let power = top / bot;
        if let Some(&name) = BASE_NAMES.get(idx - 1) {
            if power > 0.0 {
                num.push(if (power - 1.0).abs() < 1e-9 {
                    name.to_owned()
                } else {
                    format!("{name}^{}", fmt_g5(power))
                });
            } else if power < 0.0 {
                let p = -power;
                den.push(if (p - 1.0).abs() < 1e-9 {
                    name.to_owned()
                } else {
                    format!("{name}^{}", fmt_g5(p))
                });
            }
        }
    }
    let mut text = num.join("·");
    if !den.is_empty() {
        if text.is_empty() {
            text.push('1');
        }
        text.push('/');
        text.push_str(&den.join("·"));
    }
    if let Some(after) = arguments.strip_prefix("units::unit<std::ratio<") {
        if let Some((pair, _)) = after.split_once('>') {
            if let Some((top_s, bot_s)) = pair.split_once(',') {
                let top_s = top_s.trim();
                let bot_s = bot_s.trim();
                if top_s == "1" && bot_s == "180" {
                    return "deg".to_owned();
                }
                if top_s != bot_s {
                    if let (Ok(t), Ok(b)) = (top_s.parse::<f64>(), bot_s.parse::<f64>()) {
                        if b != 0.0 {
                            return format!("×{} {text}", fmt_g5(t / b));
                        }
                    }
                }
            }
        }
    }
    text
}

fn visualize_eigen_matrix(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    type_name: &str,
    context: super::RenderContext<'_>,
) -> Option<PureVisualized> {
    let inner = strip_template(type_name, "Eigen::Matrix<")?;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() < 4 {
        return None;
    }
    let rows: usize = parts[1].parse().ok()?;
    let cols: usize = parts[2].parse().ok()?;
    let opts: u32 = parts[3].parse().ok()?;
    let row_major = (opts & 1) == 1;
    let arr = follow_field_path(db, place, "m_storage.m_data.array")?;
    let elems: Vec<Place> = db
        .children(&arr, memory)
        .ok()?
        .into_iter()
        .map(|(_, p)| p)
        .collect();
    if elems.len() < rows.saturating_mul(cols) {
        return None;
    }

    let mut children = Vec::with_capacity(rows * cols);
    let mut row_texts = Vec::with_capacity(rows);
    let want_summary =
        context.mode == super::RenderMode::Display && rows.saturating_mul(cols) <= 64;
    for r in 0..rows {
        let mut cell_texts = Vec::with_capacity(cols);
        for c in 0..cols {
            let idx = if row_major {
                r * cols + c
            } else {
                c * rows + r
            };
            let cell = elems[idx];
            let name = if cols == 1 {
                format!("[{r}]")
            } else {
                format!("[{r},{c}]")
            };
            children.push((name, cell));
            if want_summary {
                cell_texts.push(fmt_g5(read_number(db, memory, cell)?));
            }
        }
        if want_summary {
            row_texts.push(cell_texts.join(", "));
        }
    }
    let summary = if want_summary {
        Some(if cols == 1 || rows == 1 {
            format!("[{}]", row_texts.join(if cols == 1 { ", " } else { "" }))
        } else {
            format!("[{}]", row_texts.join("; "))
        })
    } else if context.mode == super::RenderMode::Display {
        Some(format!("<{rows}×{cols} matrix>"))
    } else {
        None
    };
    Some(PureVisualized {
        summary,
        children: Some(children),
    })
}

fn visualize_eigen_quaternion(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    context: super::RenderContext<'_>,
) -> Option<PureVisualized> {
    let arr = follow_field_path(db, place, "m_coeffs.m_storage.m_data.array")?;
    let elems: Vec<Place> = db
        .children(&arr, memory)
        .ok()?
        .into_iter()
        .map(|(_, p)| p)
        .collect();
    if elems.len() < 4 {
        return None;
    }
    let summary = if context.mode == super::RenderMode::Display {
        let w = read_number(db, memory, elems[3])?;
        let x = read_number(db, memory, elems[0])?;
        let y = read_number(db, memory, elems[1])?;
        let z = read_number(db, memory, elems[2])?;
        Some(format!(
            "w={} x={} y={} z={}",
            fmt_g5(w),
            fmt_g5(x),
            fmt_g5(y),
            fmt_g5(z)
        ))
    } else {
        None
    };
    Some(PureVisualized {
        summary,
        children: Some(vec![
            ("w".to_owned(), elems[3]),
            ("x".to_owned(), elems[0]),
            ("y".to_owned(), elems[1]),
            ("z".to_owned(), elems[2]),
        ]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fmt_g5_handles_zero_non_finite_scientific_and_trimming() {
        assert_eq!(fmt_g5(0.0), "0");
        assert_eq!(fmt_g5(f64::NAN), "NaN");
        assert_eq!(fmt_g5(f64::INFINITY), "inf");
        assert_eq!(fmt_g5(1.5), "1.5");
        assert_eq!(fmt_g5(12345.0), "12345");
        assert_eq!(fmt_g5(1e6), "1e6");
        assert_eq!(fmt_g5(2.5e-5), "2.5e-5");
        assert_eq!(trim_sci("no-exponent".to_owned()), "no-exponent");
    }

    #[test]
    fn parse_unit_suffix_handles_degrees_denominators_and_edge_cases() {
        assert_eq!(parse_unit_suffix("no_base_unit"), "");
        assert_eq!(
            parse_unit_suffix(
                "units::unit<std::ratio<1, 180>, units::base_unit<std::ratio<0, 1>, std::ratio<0, 1>, std::ratio<0, 1>, std::ratio<1, 1>>>"
            ),
            "deg"
        );
        assert_eq!(
            parse_unit_suffix(
                "units::unit<std::ratio<1, 1>, units::base_unit<std::ratio<0, 1>, std::ratio<0, 1>, std::ratio<-1, 1>>>"
            ),
            "1/s"
        );
        assert_eq!(
            parse_unit_suffix(
                "units::unit<std::ratio<1, 1>, units::base_unit<std::ratio<1, 0>, std::ratio<bad, 1>, std::ratio<-2, 1>>>"
            ),
            "1/s^2"
        );
    }
}
