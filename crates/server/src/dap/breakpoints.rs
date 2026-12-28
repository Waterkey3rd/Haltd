use engine::breakpoints::{DataRequest, FunctionBreakpoint, LineBreakpoint, ResolvedBreakpoint};
use engine::conditions::BreakpointOptions;
use engine::session::Session;
use probe_api::WpAccess;
use serde_json::{json, Value};
use symbols::Place;

use crate::diagnose::Diagnostic;

use super::variables::child_expression;
use super::{fail, hex, parse_address, Dap, Handled, VarNode};

fn breakpoint_options(item: &Value) -> BreakpointOptions {
    let text = |key: &str| item[key].as_str().map(str::to_owned);
    BreakpointOptions {
        condition: text("condition"),
        hit_condition: text("hitCondition"),
        log_message: text("logMessage"),
    }
}

/// Encodes what a data breakpoint watches as `address:size:expression`.
fn data_id(address: u32, size: u32, expression: Option<&str>) -> String {
    format!("{address:#x}:{size}:{}", expression.unwrap_or(""))
}

fn parse_data_id(id: &str) -> Option<(u32, u32, Option<String>)> {
    let mut parts = id.splitn(3, ':');
    let address = u32::from_str_radix(parts.next()?.strip_prefix("0x")?, 16).ok()?;
    let size = parts.next()?.parse().ok()?;
    let expression = parts.next().filter(|e| !e.is_empty()).map(str::to_owned);
    Some((address, size, expression))
}

fn parse_access(text: Option<&str>) -> WpAccess {
    match text {
        Some("read") => WpAccess::Read,
        Some("readWrite") => WpAccess::ReadWrite,
        _ => WpAccess::Write,
    }
}

impl Dap {
    /// Serialize changes, including the halt and resume around a running
    /// target. Validation errors precede admission; known resource limits
    /// are returned by the engine as unverified breakpoints, not I/O errors.
    pub(super) fn breakpoint_io<T>(
        &mut self,
        change: impl FnOnce(&mut Session) -> engine::session::Result<T>,
    ) -> Result<T, Diagnostic> {
        let Some(preview) = self.preview.clone() else {
            return change(self.session()?).map_err(fail);
        };
        let session = self.session()?;
        let owner = preview.dap_owner().ok_or("no DAP control")?;
        let broker = preview.broker();
        let op = broker
            .begin_breakpoints(&owner)
            .map_err(|e| e.to_string())?;
        let result = change(session).map_err(fail).and_then(|value| {
            broker
                .end_breakpoints(&owner, op)
                .map_err(|e| Diagnostic::from(e.to_string()))?;
            Ok(value)
        });
        if let Err(err) = &result {
            self.fail_debug_operation(format!("breakpoint update uncertain: {}", err.message));
        }
        result
    }

    pub(super) fn set_breakpoints(&mut self, arguments: &Value) -> Handled {
        let path = arguments["source"]["path"]
            .as_str()
            .ok_or("setBreakpoints needs a source path")?;
        let lines: Vec<LineBreakpoint> = arguments["breakpoints"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        Some(LineBreakpoint {
                            line: item["line"].as_u64()? as u32,
                            options: breakpoint_options(item),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let resolved =
            self.breakpoint_io(|s| s.set_source_breakpoints(&symbols::paths::key(path), &lines))?;
        #[cfg(windows)]
        for file in resolved.iter().filter_map(|item| item.file.as_ref()) {
            self.editor_paths
                .insert(symbols::paths::key(file).into_owned(), path.to_owned());
        }
        let items: Vec<Value> = resolved
            .iter()
            .map(|item| self.describe_breakpoint(item))
            .collect();
        Ok(json!({"breakpoints": items}))
    }

    pub(super) fn set_function_breakpoints(&mut self, arguments: &Value) -> Handled {
        let functions: Vec<FunctionBreakpoint> = arguments["breakpoints"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        Some(FunctionBreakpoint {
                            name: item["name"].as_str()?.to_owned(),
                            options: breakpoint_options(item),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let resolved = self.breakpoint_io(|s| s.set_function_breakpoints(&functions))?;
        let items: Vec<Value> = resolved
            .iter()
            .map(|item| self.describe_breakpoint(item))
            .collect();
        Ok(json!({"breakpoints": items}))
    }

    pub(super) fn set_exception_breakpoints(&mut self, arguments: &Value) -> Handled {
        let filters: Vec<String> = arguments["filters"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        self.breakpoint_io(|s| s.set_exception_filters(&filters))?;
        Ok(json!({}))
    }

    /// The object behind an entry of the Variables view.
    pub(super) fn place_of(
        &mut self,
        reference: i64,
        name: &str,
    ) -> Result<(Option<Place>, Option<String>), Diagnostic> {
        let node = self.handles.get_var(reference)?;
        match *node {
            VarNode::Locals { thread, frame } => {
                let place = self
                    .session()?
                    .local_place(thread, frame, name)
                    .map_err(fail)?;
                // A local has no name that means anything after a reload.
                Ok((place, None))
            }
            VarNode::Globals => {
                let session = self.session()?;
                let place = session
                    .globals()
                    .into_iter()
                    .find(|(global, _)| global == name)
                    .map(|(_, place)| place);
                Ok((place, Some(name.to_owned())))
            }
            VarNode::Children {
                place,
                ref synthetic,
                ref expr,
            } => {
                let (synthetic, expr) = (synthetic.clone(), expr.clone());
                let views = self
                    .session()?
                    .expand(place, synthetic.as_ref().clone())
                    .map_err(fail)?;
                let child = views.into_iter().find(|view| view.name == name);
                Ok((
                    child.and_then(|view| view.place),
                    child_expression(expr.as_deref(), name),
                ))
            }
            _ => Ok((None, None)),
        }
    }

    pub(super) fn data_breakpoint_info(&mut self, arguments: &Value) -> Handled {
        let name = arguments["name"]
            .as_str()
            .ok_or("dataBreakpointInfo needs a name")?;
        let reference = arguments["variablesReference"].as_i64().unwrap_or(0);
        let (place, expression) = if reference > 0 {
            self.place_of(reference, name)?
        } else {
            let frame = self.handles.resolve_optional_frame(&arguments["frameId"])?;
            let view = self.session()?.evaluate(name, frame).map_err(fail)?;
            (view.place, Some(name.to_owned()))
        };
        let refuse = |why: &str| Ok(json!({"dataId": null, "description": why}));
        let Some(place) = place.filter(Session::place_in_memory) else {
            return refuse("this value is not in memory");
        };
        if place.bits.is_some() {
            return refuse("a bit-field cannot be watched by itself");
        }
        let size = self.session()?.place_size(&place).map_err(fail)?;
        if !size.is_power_of_two() || !place.addr.is_multiple_of(size) {
            return refuse("the hardware can only watch a power-of-two size aligned to itself");
        }
        Ok(json!({
            "dataId": self.scoped_data_id(place.addr, size, expression.as_deref()),
            "description": format!("{name} ({size} bytes at {})", hex(place.addr)),
            "accessTypes": ["read", "write", "readWrite"],
            "canPersist": false,
        }))
    }

    fn scoped_data_id(&self, addr: u32, size: u32, expr: Option<&str>) -> String {
        let id = data_id(addr, size, expr);
        if self.data_epoch == 0 {
            id
        } else {
            format!("{}@{id}", self.data_epoch)
        }
    }

    /// The engine has already resolved expressions and placed the new DWT
    /// slots. Keep both DAP merge lists in sync without programming them again.
    pub(super) fn refresh_data_requests(&mut self) {
        self.data_epoch += 1;
        let Some(session) = &self.session else { return };
        for requests in [&mut self.dap_data_breakpoints, &mut self.custom_watchpoints] {
            requests.retain_mut(|old| {
                let Some(current) = session.active_data_breakpoints().find(|d| {
                    d.expression.is_some()
                        && d.expression == old.expression
                        && d.access == old.access
                }) else {
                    return false;
                };
                old.addr = current.addr;
                old.size = current.size;
                true
            });
        }
    }

    fn merged_data_requests(&self) -> Vec<DataRequest> {
        let mut merged = self.dap_data_breakpoints.clone();
        for wp in &self.custom_watchpoints {
            if !merged
                .iter()
                .any(|d| d.addr == wp.addr && d.size == wp.size && d.access == wp.access)
            {
                merged.push(wp.clone());
            }
        }
        merged
    }

    fn watchpoint_list_json(&self) -> Value {
        let items: Vec<Value> = self
            .custom_watchpoints
            .iter()
            .map(|wp| {
                let access = match wp.access {
                    WpAccess::Read => "read",
                    WpAccess::ReadWrite => "readWrite",
                    WpAccess::Write => "write",
                };
                json!({
                    "address": hex(wp.addr),
                    "size": wp.size,
                    "access": access,
                    "expression": wp.expression,
                })
            })
            .collect();
        json!({"watchpoints": items})
    }

    pub(super) fn custom_watchpoint(&mut self, arguments: &Value) -> Handled {
        let action = arguments["action"].as_str().unwrap_or("list");
        match action {
            "list" => Ok(self.watchpoint_list_json()),
            "clear" => {
                self.custom_watchpoints.clear();
                let merged = self.merged_data_requests();
                self.breakpoint_io(|s| s.set_data_breakpoints(&merged))?;
                Ok(self.watchpoint_list_json())
            }
            "remove" => {
                let reference = arguments["address"]
                    .as_str()
                    .ok_or("watchpoint remove needs an address")?;
                let addr = parse_address(reference, 0)?;
                self.custom_watchpoints.retain(|wp| wp.addr != addr);
                let merged = self.merged_data_requests();
                self.breakpoint_io(|s| s.set_data_breakpoints(&merged))?;
                Ok(self.watchpoint_list_json())
            }
            "set" => {
                let reference = arguments["address"]
                    .as_str()
                    .ok_or("watchpoint set needs an address")?;
                let addr = parse_address(reference, 0)?;
                let size = arguments["size"].as_u64().unwrap_or(4) as u32;
                if !matches!(size, 1 | 2 | 4) || !addr.is_multiple_of(size) {
                    return Err("DWT watchpoint requires a 1, 2, or 4-byte aligned address".into());
                }
                let access = parse_access(arguments["access"].as_str());
                let expression = arguments["expression"].as_str().map(str::to_owned);
                let prev = self.custom_watchpoints.clone();
                self.custom_watchpoints.retain(|wp| wp.addr != addr);
                self.custom_watchpoints.push(DataRequest {
                    addr,
                    size,
                    access,
                    expression,
                    options: BreakpointOptions::default(),
                });
                let merged = self.merged_data_requests();
                let resolved = self.breakpoint_io(|s| s.set_data_breakpoints(&merged))?;
                if let Some(last) = resolved.last().filter(|r| !r.verified) {
                    self.custom_watchpoints = prev;
                    let rollback = self.merged_data_requests();
                    self.breakpoint_io(|s| s.set_data_breakpoints(&rollback))?;
                    return Err(last
                        .message
                        .clone()
                        .unwrap_or_else(|| "no DWT comparator available".to_owned())
                        .into());
                }
                Ok(self.watchpoint_list_json())
            }
            other => Err(format!("unknown watchpoint action {other:?}").into()),
        }
    }

    pub(super) fn set_data_breakpoints(&mut self, arguments: &Value) -> Handled {
        let mut requests = Vec::new();
        for item in arguments["breakpoints"].as_array().into_iter().flatten() {
            let id = item["dataId"]
                .as_str()
                .ok_or("a data breakpoint needs a dataId")?;
            let id = if self.data_epoch == 0 {
                id
            } else {
                id.strip_prefix(&format!("{}@", self.data_epoch))
                    .ok_or("stale dataId after reload; request dataBreakpointInfo again")?
            };
            let (addr, size, expression) =
                parse_data_id(id).ok_or_else(|| format!("invalid dataId {id:?}"))?;
            requests.push(DataRequest {
                addr,
                size,
                access: parse_access(item["accessType"].as_str()),
                expression,
                options: breakpoint_options(item),
            });
        }
        self.dap_data_breakpoints = requests.clone();
        let merged = self.merged_data_requests();
        let resolved = self.breakpoint_io(|s| s.set_data_breakpoints(&merged))?;
        let items: Vec<Value> = resolved
            .iter()
            .take(self.dap_data_breakpoints.len())
            .map(|item| self.describe_breakpoint(item))
            .collect();
        Ok(json!({"breakpoints": items}))
    }

    pub(super) fn report_breakpoint_changes(&self, changes: &[ResolvedBreakpoint]) {
        for breakpoint in changes {
            self.client.event(
                "breakpoint",
                json!({"reason": "changed", "breakpoint": self.describe_breakpoint(breakpoint)}),
            );
        }
    }

    pub(super) fn describe_breakpoint(&self, breakpoint: &ResolvedBreakpoint) -> Value {
        let mut out = json!({
            "id": breakpoint.id,
            "verified": breakpoint.verified,
            "line": breakpoint.line,
        });
        if let Some(file) = &breakpoint.file {
            out["source"] = json!({"path": self.editor_path(file)});
        }
        if let Some(message) = &breakpoint.message {
            out["message"] = json!(message);
        }
        out
    }
}
