use super::*;
use probe_api::ProbeExt;

#[test]
fn memory_round_trips_and_faults_outside_regions() {
    let mut mock = MockProbe::new();
    mock.add_region(0x2000_0000, vec![0; 16]);
    mock.write_u32(0x2000_0004, 0xDEAD_BEEF).unwrap();
    assert_eq!(mock.read_u32(0x2000_0004).unwrap(), 0xDEAD_BEEF);
    assert!(mock.read_u32(0x2000_0010).is_err());
    assert!(mock.read_u32(0x1FFF_FFFC).is_err());
}

#[test]
fn scripted_halt_fires_on_the_requested_poll() {
    let mut mock = MockProbe::new();
    mock.push_halt_after_polls(3);
    mock.resume().unwrap();
    assert!(!mock.is_halted().unwrap());
    assert!(!mock.is_halted().unwrap());
    assert!(mock.is_halted().unwrap());
}

#[test]
fn any_breakpoints_spill_to_flash_after_eight() {
    let mut mock = MockProbe::new();
    for i in 0..9 {
        mock.set_bp(0x0800_0000 + i * 4, BpKind::Any).unwrap();
    }
    let flash = mock
        .breakpoints()
        .iter()
        .filter(|(_, kind)| *kind == BpKind::Flash)
        .count();
    assert_eq!(flash, 1);
    assert!(mock.set_bp(0x0800_1000, BpKind::Hw).is_err());
}

#[test]
fn hss_concatenates_blocks_with_optional_timestamp() {
    let mut mock = MockProbe::new();
    mock.add_region(0x2000_0000, (0u8..16).collect());
    let blocks = [
        HssBlock {
            addr: 0x2000_0000,
            num_bytes: 2,
        },
        HssBlock {
            addr: 0x2000_0008,
            num_bytes: 2,
        },
    ];
    mock.hss_start(&blocks, 1000, HSS_FLAG_TIMESTAMP_US)
        .unwrap();
    mock.queue_hss_records(2);
    let mut buf = [0u8; 64];
    assert_eq!(mock.hss_read(&mut buf).unwrap(), 16);
    assert_eq!(&buf[..8], &[0, 0, 0, 0, 0, 1, 8, 9]);
    assert_eq!(&buf[8..12], &1000u32.to_le_bytes());
}

#[test]
fn hss_read_delivers_whole_records_only() {
    let mut mock = MockProbe::new();
    mock.add_region(0, vec![1; 16]);
    let block = HssBlock {
        addr: 0,
        num_bytes: 4,
    };
    mock.hss_start(&[block], 1000, 0).unwrap();
    mock.queue_hss_records(3);
    let mut small = [0u8; 17];
    assert_eq!(mock.hss_read(&mut small).unwrap(), 16);
    assert_eq!(mock.hss_read(&mut small).unwrap(), 8);
}

#[test]
fn hss_header_is_a_sequence_number_without_the_timestamp_flag() {
    let mut mock = MockProbe::new();
    mock.add_region(0, vec![9; 4]);
    let block = HssBlock {
        addr: 0,
        num_bytes: 4,
    };
    mock.hss_start(&[block], 1000, 0).unwrap();
    mock.queue_hss_records(2);
    let mut buf = [0u8; 16];
    assert_eq!(mock.hss_read(&mut buf).unwrap(), 16);
    assert_eq!(&buf[..4], &0u32.to_le_bytes());
    assert_eq!(&buf[8..12], &1u32.to_le_bytes());
}

#[test]
fn rtt_channels_queue_bytes_both_ways() {
    let mut mock = MockProbe::new();
    mock.push_rtt_up(0, b"hello");
    let mut buf = [0u8; 3];
    assert_eq!(mock.rtt_read(0, &mut buf).unwrap(), 3);
    assert_eq!(&buf, b"hel");
    mock.rtt_write(1, b"cmd").unwrap();
    assert_eq!(mock.rtt_down(1), b"cmd");
}

#[test]
fn hardware_sampler_delivers_frames_and_respects_capabilities() {
    let mut mock = MockProbe::new();
    mock.add_region(0x2000_0000, vec![0xAA, 0xBB, 0xCC, 0xDD]);
    let sampler = mock.hardware_sampler().expect("mock has hardware sampler");
    let caps = sampler.sample_caps().unwrap();
    assert_eq!(caps.kind, SampleSourceKind::JLinkHss);

    sampler
        .start_sampling(
            &[SampleBlock {
                addr: 0x2000_0000,
                num_bytes: 4,
            }],
            500,
        )
        .unwrap();
    mock.queue_hss_records(2);

    let mut scratch = Vec::new();
    let mut frames = Vec::new();
    let stats = mock
        .hardware_sampler()
        .unwrap()
        .poll_samples(&mut scratch, &mut |f| {
            frames.push((f.timestamp_ticks, f.payload.to_vec()));
        })
        .unwrap();
    assert_eq!(stats.records, 2);
    assert_eq!(
        frames,
        vec![
            (0, vec![0xAA, 0xBB, 0xCC, 0xDD]),
            (500, vec![0xAA, 0xBB, 0xCC, 0xDD]),
        ]
    );
    mock.hardware_sampler().unwrap().stop_sampling().unwrap();

    mock.set_capabilities(ProbeCapabilities::default());
    assert!(mock.hardware_sampler().is_none());
    assert!(mock.rtt().is_none());
}

#[test]
fn breakpoint_hook_and_flash_backend_toggle_cleanly() {
    let mut mock = MockProbe::new();
    assert!(mock.breakpoint_hook().is_some());
    assert!(mock.flash_backend().is_some());
    mock.set_use_breakpoint_hook(false);
    assert!(mock.breakpoint_hook().is_none());
    assert_eq!(
        serde_json::to_string(&ProbeKind::JLink).unwrap(),
        "\"jlink\""
    );
    assert_eq!(
        serde_json::to_string(&ProbeKind::XrDap).unwrap(),
        "\"xrdap\""
    );
}

#[test]
fn probe_timed_sampler_delivers_prequeued_frames_and_dropped_count() {
    let mut mock = MockProbe::new();
    mock.set_sample_source_kind(SampleSourceKind::ProbeTimed);
    assert!(mock.hss().is_none());

    mock.queue_timed_frame(1_000, vec![1, 2, 3, 4]);
    mock.queue_timed_frame(2_500, vec![5, 6, 7, 8]);
    mock.queue_timed_dropped(3);

    let sampler = mock.hardware_sampler().expect("probe-timed sampler");
    let caps = sampler.sample_caps().unwrap();
    assert_eq!(caps.kind, SampleSourceKind::ProbeTimed);
    assert!(!caps.word_aligned);
    assert_eq!(caps.merge_gap_bytes, 0);

    sampler
        .start_sampling(
            &[SampleBlock {
                addr: 0x2000_0001,
                num_bytes: 4,
            }],
            1_000,
        )
        .unwrap();

    let mut scratch = Vec::new();
    let mut frames = Vec::new();
    let stats = sampler
        .poll_samples(&mut scratch, &mut |f| {
            frames.push((f.timestamp_ticks, f.payload.to_vec()));
        })
        .unwrap();
    assert_eq!(stats.records, 2);
    assert_eq!(stats.dropped_frames, 3);
    assert_eq!(
        frames,
        vec![(1_000, vec![1, 2, 3, 4]), (2_500, vec![5, 6, 7, 8])]
    );

    let next = sampler.poll_samples(&mut scratch, &mut |_| {}).unwrap();
    assert_eq!(next, SamplePollStats::default());
    sampler.stop_sampling().unwrap();
}
