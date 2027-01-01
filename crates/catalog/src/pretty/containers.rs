//! Pure-Rust built-in container type visualizers (`std::array`, `std::tuple`,
//! `std::optional`, `std::variant`, `std::span`, `std::string_view`, `etl::vector`/`string`).

use symbols::{FormatOptions, MemoryReader, Place, SymbolDb, TypeKind};

use super::builtin::{
    field, follow_field_path, pointee, pointer_at, pointer_value, read_number, strip_template,
};
use super::{RenderContext, RenderMode};
use crate::pretty::PureVisualized;

const MAX_TUPLE_ELEMENTS: usize = 64;
const MAX_DYNAMIC_ELEMENTS: usize = 256;
const MAX_NESTED_DEPTH: usize = 4;
const NESTED_SUMMARY_LIMIT: u64 = 128;
const NESTED_RENDER: FormatOptions = FormatOptions {
    max_elements: 8,
    max_depth: 1,
};

fn nested_value(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    context: RenderContext<'_>,
) -> String {
    let place = match db.through_references(place, memory) {
        Ok(target) => target,
        Err(e) => return format!("<{e}>"),
    };
    if context.depth < MAX_NESTED_DEPTH {
        if let Some(summary) = context
            .rules
            .run(db, memory, place, RenderMode::Display, context.depth + 1)
            .and_then(|v| v.summary)
        {
            return summary;
        }
    }
    if db
        .place_size(&place)
        .map_or(true, |sz| sz > NESTED_SUMMARY_LIMIT)
    {
        return "{...}".to_owned();
    }
    db.render_place(&place, memory, &NESTED_RENDER)
        .unwrap_or_else(|e| format!("<{e}>"))
}

pub(super) fn visualize_array_field(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    member_name: &str,
    context: RenderContext<'_>,
) -> Option<PureVisualized> {
    let arr = field(db, place, member_name)?;
    let children = db.children(&arr, memory).ok()?;
    let summary = (context.mode == RenderMode::Display)
        .then(|| summarize_children(db, memory, &children, context));
    Some(PureVisualized {
        summary,
        children: Some(children),
    })
}

fn summarize_children(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    children: &[(String, Place)],
    context: RenderContext<'_>,
) -> String {
    let mut parts = Vec::with_capacity(children.len().min(8));
    for (_, p) in children.iter().take(8) {
        parts.push(nested_value(db, memory, *p, context));
    }
    if children.len() > 8 {
        parts.push("...".to_owned());
    }
    format!("[{}]", parts.join(", "))
}

pub(super) fn visualize_tuple(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    context: RenderContext<'_>,
) -> Option<PureVisualized> {
    let mut level = place;
    let mut elements = Vec::new();
    for _ in 0..MAX_TUPLE_ELEMENTS {
        let bases = struct_bases(db, level);
        let find = |prefix: &str| {
            bases
                .iter()
                .find(|(name, _)| matches_template_base(name, prefix))
                .map(|(_, p)| *p)
        };
        if let Some(head) = find("_Head_base<") {
            if let Some(stored) = extract_tuple_head(db, head) {
                elements.push(stored);
            }
        }
        match find("_Tuple_impl<") {
            Some(next) => level = next,
            None => break,
        }
    }
    let children: Vec<(String, Place)> = elements
        .into_iter()
        .enumerate()
        .map(|(i, p)| (format!("[{i}]"), p))
        .collect();
    let summary = (context.mode == RenderMode::Display)
        .then(|| summarize_children(db, memory, &children, context));
    Some(PureVisualized {
        summary,
        children: Some(children),
    })
}

fn struct_bases(db: &SymbolDb, place: Place) -> Vec<(String, Place)> {
    let Ok((_, info)) = db.strip(place.ty) else {
        return Vec::new();
    };
    let TypeKind::Struct { members, .. } = &info.kind else {
        return Vec::new();
    };
    members
        .iter()
        .filter(|m| m.is_base)
        .filter_map(|m| {
            let ty = m.ty?;
            let addr = u32::try_from(i64::from(place.addr) + m.offset as i64).ok()?;
            Some((db.type_name(ty), Place::new(addr, ty)))
        })
        .collect()
}

fn extract_tuple_head(db: &SymbolDb, head: Place) -> Option<Place> {
    let (_, info) = db.strip(head.ty).ok()?;
    let TypeKind::Struct { members, .. } = &info.kind else {
        return None;
    };
    if let Some(m) = members
        .iter()
        .find(|m| !m.is_base && m.name.as_deref() == Some("_M_head_impl"))
    {
        let addr = u32::try_from(i64::from(head.addr) + m.offset as i64).ok()?;
        return Some(Place {
            addr,
            ty: m.ty?,
            consumed: 0,
            bits: m.bits,
        });
    }
    struct_bases(db, head).into_iter().next().map(|(_, p)| p)
}

fn matches_template_base(name: &str, stem: &str) -> bool {
    name.starts_with(stem)
        || name
            .rsplit_once("::")
            .is_some_and(|(_, tail)| tail.starts_with(stem))
}

pub(super) fn visualize_libstdcxx_optional(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    context: RenderContext<'_>,
) -> Option<PureVisualized> {
    let payload = field(db, place, "_M_payload")?;
    let engaged = field(db, payload, "_M_engaged")?;
    let value = follow_field_path(db, payload, "_M_payload._M_value")?;
    finish_optional(db, memory, engaged, value, context)
}

pub(super) fn visualize_libcxx_optional(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    context: RenderContext<'_>,
) -> Option<PureVisualized> {
    let engaged = field(db, place, "__engaged_")?;
    let value = field(db, place, "__val_")?;
    finish_optional(db, memory, engaged, value, context)
}

fn finish_optional(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    engaged: Place,
    value: Place,
    context: RenderContext<'_>,
) -> Option<PureVisualized> {
    if context.mode == RenderMode::Resolve {
        return Some(PureVisualized {
            summary: None,
            children: Some(vec![
                ("has_value".to_owned(), engaged),
                ("value".to_owned(), value),
            ]),
        });
    }
    let active = read_number(db, memory, engaged)? != 0.0;
    if !active {
        return Some(PureVisualized {
            summary: (context.mode == RenderMode::Display).then(|| "nullopt".to_owned()),
            children: Some(Vec::new()),
        });
    }
    let summary =
        (context.mode == RenderMode::Display).then(|| nested_value(db, memory, value, context));
    Some(PureVisualized {
        summary,
        children: Some(vec![("value".to_owned(), value)]),
    })
}

pub(super) fn visualize_variant(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    context: RenderContext<'_>,
) -> Option<PureVisualized> {
    let index = read_number(db, memory, field(db, place, "_M_index")?)? as u64;
    if index == 255 || index == 65535 {
        return Some(PureVisualized {
            summary: (context.mode == RenderMode::Display).then(|| "valueless".to_owned()),
            children: Some(Vec::new()),
        });
    }
    let mut u = field(db, place, "_M_u")?;
    for _ in 0..index {
        u = field(db, u, "_M_rest")?;
    }
    let mut storage = field(db, u, "_M_first")?;
    if let Some(inner) = field(db, storage, "_M_storage") {
        storage = inner;
    }
    let summary = (context.mode == RenderMode::Display).then(|| {
        format!(
            "index {index}: {}",
            nested_value(db, memory, storage, context)
        )
    });
    Some(PureVisualized {
        summary,
        children: Some(vec![("value".to_owned(), storage)]),
    })
}

pub(super) fn visualize_span(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    type_name: &str,
    context: RenderContext<'_>,
) -> Option<PureVisualized> {
    let inner = strip_template(type_name, "std::span<")?;
    let extent_str = inner.rsplit(',').next()?.trim();
    let mut count: u64 = extent_str.parse().ok()?;
    if count == u64::from(u32::MAX) {
        let ext = follow_field_path(db, place, "_M_extent._M_extent_value")?;
        count = read_number(db, memory, ext)? as u64;
    }
    let ptr = field(db, place, "_M_ptr")?;
    let n = (count as usize).min(MAX_DYNAMIC_ELEMENTS);
    let mut children = Vec::with_capacity(n);
    for idx in 0..n {
        if let Some(p) = pointer_at(db, memory, ptr, idx as i64) {
            children.push((format!("[{idx}]"), p));
        }
    }
    let summary = (context.mode == RenderMode::Display)
        .then(|| summarize_children(db, memory, &children, context));
    Some(PureVisualized {
        summary,
        children: Some(children),
    })
}

pub(super) fn visualize_string_view(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    len_field: &str,
    ptr_field: &str,
    context: RenderContext<'_>,
) -> Option<PureVisualized> {
    if context.mode != RenderMode::Display {
        return Some(PureVisualized {
            summary: None,
            children: Some(Vec::new()),
        });
    }
    let len =
        (read_number(db, memory, field(db, place, len_field)?)? as usize).min(MAX_DYNAMIC_ELEMENTS);
    let ptr = field(db, place, ptr_field)?;
    let addr = pointer_value(memory, ptr)?;
    let mut bytes = vec![0u8; len];
    memory.read(addr, &mut bytes).ok()?;
    Some(PureVisualized {
        summary: Some(format!("\"{}\"", String::from_utf8_lossy(&bytes))),
        children: Some(Vec::new()),
    })
}

pub(super) fn visualize_etl_vector(
    db: &SymbolDb,
    memory: &mut dyn MemoryReader,
    place: Place,
    context: RenderContext<'_>,
) -> Option<PureVisualized> {
    let first = field(db, place, "p_buffer")?;
    let end = field(db, place, "p_end")?;
    let start_addr = read_number(db, memory, first)?;
    let end_addr = read_number(db, memory, end)?;
    let target = pointee(db, first)?;
    let stride = db.size_of(target, 0).ok()? as f64;
    if stride <= 0.0 || end_addr < start_addr {
        return None;
    }
    let count = (((end_addr - start_addr) / stride).floor() as usize).min(MAX_DYNAMIC_ELEMENTS);
    let mut children = Vec::with_capacity(count);
    for idx in 0..count {
        if let Some(p) = pointer_at(db, memory, first, idx as i64) {
            children.push((format!("[{idx}]"), p));
        }
    }
    let summary = (context.mode == RenderMode::Display)
        .then(|| summarize_children(db, memory, &children, context));
    Some(PureVisualized {
        summary,
        children: Some(children),
    })
}
