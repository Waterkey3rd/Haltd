use haltd_protocol::wire::{
    KIND_QUERY, KIND_QUERY_RAW, KIND_QUERY_UNCHANGED, WIRE_VERSION as VERSION,
};
use serde_json::Value;
use tsdb::{RawWindow, TimelineView};

use super::{i64_param, invalid, series_ids, u32_param, App, Reply, RpcResult};

const MAX_COLUMNS: usize = 8192;
const MAX_RAW_POINTS: usize = 24_000;

fn revision_tag(view: &dyn TimelineView) -> u32 {
    let rev = view.revision() as u32;
    if rev == 0 {
        1
    } else {
        rev
    }
}

fn encode_unchanged_frame(view: &dyn TimelineView, request: u32) -> Vec<u8> {
    let mut frame = Vec::with_capacity(16);
    frame.extend_from_slice(&[KIND_QUERY_UNCHANGED, VERSION, 0, 0]);
    frame.extend_from_slice(&request.to_le_bytes());
    frame.extend_from_slice(&revision_tag(view).to_le_bytes());
    frame.extend_from_slice(&0u32.to_le_bytes());
    frame
}

fn encode_raw_query_frame(
    view: &dyn TimelineView,
    origin_ns: i64,
    request: u32,
    ids: &[u32],
    t0: i64,
    t1: i64,
    max_raw_points: usize,
) -> Option<Vec<u8>> {
    let cap = max_raw_points.min(MAX_RAW_POINTS);
    if cap == 0 {
        return None;
    }
    let (start, end) = (t0 + origin_ns, t1 + origin_ns);
    let mut windows: Vec<Option<RawWindow>> = Vec::with_capacity(ids.len());
    for &id in ids {
        match view.get_series(id) {
            Some(series) => {
                let win = series.raw_window(start, end, cap)?;
                windows.push(Some(win));
            }
            None => windows.push(None),
        }
    }
    let shared_t: Option<&[i64]> = windows
        .iter()
        .flatten()
        .find(|w| !w.t.is_empty())
        .map(|w| w.t.as_slice());
    if let Some(ref_t) = shared_t {
        for win in windows.iter().flatten() {
            if !win.t.is_empty() && win.t.as_slice() != ref_t {
                return None;
            }
        }
    }
    let n = shared_t.map_or(0, |t| t.len());
    let non_empty_count = windows
        .iter()
        .filter(|w| w.as_ref().is_some_and(|raw| !raw.v.is_empty()))
        .count();
    let mut frame = Vec::with_capacity(32 + n * 8 + ids.len() * 8 + non_empty_count * n * 8);
    frame.extend_from_slice(&[KIND_QUERY_RAW, VERSION]);
    frame.extend_from_slice(&(ids.len() as u16).to_le_bytes());
    frame.extend_from_slice(&request.to_le_bytes());
    frame.extend_from_slice(&(n as u32).to_le_bytes());
    frame.extend_from_slice(&revision_tag(view).to_le_bytes());
    frame.extend_from_slice(&t0.to_le_bytes());
    frame.extend_from_slice(&t1.to_le_bytes());
    if let Some(ts) = shared_t {
        for &t in ts {
            let sec = (t - origin_ns) as f64 / 1e9;
            frame.extend_from_slice(&sec.to_le_bytes());
        }
    }
    for (&id, win_opt) in ids.iter().zip(&windows) {
        let vals = win_opt.as_ref().map(|w| w.v.as_slice()).unwrap_or(&[]);
        let has_data = u32::from(!vals.is_empty());
        frame.extend_from_slice(&id.to_le_bytes());
        frame.extend_from_slice(&has_data.to_le_bytes());
        for &v in vals {
            frame.extend_from_slice(&v.to_le_bytes());
        }
    }
    Some(frame)
}

fn encode_query_frame(
    view: &dyn TimelineView,
    origin_ns: i64,
    request: u32,
    ids: &[u32],
    t0: i64,
    t1: i64,
    width: usize,
) -> Vec<u8> {
    let (start, end) = (t0 + origin_ns, t1 + origin_ns);
    let (mut min, mut max) = (vec![0.0f64; width], vec![0.0f64; width]);
    let mut frame = Vec::with_capacity(32 + ids.len() * (8 + width * 16));
    frame.extend_from_slice(&[KIND_QUERY, VERSION]);
    frame.extend_from_slice(&(ids.len() as u16).to_le_bytes());
    frame.extend_from_slice(&request.to_le_bytes());
    frame.extend_from_slice(&(width as u32).to_le_bytes());
    frame.extend_from_slice(&revision_tag(view).to_le_bytes());
    frame.extend_from_slice(&t0.to_le_bytes());
    frame.extend_from_slice(&t1.to_le_bytes());
    for &id in ids {
        match view.get_series(id) {
            Some(series) => series.columns(start, end, &mut min, &mut max),
            None => {
                min.fill(f64::NAN);
                max.fill(f64::NAN);
            }
        }
        frame.extend_from_slice(&id.to_le_bytes());
        frame.extend_from_slice(&0u32.to_le_bytes());
        for value in &min {
            frame.extend_from_slice(&value.to_le_bytes());
        }
        for value in &max {
            frame.extend_from_slice(&value.to_le_bytes());
        }
    }
    frame
}

impl App {
    pub(super) fn query(&self, params: &Value, id: &Value) -> RpcResult {
        let request =
            id.as_u64()
                .ok_or_else(|| invalid("timeline.query needs a numeric id"))? as u32;
        let ids = series_ids(params)?;
        let t0 = i64_param(params, "t0")?;
        let t1 = i64_param(params, "t1")?;
        let width = u32_param(params, "widthPx")? as usize;
        if t1 <= t0 || width == 0 || width > MAX_COLUMNS {
            return Err(invalid("need t1 > t0 and a sensible widthPx"));
        }
        let (view, origin_ns) = self.resolve_timeline_view(params)?;
        if let Some(prev_rev) = params["ifChangedSince"].as_u64() {
            if (prev_rev as u32) == revision_tag(view.as_ref()) {
                return Ok(Reply::Binary(encode_unchanged_frame(
                    view.as_ref(),
                    request,
                )));
            }
        }
        let max_raw = params["maxRawPoints"].as_u64().unwrap_or(0) as usize;
        if max_raw > 0 {
            if let Some(frame) =
                encode_raw_query_frame(view.as_ref(), origin_ns, request, &ids, t0, t1, max_raw)
            {
                return Ok(Reply::Binary(frame));
            }
        }
        Ok(Reply::Binary(encode_query_frame(
            view.as_ref(),
            origin_ns,
            request,
            &ids,
            t0,
            t1,
            width,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tsdb::Tsdb;

    #[test]
    fn query_frame_matches_preallocated_capacity_and_wire_layout() {
        let db = Tsdb::default();
        let s1 = db.create_series("a".to_owned(), None, None);
        let s2 = db.create_series("b".to_owned(), None, None);
        let origin = 1_000_000;
        s1.push(origin + 100, 1.25);
        s2.push(origin + 200, -2.5);

        let width = 16;
        let ids = [s1.id(), s2.id(), 999];
        let frame = encode_query_frame(&db, origin, 42, &ids, 0, 1000, width);
        let expected_len = 32 + ids.len() * (8 + width * 16);
        assert_eq!(frame.len(), expected_len);
        assert_eq!(frame.capacity(), expected_len);
        assert_eq!(frame[0], KIND_QUERY);
        assert_eq!(frame[1], VERSION);
        assert_eq!(u16::from_le_bytes(frame[2..4].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(frame[4..8].try_into().unwrap()), 42);
        assert_eq!(u32::from_le_bytes(frame[8..12].try_into().unwrap()), 16);
        assert_eq!(i64::from_le_bytes(frame[16..24].try_into().unwrap()), 0);
        assert_eq!(i64::from_le_bytes(frame[24..32].try_into().unwrap()), 1000);
        assert_ne!(u32::from_le_bytes(frame[12..16].try_into().unwrap()), 0);
    }

    #[test]
    fn raw_and_unchanged_query_frames_encode_aligned_wire_layouts() {
        let db = Tsdb::default();
        let s1 = db.create_series("x".to_owned(), None, None);
        let s2 = db.create_series("y".to_owned(), None, None);
        let origin = 1_000_000_000;
        for i in 0..4 {
            let t = origin + i * 1_000_000;
            s1.push(t, i as f64);
            s2.push(t, (i as f64) * 10.0);
        }

        let ids = [s1.id(), s2.id(), 999];
        let raw =
            encode_raw_query_frame(&db, origin, 7, &ids, 0, 5_000_000, 64).expect("raw query fits");
        assert_eq!(raw[0], KIND_QUERY_RAW);
        assert_eq!(raw[1], VERSION);
        assert_eq!(u16::from_le_bytes(raw[2..4].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(raw[4..8].try_into().unwrap()), 7);
        let n = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as usize;
        assert_eq!(n, 4);
        assert_eq!(
            u32::from_le_bytes(raw[12..16].try_into().unwrap()),
            revision_tag(&db)
        );
        let expected_len = 32 + n * 8 + ids.len() * 8 + 2 * n * 8;
        assert_eq!(raw.len(), expected_len);

        // Falls back to None when series timestamps differ.
        let s3 = db.create_series("z".to_owned(), None, None);
        s3.push(origin + 123_456, 42.0);
        assert!(
            encode_raw_query_frame(&db, origin, 8, &[s1.id(), s3.id()], 0, 5_000_000, 64).is_none()
        );

        let unchanged = encode_unchanged_frame(&db, 9);
        assert_eq!(unchanged.len(), 16);
        assert_eq!(unchanged[0], KIND_QUERY_UNCHANGED);
        assert_eq!(u32::from_le_bytes(unchanged[4..8].try_into().unwrap()), 9);
        assert_eq!(
            u32::from_le_bytes(unchanged[8..12].try_into().unwrap()),
            revision_tag(&db)
        );
    }

    #[test]
    fn raw_query_supports_up_to_24000_points() {
        let db = Tsdb::default();
        let s1 = db.create_series("a".to_owned(), None, None);
        let s2 = db.create_series("b".to_owned(), None, None);
        let origin = 1_000_000_000;
        let samples1: Vec<(i64, f64)> = (0..5_000)
            .map(|i| (origin + i * 1_000_000, i as f64))
            .collect();
        let samples2: Vec<(i64, f64)> = (0..5_000)
            .map(|i| (origin + i * 1_000_000, (i as f64) * 2.0))
            .collect();
        s1.push_all(samples1);
        s2.push_all(samples2);

        let raw = encode_raw_query_frame(
            &db,
            origin,
            11,
            &[s1.id(), s2.id()],
            0,
            5_000_000_000,
            MAX_RAW_POINTS,
        )
        .expect("5000 points fit under MAX_RAW_POINTS");
        assert_eq!(raw[0], KIND_QUERY_RAW);
        assert_eq!(u32::from_le_bytes(raw[8..12].try_into().unwrap()), 5_000);
    }
}
