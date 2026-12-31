//! One FIFO per producer generation. Only the ingest worker touches RunEngine.
use crossbeam_queue::ArrayQueue;
use haltd_run::{
    Batch, ByteOrigin, ByteStreamSpan, RawRttChunk, RttChannelDesc, RunEngine, RunResult,
    SamplePoint, SourceDesc, SourceId, TimeQuality,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    Arc, Mutex,
};

const MAX_FEEDS: usize = 512;
const MAX_BLOCKS: usize = 256;
const STREAM_BYTES: usize = 4 << 20;
const RUN_BYTES: usize = 32 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RecordingStatus {
    Inactive,
    Queued,
    Dropped,
}

enum Block {
    Bytes(Arc<RawRttChunk>),
    Samples(Vec<SamplePoint>),
}
impl Block {
    fn size(&self) -> usize {
        match self {
            Self::Bytes(c) => c.bytes.len(),
            Self::Samples(s) => std::mem::size_of_val(s.as_slice()),
        }
    }
}
enum Descriptor {
    Bytes(RttChannelDesc),
    Samples(SourceDesc),
}
struct Feed {
    desc: Descriptor,
    start: AtomicU64,
    end: AtomicU64,
    queue: ArrayQueue<Block>,
    bytes: AtomicUsize,
    total: Arc<AtomicUsize>,
}
impl Feed {
    fn publish(&self, block: Block) -> RecordingStatus {
        let (start, end) = match &block {
            Block::Bytes(c) => (c.byte_offset, c.byte_offset + c.bytes.len() as u64),
            Block::Samples(s) => (
                s[0].source_seq,
                s.last().expect("nonempty batch").source_seq + 1,
            ),
        };
        // Single producer. Advance even when the very first or last block is lost.
        self.start.fetch_min(start, Relaxed);
        self.end.store(end, Relaxed);
        let n = block.size();
        if self.bytes.fetch_add(n, Relaxed) + n <= STREAM_BYTES {
            if self.total.fetch_add(n, Relaxed) + n <= RUN_BYTES && self.queue.push(block).is_ok() {
                return RecordingStatus::Queued;
            }
            self.total.fetch_sub(n, Relaxed);
        }
        self.bytes.fetch_sub(n, Relaxed);
        RecordingStatus::Dropped
    }
}

#[derive(Default)]
struct Registry {
    feeds: Vec<Arc<Feed>>,
    exhausted: bool,
    channels: BTreeSet<u32>,
    external: BTreeMap<(u32, u64), usize>,
    samples: BTreeMap<u32, usize>,
}
#[derive(Default)]
pub(super) struct Recording {
    registry: Mutex<Registry>,
    total: Arc<AtomicUsize>,
}

impl Recording {
    fn add(&self, r: &mut Registry, mut desc: Descriptor, start: u64) -> Option<Arc<Feed>> {
        if r.feeds.len() >= MAX_FEEDS {
            r.exhausted = true;
            return None;
        }
        if let Descriptor::Bytes(d) = &mut desc {
            if r.channels.contains(&d.channel) {
                d.channel = (0..=u32::MAX).rev().find(|id| !r.channels.contains(id))?;
            }
            r.channels.insert(d.channel);
        }
        let feed = Arc::new(Feed {
            desc,
            start: AtomicU64::new(start),
            end: AtomicU64::default(),
            queue: ArrayQueue::new(MAX_BLOCKS),
            bytes: AtomicUsize::default(),
            total: self.total.clone(),
        });
        r.feeds.push(feed.clone());
        Some(feed)
    }

    pub(super) fn rtt(&self, id: u32, name: &str) -> rtt::raw_tap::RecordSink {
        let mut r = self.registry.lock().expect("recording registry");
        let generation = r.feeds.len() as u64 + 1;
        let feed = self.add(
            &mut r,
            Descriptor::Bytes(RttChannelDesc {
                channel: id,
                name: name.into(),
                time_quality: TimeQuality::HostCaptureOnly,
                stream: Some(ByteStreamSpan {
                    origin: ByteOrigin::Rtt,
                    physical_channel: id,
                    generation,
                    start: 0,
                    end: None,
                }),
            }),
            u64::MAX,
        );
        Arc::new(move |chunk| {
            if let Some(f) = &feed {
                f.publish(Block::Bytes(chunk));
            }
        })
    }

    pub(super) fn bytes(
        &self,
        name: &str,
        generation: u64,
        start: u64,
        c: Arc<RawRttChunk>,
    ) -> RecordingStatus {
        let mut r = self.registry.lock().expect("recording registry");
        let key = (c.channel, generation);
        let f = if let Some(&i) = r.external.get(&key) {
            r.feeds[i].clone()
        } else {
            let i = r.feeds.len();
            let Some(f) = self.add(
                &mut r,
                Descriptor::Bytes(RttChannelDesc {
                    channel: c.channel,
                    name: name.into(),
                    time_quality: c.time_quality,
                    stream: Some(ByteStreamSpan {
                        origin: ByteOrigin::External,
                        physical_channel: c.channel,
                        generation,
                        start,
                        end: None,
                    }),
                }),
                start,
            ) else {
                return RecordingStatus::Dropped;
            };
            r.external.insert(key, i);
            f
        };
        f.publish(Block::Bytes(c))
    }

    pub(super) fn samples(
        &self,
        id: u32,
        desc: impl FnOnce() -> SourceDesc,
        start: u64,
        s: Vec<SamplePoint>,
    ) -> RecordingStatus {
        let mut r = self.registry.lock().expect("recording registry");
        let f = if let Some(&i) = r.samples.get(&id) {
            r.feeds[i].clone()
        } else {
            let i = r.feeds.len();
            let Some(f) = self.add(&mut r, Descriptor::Samples(desc()), start) else {
                return RecordingStatus::Dropped;
            };
            r.samples.insert(id, i);
            f
        };
        f.publish(Block::Samples(s))
    }

    pub(super) fn drain(
        &self,
        engine: &RunEngine,
        cursors: &mut Vec<Cursor>,
        closing: bool,
    ) -> RunResult<bool> {
        {
            let r = self.registry.lock().expect("recording registry");
            let new = &r.feeds[cursors.len()..];
            cursors.extend(new.iter().map(|feed| Cursor {
                feed: feed.clone(),
                source: None,
                next: None,
            }));
        }
        let mut moved = false;
        for cursor in cursors.iter_mut() {
            let f = cursor.feed.clone();
            for _ in 0..64 {
                let Some(block) = f.queue.pop() else { break };
                let n = block.size();
                f.bytes.fetch_sub(n, Relaxed);
                f.total.fetch_sub(n, Relaxed);
                moved = true;
                cursor.register(engine)?;
                match (&f.desc, block) {
                    (Descriptor::Bytes(d), Block::Bytes(c)) => {
                        let mut c = Arc::unwrap_or_clone(c);
                        c.channel = d.channel;
                        engine.append_rtt_chunk(c)?;
                    }
                    (Descriptor::Samples(d), Block::Samples(samples)) => {
                        let id = cursor.source.expect("registered");
                        if cursor.next == Some(f.start.load(Relaxed))
                            && samples[0].source_seq > f.start.load(Relaxed)
                        {
                            engine.record_gap(
                                Some(id),
                                Some(samples[0].source_seq - f.start.load(Relaxed)),
                                "leading source_seq jump",
                            )?;
                        }
                        cursor.next = Some(samples.last().expect("nonempty").source_seq + 1);
                        engine.append_batch(Batch {
                            source_id: id,
                            schema_rev: d.schema_rev,
                            samples,
                        })?;
                    }
                    _ => unreachable!("producer type is fixed"),
                }
            }
        }
        if closing && !moved {
            if self.registry.lock().expect("recording registry").exhausted {
                engine.record_gap(None, None, "recording stream limit reached")?;
            }
            for cursor in cursors.iter_mut() {
                if cursor.feed.end.load(Relaxed) == 0 {
                    continue;
                }
                cursor.register(engine)?;
                let end = cursor.feed.end.load(Relaxed);
                match &cursor.feed.desc {
                    Descriptor::Bytes(d) => engine.close_byte_stream(d.channel, end)?,
                    Descriptor::Samples(_) => {
                        let next = cursor.next.expect("registered");
                        if end > next {
                            engine.record_gap(
                                cursor.source,
                                Some(end - next),
                                "recording queue overflow at stop",
                            )?;
                        }
                    }
                }
            }
        }
        Ok(moved)
    }
}

pub(super) struct Cursor {
    feed: Arc<Feed>,
    source: Option<SourceId>,
    next: Option<u64>,
}
impl Cursor {
    fn register(&mut self, engine: &RunEngine) -> RunResult<()> {
        if self.next.is_some() {
            return Ok(());
        }
        let start = self.feed.start.load(Relaxed);
        match &self.feed.desc {
            Descriptor::Bytes(desc) => {
                let mut d = desc.clone();
                d.stream.as_mut().expect("byte stream").start = start;
                engine.register_byte_stream(d, Some(start))?;
            }
            Descriptor::Samples(desc) => {
                self.source = Some(super::runs::ensure_run_source(engine, desc)?)
            }
        }
        self.next = Some(start);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use haltd_run::{LossCount, OpenedRun, RunConfig, MANIFEST_FILE};

    fn block(offset: u64, n: usize) -> Arc<RawRttChunk> {
        Arc::new(RawRttChunk {
            channel: 20,
            byte_offset: offset,
            bytes: vec![42; n],
            host_capture_ns: offset as i64,
            raw_tick: None,
            clock_epoch: 0,
            time_quality: TimeQuality::HostCaptureOnly,
            read_boundary: true,
        })
    }

    #[test]
    fn collisions_and_queue_loss_survive_recovery() {
        let dir = std::env::temp_dir().join(format!(
            "haltd-feed-{}",
            haltd_contracts::RunId::generate().unwrap()
        ));
        let engine = RunEngine::create(RunConfig::new(&dir), None).unwrap();
        let recording = Recording::default();
        let sink = recording.rtt(20, "probe");
        sink(block(100, 3));
        let send =
            |generation, start, n| recording.bytes("uart", generation, start, block(start, n));
        assert_eq!(send(1, 0, 3), RecordingStatus::Queued);
        assert_eq!(send(2, 0, 3), RecordingStatus::Queued);
        // Simulate a saturated shared budget for only the second block.
        recording.total.fetch_add(RUN_BYTES, Relaxed);
        sink(block(103, 5));
        assert_eq!(send(1, 3, 5), RecordingStatus::Dropped);
        assert_eq!(send(2, 3, 5), RecordingStatus::Dropped);
        recording.total.fetch_sub(RUN_BYTES, Relaxed);
        sink(block(108, 2));
        assert_eq!(send(1, 8, 2), RecordingStatus::Queued);
        let mut cursors = Vec::new();
        while recording.drain(&engine, &mut cursors, true).unwrap() {}
        assert_eq!(recording.total.load(Relaxed), 0);
        let sealed = engine.seal().unwrap();
        assert_eq!(sealed.rtt_channels.len(), 3);
        for c in &sealed.rtt_channels {
            let span = c.stream.unwrap();
            assert_eq!(span.physical_channel, 20);
            assert_eq!(c.byte_gaps, LossCount::Exact { count: 5 });
            assert_eq!(span.end.unwrap() - span.start, c.bytes_persisted + 5);
            if span.origin == ByteOrigin::Rtt {
                assert_eq!((span.start, span.end), (100, Some(110)));
            } else {
                assert_eq!(span.end, Some(if span.generation == 1 { 10 } else { 8 }));
            }
        }
        std::fs::remove_file(dir.join(MANIFEST_FILE)).unwrap();
        assert_eq!(
            OpenedRun::open(&dir).unwrap().summary().rtt_channels,
            sealed.rtt_channels
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
