use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use engine::session::{DisplayFrame, RunState, Session, VariableView, MAIN_THREAD};
use haltd_contracts::StopId;
use serde_json::{json, Value};

use super::handlers_ext::{field_bits, field_value_text, read_svd_register};
use super::{fail, hex, parse_address, Dap, Handled, RtosThreadView, VarNode};

/// Largest single memory request, to keep the event loop responsive.
const MAX_MEMORY_REQUEST: usize = 1 << 20;

fn variable_json(
    view: VariableView,
    reference: i64,
    expression: Option<String>,
    hex_format: bool,
) -> Value {
    let place = view.place;
    let display_value = match (hex_format, &view.raw_hex) {
        (true, Some(raw)) => raw.clone(),
        _ => view.value,
    };
    let mut out = json!({
        "name": view.name,
        "value": display_value,
        "type": view.type_name,
        "variablesReference": reference,
    });
    if let Some(expression) = expression {
        out["evaluateName"] = json!(expression);
    }
    if let Some(place) = place.filter(Session::place_in_memory) {
        out["memoryReference"] = json!(hex(place.addr));
    }
    if let Some(raw_hex) = view.raw_hex {
        out["haltdRawHex"] = json!(raw_hex);
    }
    if let Some(size) = view.size {
        out["haltdSize"] = json!(size);
    }
    if let Some(bit_range) = view.bit_range {
        out["haltdBitRange"] = json!(bit_range);
    }
    if let Some(scalar_kind) = view.scalar_kind {
        out["haltdScalarKind"] = json!(scalar_kind);
    }
    out
}

/// Expression for a tree entry, if there is one the evaluator can parse.
pub(super) fn child_expression(
    parent: Option<&str>,
    name: &str,
    deref_ptr: bool,
) -> Option<String> {
    let expression = match parent {
        None => name.to_owned(),
        Some(parent) => symbols::child_expr_at(parent, name, deref_ptr),
    };
    symbols::parse(&expression).is_ok().then_some(expression)
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl Dap {
    pub(super) fn read_memory(&mut self, arguments: &Value) -> Handled {
        let reference = arguments["memoryReference"]
            .as_str()
            .ok_or("readMemory needs a memoryReference")?;
        let address = parse_address(reference, arguments["offset"].as_i64().unwrap_or(0))?;
        let count = arguments["count"].as_u64().unwrap_or(0) as usize;
        if count > MAX_MEMORY_REQUEST {
            return Err(format!("reading {count} bytes at once is not supported").into());
        }
        let bytes = self.session()?.read_memory(address, count).map_err(fail)?;
        let mut body = json!({"address": hex(address)});
        if count > bytes.len() {
            body["unreadableBytes"] = json!(count - bytes.len());
        }
        if !bytes.is_empty() {
            body["data"] = json!(BASE64.encode(&bytes));
        }
        Ok(body)
    }

    pub(super) fn write_memory(&mut self, arguments: &Value) -> Handled {
        let reference = arguments["memoryReference"]
            .as_str()
            .ok_or("writeMemory needs a memoryReference")?;
        let address = parse_address(reference, arguments["offset"].as_i64().unwrap_or(0))?;
        let data = BASE64
            .decode(arguments["data"].as_str().unwrap_or(""))
            .map_err(|_| "the data is not valid base64".to_owned())?;
        let length = data.len();
        self.session()?.write_memory(address, data).map_err(fail)?;
        self.client
            .event("invalidated", json!({"areas": ["variables"]}));
        Ok(json!({"bytesWritten": length}))
    }

    pub(super) fn set_variable(&mut self, arguments: &Value) -> Handled {
        let reference = arguments["variablesReference"].as_i64().unwrap_or(0);
        let name = arguments["name"]
            .as_str()
            .ok_or("setVariable needs a name")?;
        let value = arguments["value"]
            .as_str()
            .ok_or("setVariable needs a value")?;
        let node = self.handles.get_var(reference)?;
        match *node {
            VarNode::Registers { thread, frame } | VarNode::Fpu { thread, frame } => {
                let written = self
                    .session()?
                    .write_register(thread, frame, name, value)
                    .map_err(fail)?;
                Ok(json!({"value": hex(written)}))
            }
            VarNode::Peripheral(ref peripheral) => {
                let peripheral = peripheral.clone();
                self.write_peripheral(&peripheral, name, None, value)
            }
            VarNode::PeripheralRegister {
                ref peripheral,
                ref register,
                ..
            } => {
                let (peripheral, register) = (peripheral.clone(), register.clone());
                self.write_peripheral(&peripheral, &register, Some(name), value)
            }
            _ => {
                let (place, _) = self.place_of(reference, name)?;
                let place = place.ok_or("this value cannot be changed")?;
                let session = self.session()?;
                session.write_place(place, value).map_err(fail)?;
                let view = session.view_global(name.to_owned(), place);
                Ok(json!({"value": view.value,"haltdRawHex":view.raw_hex}))
            }
        }
    }

    fn require_operator_stop(&self, params: &Value) -> Result<(), crate::diagnose::Diagnostic> {
        let stop = self.core.active_stop.ok_or("target must be halted")?;
        if params["stopId"] != stop.get() {
            return Err("stale debug stop".into());
        }
        Ok(())
    }

    pub(super) fn operator_locals(&mut self, params: &Value) -> Handled {
        self.require_operator_stop(params)?;
        let reference = if let Some(reference) = params["variablesReference"].as_i64() {
            if !matches!(
                self.handles.get_var(reference)?,
                VarNode::Locals { .. } | VarNode::Children { .. }
            ) {
                return Err("not a local variable scope".into());
            }
            reference
        } else {
            let (thread, frame) = if let Some(id) = params["frameId"].as_i64() {
                self.handles.resolve_frame(id)?
            } else {
                (
                    params["threadId"]
                        .as_i64()
                        .unwrap_or_else(|| self.current_thread()),
                    0,
                )
            };
            self.add_var(VarNode::Locals { thread, frame })
        };
        let mut result = self.variables(&json!({"variablesReference":reference}))?;
        result["variablesReference"] = json!(reference);
        Ok(result)
    }

    pub(super) fn operator_set_local(&mut self, params: &Value) -> Handled {
        self.require_operator_stop(params)?;
        let reference = params["variablesReference"]
            .as_i64()
            .ok_or("missing variable reference")?;
        if !matches!(
            self.handles.get_var(reference)?,
            VarNode::Locals { .. } | VarNode::Children { .. }
        ) {
            return Err("not a local variable scope".into());
        }
        let name = params["name"].as_str().ok_or("missing local name")?;
        let place = self
            .place_of(reference, name)?
            .0
            .ok_or("local has no writable address")?;
        let size = self.session()?.place_size(&place).map_err(fail)?;
        if !self
            .preview
            .broker()
            .ram_ranges()
            .iter()
            .any(|r| r.contains_span(place.addr, size as usize))
        {
            return Err("local edits require an approved plain RAM span".into());
        }
        self.set_variable(params)
    }

    pub(super) fn threads(&mut self) -> Handled {
        let running = self.is_running();
        if running && !self.last_threads.is_empty() {
            return Ok(json!({"threads": self.last_threads}));
        }
        let threads: Vec<Value> = if running {
            vec![json!({"id": MAIN_THREAD, "name": "main"})]
        } else {
            let (active_id, active_label) = self.session()?.active_context_label().map_err(fail)?;
            let mut out = vec![json!({"id": active_id, "name": active_label})];
            if self.rtos_thread_view == RtosThreadView::CurrentFirst {
                if let Some(tasks) = self.session()?.tasks().map_err(fail)? {
                    for task in tasks {
                        if i64::from(task.tcb) != active_id {
                            out.push(json!({
                                "id": task.tcb,
                                "name": format!("{} [{}, {}]", task.name, task.state.name(), task.priority),
                            }));
                        }
                    }
                }
            }
            out
        };
        self.last_threads.clone_from(&threads);
        Ok(json!({"threads": threads}))
    }

    /// `file` as the editor itself spelled it, so it opens the tab it already
    /// has rather than a second one for the same file.
    #[cfg(windows)]
    pub(super) fn editor_path(&self, file: &str) -> String {
        self.editor_paths
            .get(symbols::paths::key(file).as_ref())
            .map_or_else(|| file.to_owned(), Clone::clone)
    }

    #[cfg(not(windows))]
    pub(super) fn editor_path(&self, file: &str) -> String {
        file.to_owned()
    }

    fn frame_json(
        &mut self,
        stop_id: StopId,
        thread: i64,
        index: usize,
        frame: &DisplayFrame,
    ) -> Value {
        let id = self.handles.register_frame(stop_id, thread, index);
        let mut out = json!({
            "id": id,
            "name": frame.name,
            "line": frame.location.as_ref().map_or(0, |l| l.line),
            "column": 1,
            "instructionPointerReference": format!("{:#010x}", frame.pc),
        });
        if let Some(location) = &frame.location {
            out["source"] = json!({
                "name": base_name(&location.file),
                "path": self.editor_path(&location.file),
            });
        }
        if frame.is_exception || frame.is_label {
            out["presentationHint"] = json!("label");
        } else if frame.is_inlined {
            out["name"] = json!(format!("{} [inlined]", frame.name));
        } else if frame.location.is_none() {
            out["presentationHint"] = json!("subtle");
        }
        out
    }

    pub(super) fn stack_trace(&mut self, arguments: &Value) -> Handled {
        if self.is_running() {
            return Err("the target is running".into());
        }
        let thread = arguments["threadId"].as_i64().unwrap_or(MAIN_THREAD);
        let frames = self.session()?.stack_trace(thread).map_err(fail)?;
        let stop_id = self.core.active_stop.unwrap_or_else(|| {
            let id = self.core.enter_stop();
            self.handles.bind(id);
            id
        });
        let start = arguments["startFrame"].as_u64().unwrap_or(0) as usize;
        let levels = match arguments["levels"].as_u64() {
            Some(0) | None => frames.len(),
            Some(levels) => levels as usize,
        };
        let total = frames.len();
        // At a fault, the editor should open on the code that faulted rather
        // than the handler. It skips frames whose source is deemphasized.
        let handler_frames = match self.fault_thread {
            Some(faulted) if faulted == thread => frames
                .iter()
                .position(|frame| frame.is_exception)
                .unwrap_or(0),
            _ => 0,
        };
        let items: Vec<Value> = frames
            .iter()
            .enumerate()
            .skip(start)
            .take(levels)
            .map(|(index, frame)| {
                let mut item = self.frame_json(stop_id, thread, index, frame);
                if index < handler_frames && item["source"].is_object() {
                    item["source"]["presentationHint"] = json!("deemphasize");
                }
                item
            })
            .collect();
        Ok(json!({
            "stackFrames": items,
            "totalFrames": total,
            "haltdStopId": stop_id.get(),
        }))
    }

    pub(super) fn scopes(&mut self, arguments: &Value) -> Handled {
        let frame_id = arguments["frameId"]
            .as_i64()
            .ok_or("scopes needs a frameId")?;
        let (thread, frame) = self.handles.resolve_frame(frame_id)?;
        let locals = self.add_var(VarNode::Locals { thread, frame });
        let registers = self.add_var(VarNode::Registers { thread, frame });
        let globals = self.add_var(VarNode::Globals);
        let mut scopes = vec![
            json!({"name": "Locals", "presentationHint": "locals", "variablesReference": locals, "expensive": false}),
            json!({"name": "Registers", "presentationHint": "registers", "variablesReference": registers, "expensive": false}),
            json!({"name": "Globals", "variablesReference": globals, "expensive": true}),
        ];
        // A bad SVD file is reported when the user opens the view, not here.
        if !matches!(self.session()?.peripherals(), Ok(None)) {
            let peripherals = self.add_var(VarNode::Peripherals);
            scopes.push(json!({"name": "Peripherals", "variablesReference": peripherals, "expensive": true}));
        }
        Ok(json!({"scopes": scopes}))
    }

    fn child_reference(
        &mut self,
        view: &VariableView,
        synthetic: &Arc<Vec<u8>>,
        expr: Option<String>,
    ) -> i64 {
        match (view.expandable, view.place) {
            (true, Some(place)) => self.add_var(VarNode::Children {
                place,
                synthetic: synthetic.clone(),
                expr,
                deref_ptr: view.scalar_kind == Some("pointer"),
            }),
            _ => 0,
        }
    }

    fn views_json(
        &mut self,
        views: Vec<VariableView>,
        synthetic: Arc<Vec<u8>>,
        parent: Option<&str>,
        deref_ptr: bool,
        hex_format: bool,
    ) -> Value {
        let items: Vec<Value> = views
            .into_iter()
            .map(|view| {
                let expression = child_expression(parent, &view.name, deref_ptr);
                let reference = self.child_reference(&view, &synthetic, expression.clone());
                variable_json(view, reference, expression, hex_format)
            })
            .collect();
        json!({"variables": items})
    }

    pub(super) fn variables(&mut self, arguments: &Value) -> Handled {
        let reference = arguments["variablesReference"].as_i64().unwrap_or(0);
        let hex_format = arguments["format"]["hex"].as_bool().unwrap_or(false);
        let node = self.handles.get_var(reference)?;
        match *node {
            VarNode::Locals { thread, frame } => {
                let session = self.session()?;
                let views = session.locals(thread, frame).map_err(fail)?;
                let synthetic = Arc::new(session.synthetic_for(thread, frame).map_err(fail)?);
                Ok(self.views_json(views, synthetic, None, false, hex_format))
            }
            VarNode::Registers { thread, frame } => {
                let registers = self
                    .session()?
                    .registers_view(thread, frame)
                    .map_err(fail)?;
                let mut items: Vec<Value> = registers
                    .into_iter()
                    .map(|(name, value)| {
                        json!({
                            "name": name,
                            "value": hex(value),
                            "variablesReference": 0,
                        })
                    })
                    .collect();
                if self
                    .session()?
                    .fpu_view(thread, frame)
                    .map_err(fail)?
                    .is_some()
                {
                    let reference = self.add_var(VarNode::Fpu { thread, frame });
                    items
                        .push(json!({"name": "FPU", "value": "", "variablesReference": reference}));
                }
                Ok(json!({"variables": items}))
            }
            VarNode::Fpu { thread, frame } => {
                let (singles, status) = self
                    .session()?
                    .fpu_view(thread, frame)
                    .map_err(fail)?
                    .ok_or("the FPU is not available in this frame")?;
                let mut items =
                    vec![json!({"name": "fpscr", "value": hex(status), "variablesReference": 0})];
                items.extend(singles.iter().enumerate().map(|(index, bits)| {
                    json!({
                        "name": format!("s{index}"),
                        "value": format!("{} ({})", f32::from_bits(*bits), hex(*bits)),
                        "variablesReference": 0,
                    })
                }));
                items.extend(
                    singles
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .enumerate()
                        .map(|(index, pair)| {
                            let bits = (u64::from(pair[1]) << 32) | u64::from(pair[0]);
                            json!({
                                "name": format!("d{index}"),
                                "value": format!("{} ({bits:#018x})", f64::from_bits(bits)),
                                "variablesReference": 0,
                            })
                        }),
                );
                Ok(json!({"variables": items}))
            }
            VarNode::Peripherals => {
                let device = self.device()?;
                let items: Vec<Value> = device
                    .peripherals
                    .iter()
                    .map(|peripheral| {
                        let reference = self.add_var(VarNode::Peripheral(peripheral.name.clone()));
                        json!({
                            "name": peripheral.name,
                            "value": hex(peripheral.base),
                            "type": peripheral.description,
                            "variablesReference": reference,
                        })
                    })
                    .collect();
                Ok(json!({"variables": items}))
            }
            VarNode::Peripheral(ref name) => {
                let name = name.clone();
                let device = self.device()?;
                let peripheral = device
                    .peripheral(&name)
                    .ok_or_else(|| format!("no peripheral {name}"))?;
                let mut items = Vec::with_capacity(peripheral.registers.len());
                for register in &peripheral.registers {
                    let (value, text) = read_svd_register(self.session()?, register, false);
                    let reference = match value {
                        Some(value) if !register.fields.is_empty() => {
                            self.add_var(VarNode::PeripheralRegister {
                                peripheral: name.clone(),
                                register: register.name.clone(),
                                value,
                            })
                        }
                        _ => 0,
                    };
                    items.push(json!({
                        "name": register.name,
                        "value": text,
                        "type": register.description,
                        "memoryReference": hex(register.address),
                        "variablesReference": reference,
                    }));
                }
                Ok(json!({"variables": items}))
            }
            VarNode::PeripheralRegister {
                ref peripheral,
                ref register,
                value,
            } => {
                let (peripheral, register) = (peripheral.clone(), register.clone());
                let device = self.device()?;
                let target = device
                    .peripheral(&peripheral)
                    .and_then(|found| found.register(&register))
                    .ok_or_else(|| format!("no register {peripheral}.{register}"))?;
                let items: Vec<Value> = target
                    .fields
                    .iter()
                    .map(|field| {
                        json!({
                            "name": field.name,
                            "value": field_value_text(field, value),
                            "type": format!("{} {}", field_bits(field), field.description),
                            "variablesReference": 0,
                        })
                    })
                    .collect();
                Ok(json!({"variables": items}))
            }
            VarNode::Globals => {
                let session = self.session()?;
                let globals = session.globals();
                let views: Vec<VariableView> = globals
                    .into_iter()
                    .map(|(name, place)| session.view_global(name, place))
                    .collect();
                Ok(self.views_json(views, Arc::new(Vec::new()), None, false, hex_format))
            }
            VarNode::Children {
                place,
                ref synthetic,
                ref expr,
                deref_ptr,
            } => {
                let synthetic = synthetic.clone();
                let expr = expr.clone();
                let views = self
                    .session()?
                    .expand(place, synthetic.as_ref().clone())
                    .map_err(fail)?;
                Ok(self.views_json(views, synthetic, expr.as_deref(), deref_ptr, hex_format))
            }
        }
    }

    pub(super) fn evaluate(&mut self, arguments: &Value) -> Handled {
        let expression = arguments["expression"]
            .as_str()
            .ok_or("evaluate needs an expression")?;
        let hex_format = arguments["format"]["hex"].as_bool().unwrap_or(false);
        let frame = self.handles.resolve_optional_frame(&arguments["frameId"])?;
        let session = self.session()?;
        let view = session.evaluate(expression, frame).map_err(fail)?;
        let synthetic = match frame {
            Some((thread, index)) if *session.state() == RunState::Halted => {
                session.synthetic_for(thread, index).map_err(fail)?
            }
            _ => Vec::new(),
        };
        let memory_reference = view
            .place
            .filter(Session::place_in_memory)
            .map(|p| hex(p.addr));
        let reference =
            self.child_reference(&view, &Arc::new(synthetic), Some(expression.to_owned()));
        let result_text = match (hex_format, &view.raw_hex) {
            (true, Some(raw)) => raw.clone(),
            _ => view.value,
        };
        let mut body = json!({
            "result": result_text,
            "type": view.type_name,
            "variablesReference": reference,
        });
        if let Some(memory) = memory_reference {
            body["memoryReference"] = json!(memory);
        }
        if let Some(raw_hex) = view.raw_hex {
            body["haltdRawHex"] = json!(raw_hex);
        }
        if let Some(size) = view.size {
            body["haltdSize"] = json!(size);
        }
        if let Some(bit_range) = view.bit_range {
            body["haltdBitRange"] = json!(bit_range);
        }
        if let Some(scalar_kind) = view.scalar_kind {
            body["haltdScalarKind"] = json!(scalar_kind);
        }
        Ok(body)
    }
}
