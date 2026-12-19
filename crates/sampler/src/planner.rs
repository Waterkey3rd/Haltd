//! Fitting signals into hardware stream blocks and polled read ranges (DESIGN §5.6).

use probe_api::{SampleBlock, SampleCaps, SampleSourceKind};

/// Largest gap merged into one polled read.
const POLL_MERGE_GAP: u32 = 64;
const WORD: u32 = 4;

/// Record cost sustainable at 1 kHz with a 4 MHz SWD clock (J-Link HSS).
const BUDGET_AT_4MHZ: u32 = 150;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Signal {
    pub id: u32,
    pub addr: u32,
    pub size: u32,
    /// Higher is kept first when not everything fits.
    pub priority: i32,
    /// Earlier additions are kept first among equal priorities.
    pub order: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamPlan {
    pub blocks: Vec<SampleBlock>,
    /// Signal id and its byte offset within an unpacked frame payload (0-based).
    pub placements: Vec<(u32, u32)>,
    /// Signals that did not fit.
    pub demoted: Vec<u32>,
}

impl StreamPlan {
    pub fn payload_size(&self) -> usize {
        self.blocks
            .iter()
            .map(|b| b.num_bytes as usize)
            .sum::<usize>()
    }
}

/// Record budget for an interface clock and sample rate. Throughput is what is
/// limited, so a slower rate leaves room for proportionally larger records.
pub fn hss_budget(speed_khz: u32, rate_hz: u32) -> u32 {
    let at_1khz = u64::from(BUDGET_AT_4MHZ) * u64::from(speed_khz.max(1000)) / 4000;
    (at_1khz * 1000 / u64::from(rate_hz.max(1))).min(u64::from(u32::MAX)) as u32
}

/// Merge signal extents respecting probe alignment and gap rules, returning blocks in address order.
fn merge(signals: &[Signal], word_aligned: bool, merge_gap_bytes: u32) -> Vec<SampleBlock> {
    let mut sorted: Vec<(u32, u32)> = signals
        .iter()
        .map(|s| {
            let end = s.addr.saturating_add(s.size);
            if word_aligned {
                (s.addr & !(WORD - 1), end.next_multiple_of(WORD))
            } else {
                (s.addr, end)
            }
        })
        .collect();
    sorted.sort_unstable();
    let mut blocks: Vec<(u32, u32)> = Vec::new();
    for (start, end) in sorted {
        match blocks.last_mut() {
            Some(last) if start <= last.1.saturating_add(merge_gap_bytes) => {
                last.1 = last.1.max(end);
            }
            _ => blocks.push((start, end)),
        }
    }
    blocks
        .into_iter()
        .map(|(start, end)| SampleBlock {
            addr: start,
            num_bytes: end - start,
        })
        .collect()
}

fn cost(blocks: &[SampleBlock], block_overhead_bytes: u32) -> u32 {
    blocks
        .iter()
        .map(|block| block.num_bytes.saturating_add(block_overhead_bytes))
        .sum()
}

/// Plan hardware-timed stream blocks and 0-based payload offsets for `caps`.
pub fn plan_stream(
    signals: &[Signal],
    caps: &SampleCaps,
    speed_khz: u32,
    rate_hz: u32,
) -> StreamPlan {
    let budget = match caps.kind {
        SampleSourceKind::JLinkHss => Some(hss_budget(speed_khz, rate_hz)),
        SampleSourceKind::ProbeTimed => None,
    };

    let mut ranked = signals.to_vec();
    ranked.sort_by_key(|s| (std::cmp::Reverse(s.priority), s.order));
    if caps.max_item_bytes != 0 {
        let mut plan = StreamPlan::default();
        let mut offset = 0;
        for s in ranked {
            if !s.size.is_power_of_two()
                || s.size > caps.max_item_bytes
                || !s.addr.is_multiple_of(s.size.min(4))
                || s.addr.checked_add(s.size - 1).is_none()
            {
                plan.demoted.push(s.id);
                continue;
            }
            let block = SampleBlock {
                addr: s.addr,
                num_bytes: s.size,
            };
            if let Some(i) = plan.blocks.iter().position(|b| *b == block) {
                plan.placements
                    .push((s.id, plan.blocks[..i].iter().map(|b| b.num_bytes).sum()));
            } else if plan.blocks.len() < caps.max_blocks as usize {
                plan.blocks.push(block);
                plan.placements.push((s.id, offset));
                offset += s.size;
            } else {
                plan.demoted.push(s.id);
            }
        }
        return plan;
    }
    let mut kept = ranked.len();
    let mut blocks = merge(&ranked, caps.word_aligned, caps.merge_gap_bytes);
    while kept > 0
        && (blocks.len() as u32 > caps.max_blocks
            || budget.is_some_and(|limit| cost(&blocks, caps.block_overhead_bytes) > limit))
    {
        kept -= 1;
        blocks = merge(&ranked[..kept], caps.word_aligned, caps.merge_gap_bytes);
    }

    let mut placements = Vec::with_capacity(kept);
    for signal in &ranked[..kept] {
        let mut offset = 0u32;
        for block in &blocks {
            if signal.addr >= block.addr
                && signal.addr + signal.size <= block.addr + block.num_bytes
            {
                placements.push((signal.id, offset + signal.addr - block.addr));
                break;
            }
            offset += block.num_bytes;
        }
    }
    StreamPlan {
        blocks,
        placements,
        demoted: ranked[kept..].iter().map(|s| s.id).collect(),
    }
}

/// A contiguous read covering several signals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PollRange {
    pub addr: u32,
    pub len: u32,
    /// Signal id and its byte offset within this range.
    pub placements: Vec<(u32, u32)>,
}

pub fn plan_poll(signals: &[Signal]) -> Vec<PollRange> {
    let mut sorted = signals.to_vec();
    sorted.sort_by_key(|s| s.addr);
    let mut ranges: Vec<PollRange> = Vec::new();
    for signal in sorted {
        match ranges.last_mut() {
            Some(range) if signal.addr <= range.addr + range.len + POLL_MERGE_GAP => {
                range.len = range.len.max(signal.addr + signal.size - range.addr);
                range.placements.push((signal.id, signal.addr - range.addr));
            }
            _ => ranges.push(PollRange {
                addr: signal.addr,
                len: signal.size,
                placements: vec![(signal.id, 0)],
            }),
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(id: u32, addr: u32, size: u32) -> Signal {
        Signal {
            id,
            addr,
            size,
            priority: 0,
            order: u64::from(id),
        }
    }

    fn jlink_caps(max_blocks: u32) -> SampleCaps {
        SampleCaps {
            kind: SampleSourceKind::JLinkHss,
            max_blocks,
            max_freq_hz: 1000,
            min_freq_hz: 20,
            word_aligned: true,
            merge_gap_bytes: 32,
            block_overhead_bytes: 8,
            ..SampleCaps::default()
        }
    }

    const HIGH_SPEED_KHZ: u32 = 400_000;

    #[test]
    fn neighbours_merge_and_distant_signals_do_not() {
        let plan = plan_stream(
            &[
                signal(1, 0x2000_0000, 4),
                signal(2, 0x2000_0010, 4),
                signal(3, 0x2000_1000, 4),
            ],
            &jlink_caps(10),
            HIGH_SPEED_KHZ,
            100,
        );
        assert_eq!(
            plan.blocks,
            [
                SampleBlock {
                    addr: 0x2000_0000,
                    num_bytes: 0x14
                },
                SampleBlock {
                    addr: 0x2000_1000,
                    num_bytes: 4
                }
            ]
        );
        assert!(plan.demoted.is_empty());
    }

    #[test]
    fn offsets_are_zero_based_across_blocks() {
        let plan = plan_stream(
            &[signal(1, 0x2000_1000, 4), signal(2, 0x2000_0004, 2)],
            &jlink_caps(10),
            HIGH_SPEED_KHZ,
            100,
        );
        let offset = |id| plan.placements.iter().find(|(s, _)| *s == id).unwrap().1;
        assert_eq!(offset(2), 0);
        assert_eq!(offset(1), 4);
        assert_eq!(plan.payload_size(), 8);
    }

    #[test]
    fn blocks_are_word_aligned_with_offsets_adjusted() {
        let plan = plan_stream(
            &[signal(1, 0x2000_0002, 1)],
            &jlink_caps(10),
            HIGH_SPEED_KHZ,
            100,
        );
        assert_eq!(
            plan.blocks,
            [SampleBlock {
                addr: 0x2000_0000,
                num_bytes: 4
            }]
        );
        assert_eq!(plan.placements, [(1, 2)]);
    }

    #[test]
    fn too_many_blocks_demote_the_newest_signals() {
        let signals: Vec<Signal> = (0..5)
            .map(|i| signal(i, 0x2000_0000 + i * 0x1000, 4))
            .collect();
        let plan = plan_stream(&signals, &jlink_caps(3), HIGH_SPEED_KHZ, 100);
        assert_eq!(plan.blocks.len(), 3);
        assert_eq!(plan.demoted, [3, 4]);
    }

    #[test]
    fn priority_outranks_age() {
        let mut signals: Vec<Signal> = (0..3)
            .map(|i| signal(i, 0x2000_0000 + i * 0x1000, 4))
            .collect();
        signals[2].priority = 1;
        let plan = plan_stream(&signals, &jlink_caps(2), HIGH_SPEED_KHZ, 100);
        assert_eq!(plan.demoted, [1]);
    }

    #[test]
    fn the_byte_budget_limits_what_fits() {
        let caps = jlink_caps(10);
        // 16 contiguous floats cost 64 + 8.
        let signals: Vec<Signal> = (0..16).map(|i| signal(i, 0x2000_0000 + i * 4, 4)).collect();
        assert!(plan_stream(&signals, &caps, 4000, 1000).demoted.is_empty());
        // Sixty do not fit at 4 MHz: 240 + 8 > 150.
        let many: Vec<Signal> = (0..60).map(|i| signal(i, 0x2000_0000 + i * 4, 4)).collect();
        let plan = plan_stream(&many, &caps, 4000, 1000);
        assert!(!plan.demoted.is_empty());
        assert!(cost(&plan.blocks, caps.block_overhead_bytes) <= hss_budget(4000, 1000));
    }

    #[test]
    fn budget_scales_with_the_clock() {
        assert_eq!(hss_budget(4000, 1000), 150);
        assert_eq!(hss_budget(12000, 1000), 450);
    }

    #[test]
    fn a_slower_rate_fits_more() {
        let caps = jlink_caps(10);
        assert_eq!(hss_budget(4000, 100), 1500);
        let many: Vec<Signal> = (0..60).map(|i| signal(i, 0x2000_0000 + i * 4, 4)).collect();
        assert!(!plan_stream(&many, &caps, 4000, 1000).demoted.is_empty());
        assert!(plan_stream(&many, &caps, 4000, 200).demoted.is_empty());
    }

    #[test]
    fn empty_input_yields_an_empty_plan() {
        let plan = plan_stream(&[], &jlink_caps(10), 4000, 1000);
        assert!(plan.blocks.is_empty() && plan.placements.is_empty());
    }

    #[test]
    fn bounded_items_are_not_merged_and_aliases_share_an_offset() {
        let caps = SampleCaps {
            max_item_bytes: 4,
            max_blocks: 2,
            ..Default::default()
        };
        let p = plan_stream(
            &[
                signal(1, 0, 4),
                signal(2, 4, 4),
                signal(3, 0, 4),
                signal(4, 8, 4),
                signal(5, 12, 3),
            ],
            &caps,
            1000,
            100000,
        );
        assert_eq!(p.blocks.len(), 2);
        assert_eq!(p.placements, [(1, 0), (2, 4), (3, 0)]);
        assert_eq!(p.demoted, [4, 5]);
    }

    #[test]
    fn probe_timed_plan_allows_unaligned_and_high_bandwidth() {
        let caps = SampleCaps {
            kind: SampleSourceKind::ProbeTimed,
            max_blocks: 16,
            max_freq_hz: 10_000,
            word_aligned: false,
            merge_gap_bytes: 0,
            block_overhead_bytes: 0,
            ..SampleCaps::default()
        };

        let unaligned = plan_stream(
            &[signal(1, 0x2000_0002, 1), signal(2, 0x2000_0010, 2)],
            &caps,
            4000,
            1000,
        );
        assert_eq!(
            unaligned.blocks,
            [
                SampleBlock {
                    addr: 0x2000_0002,
                    num_bytes: 1,
                },
                SampleBlock {
                    addr: 0x2000_0010,
                    num_bytes: 2,
                },
            ]
        );
        assert_eq!(unaligned.placements, [(1, 0), (2, 1)]);
        assert_eq!(unaligned.payload_size(), 3);

        // 60 contiguous floats fit even at 4 MHz / 1 kHz because ProbeTimed is not artificially capped at 150 B.
        let many: Vec<Signal> = (0..60).map(|i| signal(i, 0x2000_0000 + i * 4, 4)).collect();
        let wide = plan_stream(&many, &caps, 4000, 1000);
        assert!(wide.demoted.is_empty());
        assert_eq!(wide.payload_size(), 240);
    }

    #[test]
    fn poll_ranges_merge_within_the_gap() {
        let ranges = plan_poll(&[
            signal(1, 0x100, 4),
            signal(2, 0x100 + 4 + 64, 4),
            signal(3, 0x200, 4),
        ]);
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].len, 4 + 64 + 4);
        assert_eq!(ranges[0].placements, [(1, 0), (2, 68)]);
        assert_eq!(ranges[1].placements, [(3, 0)]);
    }

    #[test]
    fn overlapping_poll_signals_do_not_shrink_a_range() {
        let ranges = plan_poll(&[signal(1, 0x100, 16), signal(2, 0x104, 4)]);
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].len, 16);
    }
}
