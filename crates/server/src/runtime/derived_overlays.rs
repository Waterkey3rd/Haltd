//! Bounded in-memory store for live derived non-scalar overlays
//! (`Span`, `Table`, `DiagnosticCard`) emitted by live operators.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use haltd_operator::{DerivedOutput, DerivedSpan, DerivedTable, DerivedTableRow, DiagnosticCard};
use serde::Serialize;

const MAX_LIVE_SPANS: usize = 2048;
const MAX_LIVE_TABLE_ROWS: usize = 4096;
const MAX_LIVE_DIAGNOSTICS: usize = 256;

/// Live derived non-scalar overlays (`Span`, `Table`, `DiagnosticCard`) emitted by live operators.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveDerivedOverlay {
    pub revision: u64,
    pub operator_id: String,
    pub tentative: bool,
    pub late_arrivals: u64,
    pub subscriber_skipped: u64,
    pub spans: Vec<DerivedSpan>,
    pub tables: Vec<DerivedTable>,
    pub diagnostics: Vec<DiagnosticCard>,
    pub warnings: Vec<String>,
}

#[derive(Default)]
struct LiveOverlayBucket {
    operator_id: String,
    tentative: bool,
    late_arrivals: u64,
    subscriber_skipped: u64,
    spans: VecDeque<DerivedSpan>,
    tables: BTreeMap<String, DerivedTable>,
    diagnostics: VecDeque<DiagnosticCard>,
    warnings: VecDeque<String>,
}

/// Thread-safe bounded ring store for live derived UI overlays.
#[derive(Default)]
pub struct LiveOverlayStore {
    buckets: Mutex<BTreeMap<String, LiveOverlayBucket>>,
    revision: AtomicU64,
}

impl LiveOverlayStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ingest(
        &self,
        operator_id: &str,
        output: &DerivedOutput,
        tentative: bool,
        late_arrivals: u64,
        subscriber_skipped: u64,
    ) -> u64 {
        let mut guard = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let bucket = guard
            .entry(operator_id.to_owned())
            .or_insert_with(|| LiveOverlayBucket {
                operator_id: operator_id.to_owned(),
                ..LiveOverlayBucket::default()
            });
        bucket.tentative = tentative;
        bucket.late_arrivals = late_arrivals;
        bucket.subscriber_skipped = subscriber_skipped;

        for span in &output.spans {
            if bucket.spans.len() >= MAX_LIVE_SPANS {
                bucket.spans.pop_front();
            }
            bucket.spans.push_back(span.clone());
        }
        for table in &output.tables {
            let entry = bucket
                .tables
                .entry(table.id.clone())
                .or_insert_with(|| DerivedTable {
                    id: table.id.clone(),
                    name: table.name.clone(),
                    columns: table.columns.clone(),
                    rows: Vec::new(),
                });
            for row in &table.rows {
                push_bounded_table_row(&mut entry.rows, row.clone());
            }
        }
        for card in &output.diagnostics {
            if bucket.diagnostics.len() >= MAX_LIVE_DIAGNOSTICS {
                bucket.diagnostics.pop_front();
            }
            bucket.diagnostics.push_back(card.clone());
        }
        for warn in &output.warnings {
            if bucket.warnings.len() >= MAX_LIVE_DIAGNOSTICS {
                bucket.warnings.pop_front();
            }
            bucket.warnings.push_back(warn.clone());
        }
        self.revision.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn clear(&self, operator_id: &str) {
        if self
            .buckets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(operator_id)
            .is_some()
        {
            self.revision.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn bump_revision(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn snapshot(&self, operator_id: Option<&str>) -> Vec<LiveDerivedOverlay> {
        let rev = self.revision();
        let guard = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .values()
            .filter(|b| operator_id.is_none_or(|id| b.operator_id == id))
            .map(|b| LiveDerivedOverlay {
                revision: rev,
                operator_id: b.operator_id.clone(),
                tentative: b.tentative,
                late_arrivals: b.late_arrivals,
                subscriber_skipped: b.subscriber_skipped,
                spans: b.spans.iter().cloned().collect(),
                tables: b.tables.values().cloned().collect(),
                diagnostics: b.diagnostics.iter().cloned().collect(),
                warnings: b.warnings.iter().cloned().collect(),
            })
            .collect()
    }
}

fn push_bounded_table_row(rows: &mut Vec<DerivedTableRow>, row: DerivedTableRow) {
    if rows.len() >= MAX_LIVE_TABLE_ROWS {
        let drop_count = MAX_LIVE_TABLE_ROWS / 4;
        rows.drain(..drop_count);
    }
    rows.push(row);
}
