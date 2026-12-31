//! External byte channels share the registry lifecycle with scalar sources.
use super::*;
use haltd_run::{RawRttChunk, RttChannelDesc};
use rtt::{read_byte_chunks_since, ByteChunkRecord};

impl ByteChunkRecord for StoredByteChunk {
    type Output = Self;
    fn record(&self) -> &Self {
        self
    }
    fn byte_offset(&self) -> u64 {
        self.byte_offset
    }

    fn payload_len(&self) -> usize {
        self.bytes.len()
    }

    fn slice_suffix(&self, skip: usize, new_offset: u64) -> Self {
        Self {
            byte_offset: new_offset,
            read_boundary: skip == 0 && self.read_boundary,
            bytes: self.bytes[skip..].to_vec(),
            ..*self
        }
    }
}

impl ExternalSourceRegistry {
    /// Register or reuse an external raw byte channel (e.g. CAN/UART stream).
    pub fn register_byte_channel(
        &self,
        spec: RegisterByteChannelSpec,
    ) -> Result<ExternalByteChannelInfo, String> {
        let canonical = Self::canonical_name(&spec.name, spec.source_group.as_deref());
        if canonical.is_empty() {
            return Err("byte channel name must be non-empty".to_owned());
        }
        let mut guard = self.byte_channels.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = guard.values().find(|s| s.info.name == canonical) {
            if state.info.role != spec.role || state.info.owner_id != spec.owner_id {
                return Err("byte channel owner or role mismatch".into());
            }
            return Ok(state.info.clone());
        }
        if guard.len() >= MAX_EXTERNAL_BYTE_CHANNELS {
            return Err(format!(
                "external byte channel limit ({MAX_EXTERNAL_BYTE_CHANNELS}) exceeded"
            ));
        }
        let owner_count = guard
            .values()
            .filter(|s| s.info.owner_id == spec.owner_id)
            .count();
        if owner_count >= MAX_BYTE_CHANNELS_PER_OWNER {
            return Err(format!(
                "per-owner external byte channel limit ({MAX_BYTE_CHANNELS_PER_OWNER}) exceeded"
            ));
        }
        let ch = match spec.channel {
            Some(c) if c < 16 => {
                return Err(
                    "external byte channels must use channel >= 16 (0..15 reserved for hardware RTT)"
                        .to_owned(),
                );
            }
            Some(c) if guard.contains_key(&c) => {
                return Err(format!("external byte channel {c} already registered"));
            }
            Some(c) => c,
            None => loop {
                let cand = self.next_byte_channel.fetch_add(1, Ordering::Relaxed);
                if !guard.contains_key(&cand) {
                    break cand;
                }
            },
        };
        let info = ExternalByteChannelInfo {
            channel: ch,
            name: canonical,
            role: spec.role,
            source_group: spec.source_group,
            time_quality: spec.time_quality,
            owner_id: spec.owner_id,
            total_bytes: 0,
            chunks_received: 0,
            dropped_chunks: 0,
        };
        let generation = self.next_byte_generation.fetch_add(1, Ordering::Relaxed);
        guard.insert(
            ch,
            ByteChannelState {
                generation,
                budget: RateBudget::new(16 * 1024 * 1024),
                info: info.clone(),
                chunks: VecDeque::new(),
            },
        );
        Ok(info)
    }

    /// Push raw bytes into an external byte channel; fans out to active Run if `role == Source`.
    #[allow(clippy::too_many_arguments)]
    pub fn push_bytes(
        &self,
        runs: &RunService,
        channel: u32,
        bytes: Vec<u8>,
        host_capture_ns: Option<i64>,
        now_ns: i64,
        explicit_offset: Option<u64>,
        clock_epoch: u64,
        read_boundary: bool,
        grant: Option<&PluginTokenGrant>,
    ) -> Result<PushBytesResult, String> {
        if bytes.len() > MAX_BYTES_PER_PUSH {
            return Err(format!(
                "byte chunk of {} bytes exceeds limit ({MAX_BYTES_PER_PUSH})",
                bytes.len()
            ));
        }
        let len = bytes.len();
        let server_stamped = host_capture_ns.is_none();
        let host_capture_ns = host_capture_ns.unwrap_or(now_ns);
        let (byte_offset, role, name, time_quality) = {
            let mut guard = self.byte_channels.lock().unwrap_or_else(|e| e.into_inner());
            let state = guard
                .get_mut(&channel)
                .ok_or_else(|| format!("unknown external byte channel {channel}"))?;
            if let Some(grant) = grant {
                grant.check_owner(state.info.owner_id.as_deref(), state.info.role)?;
            }
            if server_stamped && state.info.time_quality != TimeQuality::HostCaptureOnly {
                return Err("server timestamps require hostCaptureOnly quality".into());
            }
            let offset = match explicit_offset {
                Some(off) if off >= state.info.total_bytes => off,
                Some(off) => {
                    return Err(format!(
                        "non-monotonic byteOffset {off} on channel {channel} (expected >= {})",
                        state.info.total_bytes
                    ));
                }
                None => state.info.total_bytes,
            };
            let end = offset
                .checked_add(len as u64)
                .ok_or("byte offset overflow")?;
            let mut owner_budgets = self
                .owner_byte_budgets
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let owner_budget = owner_budgets
                .entry(Self::owner_key(state.info.owner_id.as_deref()).to_owned())
                .or_insert_with(|| RateBudget::new(OWNER_MAX_BYTES_PER_SEC));
            charge_pair(&mut state.budget, owner_budget, len)?;
            state.info.total_bytes = end;
            state.info.chunks_received = state.info.chunks_received.saturating_add(1);
            let stored = StoredByteChunk {
                channel,
                byte_offset: offset,
                host_capture_ns,
                clock_epoch,
                time_quality: state.info.time_quality,
                read_boundary,
                bytes: bytes.clone(),
            };
            if state.chunks.len() == MAX_BYTE_CHUNKS_PER_CHANNEL {
                state.chunks.pop_front();
                state.info.dropped_chunks = state.info.dropped_chunks.saturating_add(1);
            }
            state.chunks.push_back(stored);
            (
                offset,
                state.info.role,
                state.info.name.clone(),
                state.info.time_quality,
            )
        };

        let run_persisted =
            if role == SourceRole::Source && !bytes.is_empty() && runs.active_has_live_ingest() {
                let desc = RttChannelDesc {
                    channel,
                    name,
                    time_quality,
                };
                let chunk = RawRttChunk {
                    channel,
                    byte_offset,
                    host_capture_ns,
                    raw_tick: None,
                    clock_epoch,
                    time_quality,
                    read_boundary,
                    bytes,
                };
                runs.append_live_external_rtt(&desc, chunk)
            } else {
                false
            };

        Ok(PushBytesResult {
            channel,
            byte_offset,
            bytes_accepted: len,
            run_persisted,
        })
    }

    /// Read the suffix starting at the cursor, preserving gaps between chunks.
    pub fn read_bytes_since(
        &self,
        channel: u32,
        since_offset: u64,
        limit: usize,
    ) -> Result<(Vec<StoredByteChunk>, u64), String> {
        let guard = self.byte_channels.lock().unwrap_or_else(|e| e.into_inner());
        let state = guard
            .get(&channel)
            .ok_or_else(|| format!("unknown external byte channel {channel}"))?;
        Ok(read_byte_chunks_since(&state.chunks, since_offset, limit))
    }

    pub fn byte_channel_generation(&self, channel: u32) -> Option<u64> {
        self.byte_channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&channel)
            .map(|s| s.generation)
    }

    pub fn byte_channel_tail(&self, channel: u32) -> Option<u64> {
        self.byte_channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&channel)
            .map(|s| s.info.total_bytes)
    }

    pub fn unregister_byte_channel(&self, channel: u32) -> bool {
        self.unregister_owned_channel(channel, None)
            .unwrap_or(false)
    }

    pub(crate) fn unregister_owned_channel(
        &self,
        channel: u32,
        grant: Option<&PluginTokenGrant>,
    ) -> Result<bool, String> {
        let removed = {
            let mut channels = self.byte_channels.lock().unwrap_or_else(|e| e.into_inner());
            if let (Some(grant), Some(state)) = (grant, channels.get(&channel)) {
                grant.check_owner(state.info.owner_id.as_deref(), state.info.role)?;
            }
            channels.remove(&channel)
        };
        Ok(removed.is_some())
    }

    pub fn list_byte_channels(&self) -> Vec<ExternalByteChannelInfo> {
        self.byte_channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|s| s.info.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_cursor_slices_partial_chunks_and_preserves_gaps() {
        let ext = ExternalSourceRegistry::new();
        let runs = RunService::new();
        ext.register_byte_channel(RegisterByteChannelSpec {
            channel: Some(20),
            name: "bus".into(),
            role: SourceRole::Source,
            source_group: None,
            owner_id: None,
            time_quality: TimeQuality::HostCaptureOnly,
        })
        .unwrap();
        for offset in [10, 20] {
            ext.push_bytes(
                &runs,
                20,
                vec![1, 2, 3],
                Some(42),
                0,
                Some(offset),
                7,
                true,
                None,
            )
            .unwrap();
        }
        let (parts, next) = ext.read_bytes_since(20, 11, 1).unwrap();
        assert_eq!(
            (parts[0].byte_offset, next, parts[0].clock_epoch),
            (11, 13, 7)
        );
        assert_eq!(parts[0].bytes, [2, 3]);
        assert!(
            !parts[0].read_boundary,
            "mid-chunk slice must clear read_boundary"
        );
        let (rest, end) = ext.read_bytes_since(20, next, 2).unwrap();
        assert_eq!((rest[0].byte_offset, end), (20, 23));
        assert!(rest[0].read_boundary);
        assert!(ext.read_bytes_since(20, end, 2).unwrap().0.is_empty());

        let gen1 = ext.byte_channel_generation(20).unwrap();
        assert!(ext.unregister_byte_channel(20));
        assert!(ext.byte_channel_generation(20).is_none());
        ext.register_byte_channel(RegisterByteChannelSpec {
            channel: Some(20),
            name: "bus".into(),
            role: SourceRole::Source,
            source_group: None,
            owner_id: None,
            time_quality: TimeQuality::HostCaptureOnly,
        })
        .unwrap();
        assert_ne!(ext.byte_channel_generation(20).unwrap(), gen1);
    }
}
