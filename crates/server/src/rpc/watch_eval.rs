use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use haltd_catalog::PureVisualizers as Visualizers;
use haltd_protocol::{SymbolCompleteItem, SymbolResolveReply};
use serde_json::{json, Value};
use symbols::{LoadOptions, SymbolDb, SymbolError};

use crate::diagnose::Diagnostic;

use super::broker_rpc::{parse_stamp, req_id};
use super::entry_gate::{feedback_to_json, parse_rpc_requester};
use super::{invalid, ok, server_error, string_param, App, RpcError, RpcResult};

const SYMBOL_CACHE_CAPACITY: usize = 4;

pub(super) struct CachedSymbolDb {
    path: PathBuf,
    mtime: Option<SystemTime>,
    len: u64,
    db: Arc<SymbolDb>,
}

impl App {
    pub(super) fn load_or_cached_db(
        &self,
        elf: &Path,
    ) -> Result<(PathBuf, Arc<SymbolDb>), RpcError> {
        let canon = std::fs::canonicalize(elf).unwrap_or_else(|_| elf.to_path_buf());
        if let Some((bound_elf, bound_db, _)) = self.sampler.bound_symbols() {
            let bound_canon = std::fs::canonicalize(&bound_elf).unwrap_or(bound_elf);
            if bound_canon == canon
                && haltd_run::hash_file_blake3(&canon).ok().as_deref() == Some(bound_db.hash())
            {
                return Ok((canon, bound_db));
            }
        }
        let meta = std::fs::metadata(&canon).ok();
        let mtime = meta.as_ref().and_then(|m| m.modified().ok());
        let len = meta.as_ref().map_or(0, |m| m.len());

        {
            let mut cache = self.symbol_cache.lock().expect("symbol cache lock");
            if let Some(pos) = cache
                .iter()
                .position(|item| item.path == canon && item.mtime == mtime && item.len == len)
            {
                let entry = cache.remove(pos);
                let db = Arc::clone(&entry.db);
                cache.push(entry);
                return Ok((canon, db));
            }
        }

        let db = Arc::new(
            SymbolDb::load(&canon, &LoadOptions::default())
                .map_err(|e| RpcError::from_diagnostic(Diagnostic::from(&e)))?,
        );

        let mut cache = self.symbol_cache.lock().expect("symbol cache lock");
        cache.retain(|item| item.path != canon);
        while cache.len() >= SYMBOL_CACHE_CAPACITY {
            cache.remove(0);
        }
        cache.push(CachedSymbolDb {
            path: canon.clone(),
            mtime,
            len,
            db: Arc::clone(&db),
        });
        Ok((canon, db))
    }

    fn resolve_elf_and_db(
        &self,
        params: &Value,
    ) -> Result<(PathBuf, Arc<SymbolDb>, Option<PathBuf>), RpcError> {
        let explicit_ws = params["workspace"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let ws_opt = explicit_ws.clone().or_else(|| self.sampler.workspace());

        if let Some(elf_str) = params["elf"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let (canon, db) = self.load_or_cached_db(Path::new(elf_str))?;
            return Ok((canon, db, ws_opt));
        }

        if let Some(ws) = &ws_opt {
            if let Some((bound_elf, bound_db, bound_ws)) = self.sampler.bound_symbols() {
                if bound_ws.as_ref() == Some(ws) || explicit_ws.is_none() {
                    return Ok((bound_elf, bound_db, bound_ws));
                }
            }
            let summary = engine::project::discover_project(ws).map_err(server_error)?;
            if let Some(elf_str) = summary.elf {
                let (canon, db) = self.load_or_cached_db(Path::new(&elf_str))?;
                return Ok((canon, db, Some(ws.clone())));
            }
        } else if let Some((bound_elf, bound_db, bound_ws)) = self.sampler.bound_symbols() {
            return Ok((bound_elf, bound_db, bound_ws));
        }

        Err(RpcError::from_diagnostic(Diagnostic::from(
            &SymbolError::Object("no ELF file configured or target bound".to_owned()),
        )))
    }

    pub(super) fn load_offline_visualizers(
        &self,
        elf: &Path,
        workspace: Option<&Path>,
        extra: &[PathBuf],
    ) -> Result<Option<Visualizers>, RpcError> {
        let base_files = workspace
            .map(Path::to_path_buf)
            .or_else(|| engine::project::find_haltd_workspace(elf))
            .map(|root| engine::project::ProjectConfig::discover_visualizer_files(&root))
            .unwrap_or_default();
        let mut rules = Visualizers::load_with_files(&base_files).map_err(server_error)?;
        for file in extra {
            rules
                .load_rules_file(file)
                .map_err(|e| invalid(&format!("cannot load visualizer {}: {e}", file.display())))?;
        }
        Ok(Some(rules))
    }

    pub(super) fn symbols_complete(&self, params: &Value) -> RpcResult {
        let sampler = &self.sampler;
        let query = params["query"].as_str().unwrap_or("");
        let limit = params["limit"].as_u64().unwrap_or(40) as usize;
        let items: Vec<SymbolCompleteItem> = if params["elf"].is_string()
            || params["workspace"].is_string()
            || sampler.bound_symbols().is_none()
        {
            match self.resolve_elf_and_db(params) {
                Ok((_elf, db, _ws)) => {
                    let found = if query.trim().is_empty() {
                        db.list_globals(None, limit)
                    } else {
                        db.complete_globals(query, limit)
                    };
                    found
                        .into_iter()
                        .map(|item| SymbolCompleteItem {
                            name: item.name,
                            type_name: item.type_name,
                            address: format!("{:#010x}", item.addr),
                        })
                        .collect()
                }
                Err(_) if sampler.bound_symbols().is_none() && !params["elf"].is_string() => {
                    Vec::new()
                }
                Err(err) => return Err(err),
            }
        } else {
            sampler
                .complete_globals(query, limit)
                .into_iter()
                .map(|item| SymbolCompleteItem {
                    name: item.name,
                    type_name: item.type_name,
                    address: format!("{:#010x}", item.addr),
                })
                .collect()
        };
        ok(json!({"items": items}))
    }

    pub(super) fn symbols_inspect(&self, params: &Value, id: &Value) -> RpcResult {
        if params["live"] == true {
            return self.symbols_inspect_live(params, id);
        }
        let expr = string_param(params, "expr")?;
        let depth = params["depth"].as_u64().unwrap_or(3) as usize;
        let max_children = params["maxChildren"].as_u64().unwrap_or(128) as usize;
        let extra_vis: Vec<PathBuf> = match params.get("visualizers") {
            None | Some(Value::Null) => Vec::new(),
            Some(val) => {
                let arr = val
                    .as_array()
                    .ok_or_else(|| invalid("visualizers must be an array of paths"))?;
                arr.iter()
                    .map(|item| {
                        item.as_str()
                            .map(PathBuf::from)
                            .ok_or_else(|| invalid("each entry in visualizers must be a string"))
                    })
                    .collect::<Result<Vec<_>, _>>()?
            }
        };
        let (elf, db, ws) = self.resolve_elf_and_db(params)?;
        let rules = self.load_offline_visualizers(&elf, ws.as_deref(), &extra_vis)?;
        let virtuals = rules.as_ref().map(|r| r as &dyn symbols::VirtualMembers);
        let node = db
            .inspect_expression_virtual(expr, depth, max_children, virtuals)
            .map_err(|e| RpcError::from_diagnostic(Diagnostic::from(&e)))?;
        let leaves = db
            .inspect_leaves_virtual(expr, virtuals)
            .unwrap_or_default();
        ok(json!({
            "ok": true,
            "elf": elf,
            "node": node,
            "firmwareDigest":db.hash(),
            "leaves": leaves,
        }))
    }

    fn symbols_inspect_live(&self, params: &Value, id: &Value) -> RpcResult {
        let target = self
            .sampler
            .capture_target()
            .ok_or_else(|| invalid("no live target"))?;
        let runtime = self.runtime();
        let stamp = runtime.broker().stamp();
        let db = &target.symbols;
        if params["sessionId"].as_str().is_none()
            || params["generation"].as_u64().is_none()
            || parse_stamp(params, stamp)? != stamp
            || params["firmwareDigest"] != db.hash()
        {
            return Err(invalid("stale inspect binding"));
        }
        let input = params["items"]
            .as_array()
            .filter(|a| (1..=128).contains(&a.len()))
            .ok_or_else(|| invalid("expected 1..128 inspect items"))?;
        let depth = params["depth"].as_u64().unwrap_or(0).min(1) as usize;
        let max_children = params["maxChildren"].as_u64().unwrap_or(128).clamp(1, 256) as usize;
        if depth > 0 && input.len() * max_children > 1024 {
            return Err(invalid("too many inspect children"));
        }
        let items: Vec<crate::runtime::reads::InspectItem> =
            serde_json::from_value(params["items"].clone())
                .map_err(|_| invalid("invalid inspect items"))?;
        if items.iter().any(|i| {
            i.path.len() > 32 || i.expr.len() + i.path.iter().map(String::len).sum::<usize>() > 4096
        }) {
            return Err(invalid("inspect expression or path too long"));
        }
        let mut reads =
            runtime.broker_reads(db, stamp, req_id(id), parse_rpc_requester(params), true);
        let rules = target.visualizers.unwrap_or_default();
        let results =
            runtime.inspect_batch(db, stamp, &rules, &mut reads, &items, depth, max_children);
        if !reads.is_current() {
            return Err(invalid("stale inspect binding"));
        }
        let interval = runtime
            .broker()
            .read_budget()
            .min_interval_ns
            .div_ceil(1_000_000);
        if let Some(fb) = reads.failure {
            let mut reply = feedback_to_json(&fb);
            reply["minIntervalMs"] = json!(interval);
            return ok(reply);
        }
        let feedback = reads.finish().map_err(server_error)?;
        let compact = depth == 0 && params["valuesOnly"] == true;
        let results: Vec<_> = results
            .into_iter()
            .map(|result| match result {
                Ok(n)
                    if compact
                        && !n.dynamic
                        && n.scalar_kind.is_some()
                        && n.scalar_kind != Some("pointer") =>
                {
                    json!([n.value, n.raw_hex])
                }
                Ok(n) => json!({"node":n}),
                Err(error) => json!({"error":error}),
            })
            .collect();
        ok(json!({
            "ok":true,"items":results,"minIntervalMs":interval,
            "sessionId":params["sessionId"],"generation":params["generation"],
            "firmwareDigest":db.hash(),"feedback":feedback,
        }))
    }

    pub(super) fn symbols_resolve(&self, params: &Value) -> RpcResult {
        let arr = params["candidates"]
            .as_array()
            .ok_or_else(|| invalid("candidates must be an array"))?;
        let candidates: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        if candidates.is_empty() {
            return Err(invalid("candidates must not be empty"));
        }
        let res_opt = if params["elf"].is_string() || params["workspace"].is_string() {
            let (_elf, db, _ws) = self.resolve_elf_and_db(params)?;
            Some(db.resolve_candidates(&candidates))
        } else if let Some(res) = self.sampler.resolve_candidates(&candidates) {
            Some(res)
        } else if let Ok((_elf, db, _ws)) = self.resolve_elf_and_db(params) {
            Some(db.resolve_candidates(&candidates))
        } else {
            None
        };
        if let Some(res) = res_opt {
            ok(json!(SymbolResolveReply {
                resolved: res.resolved,
                matched: res.matched,
                address: res.address.map(|a| format!("{a:#010x}")),
                type_name: res.type_name,
            }))
        } else {
            ok(json!(SymbolResolveReply {
                resolved: candidates.last().cloned().unwrap_or_default(),
                matched: false,
                address: None,
                type_name: None,
            }))
        }
    }

    pub(super) fn symbols_list(&self, params: &Value) -> RpcResult {
        let filter = params["filter"].as_str();
        let limit = params["limit"].as_u64().unwrap_or(100) as usize;
        let (elf, db, _ws) = self.resolve_elf_and_db(params)?;
        let items: Vec<SymbolCompleteItem> = db
            .list_globals(filter, limit)
            .into_iter()
            .map(|item| SymbolCompleteItem {
                name: item.name,
                type_name: item.type_name,
                address: format!("{:#010x}", item.addr),
            })
            .collect();
        ok(json!({
            "ok": true,
            "elf": elf,
            "items": items,
        }))
    }

    pub(super) fn symbols_sizes(&self, params: &Value) -> RpcResult {
        let top = params["top"].as_u64().unwrap_or(20) as usize;
        let (elf, db, _ws) = self.resolve_elf_and_db(params)?;
        let report = db
            .section_sizes(top)
            .map_err(|e| RpcError::from_diagnostic(Diagnostic::from(&e)))?;
        ok(json!({
            "ok": true,
            "elf": elf,
            "flashBytes": report.flash_bytes,
            "ramBytes": report.ram_bytes,
            "sections": report.sections,
            "largestGlobals": report.largest_globals,
            "largestFunctions": report.largest_functions,
        }))
    }

    pub(super) fn symbols_memory_map(&self, params: &Value) -> RpcResult {
        let max_symbols = params["maxSymbols"].as_u64().unwrap_or(2000) as usize;
        let (elf, db, ws) = self.resolve_elf_and_db(params)?;
        let device = params["device"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                ws.as_deref()
                    .and_then(|dir| engine::project::discover_project(dir).ok())
                    .and_then(|summary| summary.device)
            });
        let specs = device
            .as_deref()
            .map(|dev| crate::memory_region_specs_for_workspace(dev, ws.as_deref()))
            .unwrap_or_default();
        let map = db
            .memory_map(&specs, max_symbols)
            .map_err(|e| RpcError::from_diagnostic(Diagnostic::from(&e)))?;
        ok(json!({
            "ok": true,
            "elf": elf,
            "device": device,
            "flashBytes": map.flash_bytes,
            "ramBytes": map.ram_bytes,
            "regions": map.regions,
            "sections": map.sections,
            "symbols": map.symbols,
        }))
    }

    pub(super) fn visualizers_reload(&self, params: &Value) -> RpcResult {
        let files: Vec<PathBuf> = match params.get("files") {
            None | Some(Value::Null) => Vec::new(),
            Some(val) => {
                let arr = val
                    .as_array()
                    .ok_or_else(|| invalid("files must be an array of paths"))?;
                arr.iter()
                    .map(|item| {
                        item.as_str()
                            .map(PathBuf::from)
                            .ok_or_else(|| invalid("each entry in files must be a string"))
                    })
                    .collect::<Result<Vec<_>, _>>()?
            }
        };
        let base_files = self
            .sampler
            .workspace()
            .map(|workspace| engine::project::ProjectConfig::discover_visualizer_files(&workspace));
        let reloaded = self
            .sampler
            .reload_visualizers(base_files.as_deref(), &files)
            .map_err(server_error)?;
        ok(json!({ "reloaded": reloaded }))
    }
}
