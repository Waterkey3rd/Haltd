//! Pure-Rust declarative type visualizers (zero Lua runtime) with hardware read-admission budgets.
//!
//! Static type/layout queries operate strictly over `&SymbolDb` with zero hardware memory access.
//! Live/snapshot rendering wraps any [`MemoryReader`] in [`AdmittedMemoryReader`] so visualizers
//! never perform unbounded target memory reads or bypass hardware admission.

mod builtin;
mod containers;
mod live;
pub use live::{LivePaths, PreparedInspect};

use std::path::Path;

use serde::{Deserialize, Serialize};
use symbols::{MemoryReader, Place, SymbolDb, TypeKind, VirtualMembers};

use crate::{CatalogError, CatalogResult};

/// Bounded read admission budget enforced during target-memory type visualization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadAdmissionBudget {
    pub max_reads: usize,
    pub max_bytes: usize,
}

impl Default for ReadAdmissionBudget {
    fn default() -> Self {
        Self {
            max_reads: 128,
            max_bytes: 4096,
        }
    }
}

/// Counting wrapper around [`MemoryReader`] enforcing [`ReadAdmissionBudget`].
pub struct AdmittedMemoryReader<'a> {
    inner: &'a mut dyn MemoryReader,
    budget: ReadAdmissionBudget,
    reads_used: usize,
    bytes_used: usize,
    budget_exceeded: Option<CatalogError>,
}

impl<'a> AdmittedMemoryReader<'a> {
    pub fn new(inner: &'a mut dyn MemoryReader, budget: ReadAdmissionBudget) -> Self {
        Self {
            inner,
            budget,
            reads_used: 0,
            bytes_used: 0,
            budget_exceeded: None,
        }
    }

    pub fn reads_used(&self) -> usize {
        self.reads_used
    }

    pub fn bytes_used(&self) -> usize {
        self.bytes_used
    }

    pub fn take_budget_error(&mut self) -> Option<CatalogError> {
        self.budget_exceeded.take()
    }
}

impl MemoryReader for AdmittedMemoryReader<'_> {
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), String> {
        let next_reads = self.reads_used.saturating_add(1);
        let next_bytes = self.bytes_used.saturating_add(buf.len());
        if next_reads > self.budget.max_reads || next_bytes > self.budget.max_bytes {
            let err = CatalogError::ReadBudgetExceeded {
                reads: next_reads,
                bytes: next_bytes,
                max_reads: self.budget.max_reads,
                max_bytes: self.budget.max_bytes,
            };
            let msg = err.to_string();
            if self.budget_exceeded.is_none() {
                self.budget_exceeded = Some(err);
            }
            return Err(msg);
        }
        self.reads_used = next_reads;
        self.bytes_used = next_bytes;
        self.inner.read(addr, buf)
    }
}

/// Pure declarative child projection mapping a display alias to a dotted struct field path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclarativeChildProjection {
    pub name: String,
    pub field_path: String,
}

/// User-loadable pure declarative type rule (JSON/YAML only — zero Lua/code execution).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclarativeTypeRule {
    /// Qualified C/C++ type-name prefix matched against stripped struct types.
    pub match_prefix: String,
    /// Optional pure template such as `"kp={kp} ki={ki}"` substituting scalar field paths.
    #[serde(default)]
    pub summary_template: Option<String>,
    /// Optional explicit list of projected child fields (empty = hide raw internals if `hide_children`).
    #[serde(default)]
    pub children: Vec<DeclarativeChildProjection>,
    #[serde(default)]
    pub hide_children: bool,
}

/// Rendered visualization output (mirrors legacy `Visualized` without Lua).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PureVisualized {
    pub summary: Option<String>,
    pub children: Option<Vec<(String, Place)>>,
}

/// Static field metadata computed strictly from DWARF (zero target memory reads).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StaticFieldInfo {
    pub name: String,
    pub type_name: String,
    pub offset_bytes: u64,
    pub size_bytes: Option<u64>,
}

/// Static type layout report belonging strictly to the offline Catalog (zero probe access).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StaticTypeSummary {
    pub symbol: String,
    pub addr: u32,
    pub qualified_type: String,
    pub size_bytes: u64,
    pub fields: Vec<StaticFieldInfo>,
}

/// Query static symbol & struct layout strictly from DWARF without touching target memory.
pub fn inspect_static_type(db: &SymbolDb, global_name: &str) -> CatalogResult<StaticTypeSummary> {
    let var = db
        .globals(global_name)
        .into_iter()
        .next()
        .ok_or_else(|| symbols::SymbolError::NotFound(global_name.to_owned()))?;
    let ty = db
        .variable_type(&var)?
        .ok_or_else(|| symbols::SymbolError::Type(format!("{global_name:?} has no DWARF type")))?;
    let (resolved, info) = db.strip(ty)?;
    let qualified = db
        .qualified_type_name(resolved)?
        .unwrap_or_else(|| db.type_name(resolved));
    let size_bytes = db.size_of(resolved, 0)?;
    let mut fields = Vec::new();
    if let TypeKind::Struct { members, .. } = &info.kind {
        for member in members {
            if member.is_base {
                continue;
            }
            let Some(name) = member.name.as_deref() else {
                continue;
            };
            let (type_name, field_size) = match member.ty {
                Some(mty) => (db.type_name(mty), db.size_of(mty, 0).ok()),
                None => ("<unknown>".to_owned(), None),
            };
            fields.push(StaticFieldInfo {
                name: name.to_owned(),
                type_name,
                offset_bytes: member.offset,
                size_bytes: field_size,
            });
        }
    }
    Ok(StaticTypeSummary {
        symbol: var.name,
        addr: var.addr,
        qualified_type: qualified,
        size_bytes,
        fields,
    })
}

/// Pure-Rust type visualizer combining custom declarative rules and built-in rules (zero Lua).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PureVisualizers {
    custom_rules: Vec<DeclarativeTypeRule>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RenderMode {
    Display,
    LiveChildren,
    Resolve,
}

#[derive(Clone, Copy)]
pub(super) struct RenderContext<'a> {
    pub(super) rules: &'a PureVisualizers,
    pub(super) depth: usize,
    pub(super) mode: RenderMode,
}

impl PureVisualizers {
    pub fn with_builtin() -> Self {
        Self {
            custom_rules: Vec::new(),
        }
    }

    pub fn load_with_files(files: &[impl AsRef<Path>]) -> CatalogResult<Self> {
        let mut rules = Self::with_builtin();
        for file in files {
            rules.load_rules_file(file.as_ref())?;
        }
        Ok(rules)
    }

    /// Prepend declarative rules so project rules override built-in rules (last-loaded wins).
    pub fn add_rule(&mut self, rule: DeclarativeTypeRule) {
        self.custom_rules.insert(0, rule);
    }

    /// Load a YAML or JSON array of [`DeclarativeTypeRule`]s without executing any code.
    pub fn load_rules_file(&mut self, path: &Path) -> CatalogResult<usize> {
        let raw = std::fs::read_to_string(path)?;
        let rules: Vec<DeclarativeTypeRule> =
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                serde_json::from_str(&raw)?
            } else {
                serde_yaml::from_str(&raw)?
            };
        let count = rules.len();
        for rule in rules {
            self.add_rule(rule);
        }
        Ok(count)
    }

    /// Render a value with an explicit hardware-admission read budget.
    pub fn render_admitted(
        &self,
        db: &SymbolDb,
        memory: &mut dyn MemoryReader,
        place: Place,
        budget: ReadAdmissionBudget,
    ) -> CatalogResult<Option<PureVisualized>> {
        let mut admitted = AdmittedMemoryReader::new(memory, budget);
        let place = db.through_references(place, &mut admitted);
        if let Some(err) = admitted.take_budget_error() {
            return Err(err);
        }
        let rendered = self.run(db, &mut admitted, place?, RenderMode::Display, 0);
        if let Some(err) = admitted.take_budget_error() {
            return Err(err);
        }
        Ok(rendered)
    }

    /// Project live children without rendering sibling summaries. Unlike static
    /// expression resolution, inactive alternatives stay hidden.
    pub fn live_children(
        &self,
        db: &SymbolDb,
        memory: &mut dyn MemoryReader,
        place: Place,
    ) -> CatalogResult<Vec<(String, Place)>> {
        let mut reader = AdmittedMemoryReader::new(memory, ReadAdmissionBudget::default());
        let res = self.live_children_inner(db, &mut reader, place);
        if let Some(err) = reader.take_budget_error() {
            return Err(err);
        }
        res
    }

    pub(super) fn live_children_inner(
        &self,
        db: &SymbolDb,
        memory: &mut dyn MemoryReader,
        place: Place,
    ) -> CatalogResult<Vec<(String, Place)>> {
        let mut place = db.through_references(place, memory)?;
        if let TypeKind::Pointer(Some(target)) = db.strip(place.ty)?.1.kind {
            if matches!(db.strip(target)?.1.kind, TypeKind::Struct { .. }) {
                let mut bytes = [0u8; 4];
                memory
                    .read(place.addr, &mut bytes)
                    .map_err(symbols::SymbolError::Memory)?;
                let addr = u32::from_le_bytes(bytes);
                if addr == 0 {
                    return Ok(Vec::new());
                }
                place = Place::new(addr, target);
            }
        }
        match self
            .run(db, memory, place, RenderMode::LiveChildren, 0)
            .and_then(|v| v.children)
        {
            Some(children) => Ok(children),
            None => Ok(db.children(&place, memory)?),
        }
    }

    /// Apply matching declarative or built-in pure-Rust rule (parity with `Visualizers::apply`).
    pub fn apply(
        &self,
        db: &SymbolDb,
        memory: &mut dyn MemoryReader,
        place: Place,
    ) -> Option<PureVisualized> {
        self.render_admitted(db, memory, place, ReadAdmissionBudget::default())
            .ok()
            .flatten()
    }

    pub(super) fn run(
        &self,
        db: &SymbolDb,
        memory: &mut dyn MemoryReader,
        place: Place,
        mode: RenderMode,
        depth: usize,
    ) -> Option<PureVisualized> {
        let mut current = place;
        for _ in 0..5 {
            if current.bits.is_some() {
                return None;
            }
            let (resolved, info) = db.strip(current.ty).ok()?;
            let TypeKind::Struct { members, .. } = &info.kind else {
                return None;
            };
            if let Some(type_name) = db.qualified_type_name(resolved).ok().flatten() {
                if let Some(vis) = self.apply_custom(db, memory, current, &type_name, mode) {
                    return Some(vis);
                }
                if let Some(vis) = builtin::apply_builtin(
                    db,
                    memory,
                    current,
                    &type_name,
                    RenderContext {
                        rules: self,
                        depth,
                        mode,
                    },
                ) {
                    return Some(vis);
                }
            }
            if members.len() == 1 && members[0].is_base {
                let base_ty = members[0].ty?;
                let base_addr =
                    u32::try_from(i64::from(current.addr) + members[0].offset as i64).ok()?;
                current = Place::new(base_addr, base_ty);
            } else {
                return None;
            }
        }
        None
    }

    fn apply_custom(
        &self,
        db: &SymbolDb,
        memory: &mut dyn MemoryReader,
        place: Place,
        type_name: &str,
        mode: RenderMode,
    ) -> Option<PureVisualized> {
        let rule = self
            .custom_rules
            .iter()
            .find(|r| type_name.starts_with(&r.match_prefix))?;
        let summary = rule
            .summary_template
            .as_deref()
            .filter(|_| mode == RenderMode::Display)
            .map(|tpl| builtin::render_template(db, memory, place, tpl));
        let children = if rule.hide_children {
            Some(Vec::new())
        } else if !rule.children.is_empty() {
            let mut out = Vec::with_capacity(rule.children.len());
            for proj in &rule.children {
                if let Some(child_place) = builtin::follow_field_path(db, place, &proj.field_path) {
                    out.push((proj.name.clone(), child_place));
                }
            }
            Some(out)
        } else {
            None
        };
        Some(PureVisualized { summary, children })
    }
}

impl VirtualMembers for PureVisualizers {
    fn member(
        &self,
        db: &SymbolDb,
        place: Place,
        name: &str,
        memory: &mut dyn MemoryReader,
    ) -> Option<Place> {
        self.run(db, memory, place, RenderMode::Resolve, 0)?
            .children?
            .into_iter()
            .find(|(child, _)| child == name)
            .map(|(_, child)| child)
    }

    fn children(
        &self,
        db: &SymbolDb,
        place: Place,
        memory: &mut dyn MemoryReader,
    ) -> Option<Vec<(String, Place)>> {
        self.run(db, memory, place, RenderMode::Resolve, 0)?
            .children
    }
}
