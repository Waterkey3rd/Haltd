//! Tolerant `.hlrec` v2 scanner that rebuilds a missing or corrupt `.hlidx`.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use crate::codec::{
    decode_samples_v2, HLREC_MAGIC_V2, TAG_CHECKPOINT, TAG_EVENT, TAG_SAMPLES, TAG_SERIES,
    TAG_SESSION_META,
};
use crate::record::{Checkpoint, RecoveryInfo, SessionMeta};
use crate::{Event, SeriesMeta};

use super::{IndexDirectory, LiveIndexWriter};

/// Rebuild a sealed `.hlidx` by scanning an `HLREC\x002\n` file tolerantly.
pub fn rebuild_index_from_hlrec(
    hlrec_path: &Path,
    hlidx_path: &Path,
) -> io::Result<(IndexDirectory, RecoveryInfo)> {
    let file = File::open(hlrec_path)?;
    let file_len = file.metadata()?.len();
    let mut input = BufReader::new(file);
    let mut magic = [0u8; 8];
    input.read_exact(&mut magic)?;
    if &magic != HLREC_MAGIC_V2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not an HLREC v2 recording (legacy v1 recordings are no longer supported)",
        ));
    }

    let mut writer = LiveIndexWriter::create(hlidx_path.to_path_buf(), None)?;
    let mut checkpoint: Option<Checkpoint> = None;
    let mut offset = HLREC_MAGIC_V2.len() as u64;
    let mut recovery = RecoveryInfo::default();

    loop {
        let mut hdr = [0u8; 5];
        let mut filled = 0;
        while filled < 5 {
            match input.read(&mut hdr[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        if filled == 0 {
            break;
        }
        if filled < 5 {
            recovery.recovered = true;
            recovery.dropped_tail_bytes = file_len.saturating_sub(offset);
            break;
        }
        let tag = hdr[0];
        let length = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
        if u64::from(length as u32) > file_len.saturating_sub(offset + 5) {
            recovery.recovered = true;
            recovery.dropped_tail_bytes = file_len.saturating_sub(offset);
            break;
        }
        let mut payload = vec![0u8; length];
        if input.read_exact(&mut payload).is_err() {
            recovery.recovered = true;
            recovery.dropped_tail_bytes = file_len.saturating_sub(offset);
            break;
        }
        let frame_total = 5u32.saturating_add(length as u32);
        match tag {
            TAG_SERIES => match serde_json::from_slice::<SeriesMeta>(&payload) {
                Ok(meta) => writer.register_series(meta),
                Err(_) => {
                    recovery.recovered = true;
                    recovery.dropped_tail_bytes = file_len.saturating_sub(offset);
                    break;
                }
            },
            TAG_SAMPLES => match decode_samples_v2(&payload) {
                Ok((id, times, values)) => {
                    writer.push_frame(id, offset, frame_total, &times, &values)?;
                }
                Err(_) => {
                    recovery.recovered = true;
                    recovery.dropped_tail_bytes = file_len.saturating_sub(offset);
                    break;
                }
            },
            TAG_EVENT => match serde_json::from_slice::<Event>(&payload) {
                Ok(ev) => writer.push_event(ev),
                Err(_) => {
                    recovery.recovered = true;
                    recovery.dropped_tail_bytes = file_len.saturating_sub(offset);
                    break;
                }
            },
            TAG_SESSION_META => match serde_json::from_slice::<SessionMeta>(&payload) {
                Ok(meta) => writer.session_meta = Some(meta),
                Err(_) => {
                    recovery.recovered = true;
                    recovery.dropped_tail_bytes = file_len.saturating_sub(offset);
                    break;
                }
            },
            TAG_CHECKPOINT => match serde_json::from_slice::<Checkpoint>(&payload) {
                Ok(cp) => checkpoint = Some(cp),
                Err(_) => {
                    recovery.recovered = true;
                    recovery.dropped_tail_bytes = file_len.saturating_sub(offset);
                    break;
                }
            },
            _ => {
                recovery.recovered = true;
                recovery.dropped_tail_bytes = file_len.saturating_sub(offset);
                break;
            }
        }
        offset += u64::from(frame_total);
    }

    let dir = writer.seal(offset, checkpoint)?;
    Ok((dir, recovery))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::encode_samples_v2;
    use crate::index::{read_index_directory, DEFAULT_L0_SPAN};
    use crate::segment::write_frame;
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("haltd-idx-{}-{name}", std::process::id()))
    }

    #[test]
    fn live_index_seal_and_rebuild_produce_identical_pyramids() {
        let hlrec = temp_path("seg.hlrec");
        let idx_live = temp_path("live.hlidx");
        let idx_rebuilt = temp_path("rebuilt.hlidx");
        let _ = fs::remove_file(&hlrec);
        let _ = fs::remove_file(&idx_live);
        let _ = fs::remove_file(&idx_rebuilt);

        let meta = SeriesMeta {
            id: 1,
            name: "iq".to_owned(),
            group: None,
            color: None,
        };
        let mut live = LiveIndexWriter::create(idx_live.clone(), None).unwrap();
        live.register_series(meta.clone());

        let mut f = File::create(&hlrec).unwrap();
        f.write_all(HLREC_MAGIC_V2).unwrap();
        let meta_bytes = serde_json::to_vec(&meta).unwrap();
        write_frame(&mut f, TAG_SERIES, &meta_bytes).unwrap();
        let mut offset = (HLREC_MAGIC_V2.len() + 5 + meta_bytes.len()) as u64;

        for chunk_idx in 0..10u64 {
            let times: Vec<i64> = (0..2000)
                .map(|i| ((chunk_idx * 2000 + i) as i64) * 1_000_000)
                .collect();
            let values: Vec<f64> = (0..2000)
                .map(|i| ((chunk_idx * 2000 + i) as f64 * 0.01).sin() * 50.0)
                .collect();
            let payload = encode_samples_v2(1, &times, &values);
            write_frame(&mut f, TAG_SAMPLES, &payload).unwrap();
            let frame_bytes = (5 + payload.len()) as u32;
            live.push_frame(1, offset, frame_bytes, &times, &values)
                .unwrap();
            offset += u64::from(frame_bytes);
        }
        drop(f);

        let dir_live = live.seal(offset, None).unwrap();
        let dir_read = read_index_directory(&idx_live).unwrap();
        assert_eq!(dir_live, dir_read);
        assert_eq!(dir_live.series.len(), 1);
        let s = &dir_live.series[0];
        assert_eq!(s.total_samples, 20_000);
        assert_eq!(s.frames_count, 10);
        assert_eq!(s.l0_count, 20_000u64.div_ceil(u64::from(DEFAULT_L0_SPAN)));
        assert_eq!(s.levels.len(), 3);
        assert_eq!(s.levels[0].count, 20);
        assert_eq!(s.levels[1].count, 2);
        assert_eq!(s.levels[2].count, 1);

        let (dir_rebuilt, recov) = rebuild_index_from_hlrec(&hlrec, &idx_rebuilt).unwrap();
        assert!(!recov.recovered);
        assert_eq!(dir_rebuilt, dir_live);

        let _ = fs::remove_file(&hlrec);
        let _ = fs::remove_file(&idx_live);
        let _ = fs::remove_file(&idx_rebuilt);
    }
}
