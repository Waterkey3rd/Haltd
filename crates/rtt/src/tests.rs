use super::*;

#[test]
fn active_up_channels_match_client_fixture() {
    #[derive(serde::Deserialize)]
    // ChannelStatus borrows direction and decoder from the embedded JSON.
    #[serde(rename_all = "camelCase", bound(deserialize = "'de: 'static"))]
    struct Fixture {
        channels: Vec<ChannelStatus>,
        active_indices: Vec<u32>,
    }
    let fixture: Fixture =
        serde_json::from_str(include_str!("../tests/fixtures/channels.json")).unwrap();
    assert!(channels_ready(&fixture.channels));
    let active: Vec<_> = fixture
        .channels
        .iter()
        .filter(|c| c.is_active_up())
        .map(|c| c.index)
        .collect();
    assert_eq!(active, fixture.active_indices);
}

#[test]
fn readiness_checks_every_descriptor_even_after_a_valid_up_channel() {
    let mut channels = [
        ChannelStatus {
            direction: "up",
            ..Default::default()
        },
        ChannelStatus {
            direction: "down",
            size: 1,
            ..Default::default()
        },
    ];
    assert!(!channels_ready(&[]));
    assert!(!channels_ready(&channels));
    channels[0].size = MAX_CHANNEL_SIZE;
    assert!(channels_ready(&channels));
    channels[1].size = MAX_CHANNEL_SIZE + 1;
    assert!(!channels_ready(&channels));
}

#[test]
fn terminal_history_is_bounded_and_cursor_based() {
    let mut terminal = Terminal::default();
    terminal.push(&vec![1u8; TERMINAL_HISTORY]);
    terminal.push(&[2, 3]);
    assert_eq!(terminal.bytes.len(), TERMINAL_HISTORY);
    let (all, next) = terminal.read_since(0);
    assert_eq!(all.len(), TERMINAL_HISTORY);
    assert_eq!(next, TERMINAL_HISTORY as u64 + 2);
    terminal.push(&[4]);
    assert_eq!(terminal.read_since(next).0, [4]);
}

#[test]
fn channel_sink_respects_auto_plot_and_default_group() {
    let tsdb = Arc::new(Tsdb::default());
    let rtt = Rtt::new(tsdb.clone());
    {
        let mut sink = ChannelSink {
            shared: &rtt.shared,
            tsdb: &rtt.tsdb,
            channel: 1,
            auto_plot: false,
            default_group: Some("rtt:log"),
        };
        sink.sample("log.temp", None, true, 100, 42.5);
    }
    let signals = rtt.signals();
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].name, "log.temp");
    assert_eq!(signals[0].value, Some(42.5));
    assert_eq!(signals[0].series_id, None);
    assert!(tsdb.list().is_empty());

    let id = rtt.plot_signal("log.temp", None).unwrap();
    assert_eq!(
        tsdb.get(id).unwrap().meta().group.as_deref(),
        Some("rtt:log")
    );

    {
        let mut sink = ChannelSink {
            shared: &rtt.shared,
            tsdb: &rtt.tsdb,
            channel: 2,
            auto_plot: true,
            default_group: Some("rtt:Frame"),
        };
        sink.sample("Frame.x", None, true, 200, 1.25);
    }
    let plotted = rtt.plotted();
    assert_eq!(plotted.len(), 2);
    let frame_id = rtt
        .signals()
        .into_iter()
        .find(|s| s.name == "Frame.x")
        .unwrap()
        .series_id
        .unwrap();
    assert_eq!(
        tsdb.get(frame_id).unwrap().meta().group.as_deref(),
        Some("rtt:Frame")
    );
    assert_eq!(tsdb.get(frame_id).unwrap().latest(), Some((200, 1.25)));
}

#[test]
fn bounded_decode_queue_drops_without_blocking_when_consumer_stalls() {
    let (tx, rx) = mpsc::sync_channel(4);
    let dropped: Mutex<BTreeMap<u32, u64>> = Mutex::default();
    let mut accepted = 0u64;
    let tap = RawTapRing::default();
    for i in 0..10u64 {
        let ok = try_enqueue_chunk(
            &tx,
            tap.capture(0, i as i64 * 1000, vec![i as u8; 16]),
            &dropped,
        );
        if ok {
            accepted += 1;
        }
    }
    assert_eq!(accepted, 4);
    assert_eq!(dropped.lock().unwrap().get(&0), Some(&6));
    assert_eq!(rx.try_iter().count(), 4);
}

#[test]
fn stalled_decoder_does_not_drop_captured_bytes() {
    let (tx, rx) = mpsc::sync_channel(1);
    let drops = Mutex::default();
    let tap = RawTapRing::default();
    let send = |data: &[u8]| {
        let chunk = tap.capture(0, 0, data.to_vec());
        try_enqueue_chunk(&tx, chunk, &drops)
    };
    assert!(send(b"abc"));
    assert!(!send(b"12345"));
    assert_eq!(tap.tail(), 8);
    assert_eq!(rx.recv().unwrap().byte_offset, 0);
    assert!(send(b"xy"));
    assert_eq!(rx.recv().unwrap().byte_offset, 8);
    let (raw, end) = tap.read_since(0, 8);
    assert_eq!(end, 10);
    assert_eq!(
        raw.into_iter().flat_map(|c| c.bytes).collect::<Vec<_>>(),
        b"abc12345xy"
    );
    assert!(!tap.read_since(4, 1).0[0].read_boundary);
}
