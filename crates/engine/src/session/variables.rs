use probe_api::Reg;
use symbols::{
    BaseEncoding, FrameRegisters, LocalVar, Located, MemoryReader, Number, Place, Scalar, TypeKind,
};
use visualizer::Visualized;

use super::{
    EngineError, FrameMemory, Result, RunState, Session, VariableView, SUMMARY_LIMIT,
    SUMMARY_OPTIONS, SYNTHETIC_BASE,
};

/// Variables by name, plus the bytes backing register-held ones.
pub(super) type NamedLocals = (Vec<(String, Place)>, Vec<u8>);

/// A frame's variables, plus the bytes backing register-held ones.
type FrameLocals = (Vec<(LocalVar, Option<Place>)>, Vec<u8>);

impl Session {
    /// Locals of a display frame, as named places in an overlay memory.
    fn frame_locals(&mut self, thread: i64, index: usize) -> Result<FrameLocals> {
        let stack = self.ensure_stack(thread)?;
        let Some(display) = stack.display.get(index).cloned() else {
            return Err(EngineError::Other(format!("no frame {index}")));
        };
        if display.is_exception || display.is_label {
            return Ok((Vec::new(), Vec::new()));
        }
        let real = stack.frames[display.real].clone();
        let floats = if display.real == 0 {
            self.floats()
        } else {
            None
        };
        let chain = self.db.scope_at(real.lookup_pc)?;
        let Some(scope) = chain.get(display.chain_index) else {
            return Ok((Vec::new(), Vec::new()));
        };
        let db = self.db.clone();
        let registers = FrameRegisters {
            pc: real.lookup_pc,
            r: &real.registers,
            s: floats.as_ref(),
            cfa: real.cfa,
        };

        let mut synthetic = Vec::new();
        let mut locals: Vec<(LocalVar, Option<Place>)> = Vec::new();
        for var in &scope.vars {
            if locals.iter().any(|(seen, _)| seen.name == var.name) {
                continue; // An inner block's variable shadows this one.
            }
            let place = match (var.ty, db.locate(var, &registers, &mut self.memory)) {
                (Some(ty), Ok(Located::Memory(addr))) => Some(Place::new(addr, ty)),
                (Some(ty), Ok(Located::Bytes(bytes))) => {
                    let addr = SYNTHETIC_BASE + synthetic.len() as u32;
                    let size = db.size_of(ty, 0).unwrap_or(bytes.len() as u64) as usize;
                    let mut value = bytes;
                    value.resize(size, 0);
                    synthetic.extend_from_slice(&value);
                    Some(Place::new(addr, ty))
                }
                _ => None,
            };
            locals.push((var.clone(), place));
        }
        Ok((locals, synthetic))
    }

    fn view(&mut self, name: String, place: Place, synthetic: Vec<u8>) -> VariableView {
        let db = self.db.clone();
        let type_name = db.type_name(place.ty);
        let size = db
            .place_size(&place)
            .ok()
            .and_then(|s| u32::try_from(s).ok());
        let bit_range = place.bits.map(|bits| {
            if bits.bit_size <= 1 {
                format!("[{}]", bits.bit_offset)
            } else {
                format!(
                    "[{}:{}]",
                    bits.bit_offset + bits.bit_size - 1,
                    bits.bit_offset
                )
            }
        });
        let mut memory = FrameMemory {
            inner: &mut self.memory,
            synthetic,
        };
        let mut raw_hex = None;
        let mut scalar_kind = None;
        if let Some(scalar) = Scalar::of(&db, &place) {
            if let Ok((_, info)) = db.strip(place.ty) {
                scalar_kind = Some(match &info.kind {
                    TypeKind::Base(BaseEncoding::Bool) => "bool",
                    TypeKind::Base(BaseEncoding::Float) => "float",
                    TypeKind::Pointer(_) | TypeKind::Reference(_) => "pointer",
                    TypeKind::Enum { .. } => "enum",
                    TypeKind::Base(BaseEncoding::Signed | BaseEncoding::SignedChar) => "signed",
                    _ => "unsigned",
                });
            }
            let mut buf = [0u8; 8];
            let len = (scalar.size as usize).min(buf.len());
            if memory.read(place.addr, &mut buf[..len]).is_ok() {
                let raw = buf[..len]
                    .iter()
                    .rev()
                    .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte));
                let (bits_val, hex_digits) = match scalar.bits {
                    Some(bits) => {
                        let shifted = raw >> bits.bit_offset;
                        let masked = if bits.bit_size < 64 {
                            shifted & ((1u64 << bits.bit_size) - 1)
                        } else {
                            shifted
                        };
                        (masked, (bits.bit_size as usize).div_ceil(4).max(1))
                    }
                    None => (raw, (scalar.size as usize * 2).max(1)),
                };
                raw_hex = Some(format!("0x{bits_val:0width$x}", width = hex_digits));
            }
        }
        let visualized = self
            .visualizers
            .as_ref()
            .and_then(|rules| rules.apply(&db, &mut memory, place));
        if let Some(Visualized {
            summary: Some(summary),
            children,
        }) = &visualized
        {
            let expandable = children.as_ref().map_or_else(
                || {
                    db.children(&place, &mut memory)
                        .is_ok_and(|list| !list.is_empty())
                },
                |list| !list.is_empty(),
            );
            return VariableView {
                name,
                type_name,
                value: summary.clone(),
                place: Some(place),
                expandable,
                raw_hex,
                size,
                bit_range,
                scalar_kind,
            };
        }
        let too_big = db
            .place_size(&place)
            .map_or(true, |size| size > SUMMARY_LIMIT);
        let value = if too_big {
            "{...}".to_owned()
        } else {
            db.render_place(&place, &mut memory, &SUMMARY_OPTIONS)
                .unwrap_or_else(|error| format!("<{error}>"))
        };
        let expandable = db
            .children(&place, &mut memory)
            .map(|children| !children.is_empty())
            .unwrap_or(false);
        VariableView {
            name,
            type_name,
            value,
            place: Some(place),
            expandable,
            raw_hex,
            size,
            bit_range,
            scalar_kind,
        }
    }

    /// Bytes behind register-held locals of a frame, needed to expand them.
    pub fn synthetic_for(&mut self, thread: i64, index: usize) -> Result<Vec<u8>> {
        Ok(self.frame_locals(thread, index)?.1)
    }

    pub fn locals(&mut self, thread: i64, index: usize) -> Result<Vec<VariableView>> {
        let (locals, synthetic) = self.frame_locals(thread, index)?;
        let mut views = Vec::with_capacity(locals.len());
        for (var, place) in locals {
            views.push(match place {
                Some(place) => self.view(var.name, place, synthetic.clone()),
                None => VariableView {
                    name: var.name,
                    type_name: var.ty.map_or_else(String::new, |ty| self.db.type_name(ty)),
                    value: "<optimized out>".to_owned(),
                    place: None,
                    expandable: false,
                    raw_hex: None,
                    size: None,
                    bit_range: None,
                    scalar_kind: None,
                },
            });
        }
        Ok(views)
    }

    pub fn expand(&mut self, place: Place, synthetic: Vec<u8>) -> Result<Vec<VariableView>> {
        let db = self.db.clone();
        let children = {
            let mut memory = FrameMemory {
                inner: &mut self.memory,
                synthetic: synthetic.clone(),
            };
            let visualized = self
                .visualizers
                .as_ref()
                .and_then(|rules| rules.apply(&db, &mut memory, place))
                .and_then(|result| result.children);
            match visualized {
                Some(children) => children,
                None => db.children(&place, &mut memory)?,
            }
        };
        Ok(children
            .into_iter()
            .map(|(name, child)| self.view(name, child, synthetic.clone()))
            .collect())
    }

    /// Registers as a frame sees them. Registers the unwinder cannot recover
    /// are left out; special registers only exist for the running frame.
    pub fn registers_view(&mut self, thread: i64, index: usize) -> Result<Vec<(String, u32)>> {
        let stack = self.ensure_stack(thread)?;
        let Some(display) = stack.display.get(index) else {
            return Ok(Vec::new());
        };
        if display.is_label {
            return Ok(Vec::new());
        }
        let registers = stack.frames[display.real].registers;
        const NAMES: [&str; 16] = [
            "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12", "sp",
            "lr", "pc",
        ];
        let mut view: Vec<(String, u32)> = NAMES
            .iter()
            .zip(registers)
            .filter_map(|(name, value)| value.map(|value| ((*name).to_owned(), value)))
            .collect();
        if self.is_live_frame(thread, index)? {
            const SPECIAL: [(&str, Reg); 7] = [
                ("xpsr", Reg::Xpsr),
                ("msp", Reg::Msp),
                ("psp", Reg::Psp),
                ("primask", Reg::Primask),
                ("basepri", Reg::Basepri),
                ("faultmask", Reg::Faultmask),
                ("control", Reg::Control),
            ];
            let values = self.call(|probe| {
                let ids = SPECIAL.map(|(_, register)| register);
                let mut values = [0u32; SPECIAL.len()];
                probe.read_core_regs(&ids, &mut values)?;
                Ok(values)
            })?;
            view.extend(
                SPECIAL
                    .iter()
                    .zip(values)
                    .map(|((name, _), value)| ((*name).to_owned(), value)),
            );
        }
        Ok(view)
    }

    /// FPU state of the running frame: S0-S31 and FPSCR.
    pub fn fpu_view(&mut self, thread: i64, index: usize) -> Result<Option<([u32; 32], u32)>> {
        if !self.is_live_frame(thread, index)? {
            return Ok(None);
        }
        let Some(singles) = self.floats() else {
            return Ok(None);
        };
        let status = self.call(|probe| {
            let mut value = [0u32; 1];
            probe.read_core_regs(&[Reg::Fpscr], &mut value)?;
            Ok(value[0])
        })?;
        Ok(Some((singles, status)))
    }

    /// Variables of a frame as places, to find one by name.
    pub fn local_place(&mut self, thread: i64, index: usize, name: &str) -> Result<Option<Place>> {
        let (locals, _) = self.stop_locals_at(thread, index)?;
        Ok(locals
            .into_iter()
            .find(|(local, _)| local == name)
            .map(|(_, place)| place))
    }

    pub(super) fn stop_locals_at(&mut self, thread: i64, index: usize) -> Result<NamedLocals> {
        let (locals, synthetic) = self.frame_locals(thread, index)?;
        Ok((
            locals
                .into_iter()
                .filter_map(|(var, place)| place.map(|place| (var.name, place)))
                .collect(),
            synthetic,
        ))
    }

    pub fn place_in_memory(place: &Place) -> bool {
        place.addr < SYNTHETIC_BASE
    }

    pub fn place_size(&self, place: &Place) -> Result<u32> {
        Ok(self.db.place_size(place)? as u32)
    }

    pub fn globals(&mut self) -> Vec<(String, Place)> {
        let db = self.db.clone();
        let mut out = Vec::new();
        for variable in db.all_globals() {
            if let Ok(Some(ty)) = db.variable_type(&variable) {
                out.push((variable.name, Place::new(variable.addr, ty)));
            }
        }
        out.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        out
    }

    pub fn view_global(&mut self, name: String, place: Place) -> VariableView {
        self.view(name, place, Vec::new())
    }

    /// Evaluate an expression in a frame, or globally without one. The target
    /// may be running: global reads go straight to memory.
    pub fn evaluate(
        &mut self,
        expression: &str,
        frame: Option<(i64, usize)>,
    ) -> Result<VariableView> {
        let (locals, synthetic) = match frame {
            Some((thread, index)) if self.state == RunState::Halted => {
                self.frame_locals(thread, index)?
            }
            _ => (Vec::new(), Vec::new()),
        };
        let named: Vec<(String, Place)> = locals
            .into_iter()
            .filter_map(|(var, place)| place.map(|place| (var.name, place)))
            .collect();
        if self.state == RunState::Running {
            self.memory.clear();
        }
        let db = self.db.clone();
        let parsed = symbols::parse(expression)?;
        let evaluated = {
            let mut memory = FrameMemory {
                inner: &mut self.memory,
                synthetic: synthetic.clone(),
            };
            db.evaluate_with(&parsed, &mut memory, &named)?
        };
        Ok(match evaluated {
            symbols::Evaluated::Place(place) => self.view(expression.to_owned(), place, synthetic),
            symbols::Evaluated::Value(number) => {
                let (raw_hex, size, scalar_kind) = match number {
                    Number::Int(n) => {
                        let fits_u32 = n >= i128::from(i32::MIN) && n <= i128::from(u32::MAX);
                        let raw = if fits_u32 {
                            format!("{:#010x}", n as u32)
                        } else {
                            format!("{:#018x}", n as u64)
                        };
                        (
                            Some(raw),
                            Some(if fits_u32 { 4 } else { 8 }),
                            Some(if n < 0 { "signed" } else { "unsigned" }),
                        )
                    }
                    Number::Float(f) => (
                        Some(format!("{:#018x}", f.to_bits())),
                        Some(8),
                        Some("float"),
                    ),
                };
                VariableView {
                    name: expression.to_owned(),
                    type_name: String::new(),
                    value: number.to_string(),
                    place: None,
                    expandable: false,
                    raw_hex,
                    size,
                    bit_range: None,
                    scalar_kind,
                }
            }
            symbols::Evaluated::Address { value, target } => VariableView {
                name: expression.to_owned(),
                type_name: format!("{}*", db.type_name(target)),
                value: format!("{value:#010x}"),
                place: None,
                expandable: false,
                raw_hex: Some(format!("{value:#010x}")),
                size: Some(4),
                bit_range: None,
                scalar_kind: Some("pointer"),
            },
        })
    }
}
