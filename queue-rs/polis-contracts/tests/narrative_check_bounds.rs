//! The bound of the narrative check, measured: a 1 MiB import, built at
//! the worst shapes for the check, checked within a stated time and memory.
//! One test in its own binary, so no other test allocates while it counts.
use polis_contracts::delphi_job_result::Tid;
use polis_contracts::delphi_narrative_check::{check_narrative, Exported, FailReason};
use polis_contracts::delphi_narrative_exchange::{ExportedSection, SectionName, MAX_IMPORT_BYTES};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

struct Counting;
static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
// SAFETY: every call is passed to the system allocator unchanged; the
// counters only observe sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Relaxed) + layout.size();
            PEAK.fetch_max(now, Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { System.dealloc(p, layout) };
        CURRENT.fetch_sub(layout.size(), Relaxed);
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The stated bounds, for a debug build (the one `cargo test` makes): a 1 MiB
/// import is checked in under 2 s, allocating at most 8 times its size at
/// its peak. Measured on an M4 Pro, debug, across the shapes below: see the
/// lines the test prints (`-- --nocapture`).
const MAX_TIME: Duration = Duration::from_secs(2);
const MAX_PEAK_PER_BYTE: usize = 8;

const SECTIONS: usize = 5;
const IDS_PER_SECTION: u32 = 50_000;
const RESULT_BUDGET: usize = 249_000;

fn pack() -> Vec<ExportedSection> {
    (0..SECTIONS as u32)
        .map(|k| ExportedSection {
            section: SectionName::new(format!("s{k}")).unwrap(),
            citation_ids: (0..IDS_PER_SECTION)
                .map(|i| Tid::new(1_000_000 + k * IDS_PER_SECTION + i))
                .collect(),
        })
        .collect()
}

/// One result of `clauses` clauses, each its `text` (already JSON) and
/// `cites` citations from its section's ids, 30 clauses to a sentence and
/// 30 sentences to a paragraph.
fn result(k: u32, clauses: usize, text: &str, cites: usize) -> String {
    let mut next = 0u32;
    let mut clause = || {
        let ids: Vec<String> = (0..cites)
            .map(|_| {
                next = (next + 1) % IDS_PER_SECTION;
                (1_000_000 + k * IDS_PER_SECTION + next).to_string()
            })
            .collect();
        format!("{{\"text\":\"{text}\",\"citations\":[{}]}}", ids.join(","))
    };
    let mut paragraphs = Vec::new();
    let mut left = clauses;
    while left > 0 {
        let mut sentences = Vec::new();
        while left > 0 && sentences.len() < 30 {
            let n = left.min(30);
            left -= n;
            let cs: Vec<String> = (0..n).map(|_| clause()).collect();
            sentences.push(format!("{{\"clauses\":[{}]}}", cs.join(",")));
        }
        paragraphs.push(format!(
            "{{\"id\":\"p{}\",\"title\":\"A paragraph\",\"sentences\":[{}]}}",
            paragraphs.len(),
            sentences.join(",")
        ));
    }
    assert!(paragraphs.len() <= 20);
    format!(
        "{{\"section\":\"s{k}\",\"report_data\":{{\"id\":\"d\",\"title\":\"A title\",\"paragraphs\":[{}]}}}}",
        paragraphs.join(",")
    )
}

/// The largest result of this shape within `budget` bytes.
fn largest(k: u32, budget: usize, text: &str, cites: usize) -> String {
    let one = result(k, 1, text, cites).len();
    let per = result(k, 2, text, cites).len() - one;
    let mut n = (budget.saturating_sub(one) / per + 1).min(18_000);
    loop {
        let r = result(k, n, text, cites);
        if r.len() <= budget || n == 1 {
            return r;
        }
        n -= 1;
    }
}

/// An import as close under 1 MiB as this shape goes: results of up to
/// [`RESULT_BUDGET`] bytes, one per section, the last filling what is left.
fn import(text: &str, cites: usize) -> Vec<u8> {
    let head = "{\"schema_version\":1,\"conversation_id\":\"demo\",\"report_id\":\"rdemo\",\"export_id\":\"external_00000000-0000-4000-8000-000000000000\",\"input_digest\":\"abababababababababababababababababababababababababababababababab\",\"section\":null,\"model\":\"example-model 1.0\",\"results\":[";
    let mut results: Vec<String> = Vec::new();
    for k in 0..SECTIONS as u32 {
        let used = head.len() + results.iter().map(|r| r.len() + 1).sum::<usize>() + 2;
        let budget = RESULT_BUDGET.min(MAX_IMPORT_BYTES - used);
        results.push(largest(k, budget, text, cites));
    }
    let body = format!("{head}{}]}}", results.join(","));
    assert!(body.len() <= MAX_IMPORT_BYTES, "{}", body.len());
    assert!(body.len() > MAX_IMPORT_BYTES - 4096, "{}", body.len());
    body.into_bytes()
}

/// An import as close under 1 MiB as it goes, of one result whose document
/// is `open`, then `element` repeated, then `close`: the most elements the
/// loose pass collects into one list before its count is checked.
fn tiny(open: &str, element: &str, close: &str) -> Vec<u8> {
    let head = format!("{{\"schema_version\":1,\"conversation_id\":\"demo\",\"report_id\":\"rdemo\",\"export_id\":\"external_00000000-0000-4000-8000-000000000000\",\"input_digest\":\"abababababababababababababababababababababababababababababababab\",\"section\":null,\"model\":\"example-model 1.0\",\"results\":[{{\"section\":\"s0\",\"report_data\":{{\"id\":\"d\",\"title\":\"A title\",{open}");
    let tail = format!("{close}}}}}]}}");
    let n = (MAX_IMPORT_BYTES - head.len() - tail.len() + 1) / (element.len() + 1);
    let body = format!("{head}{}{tail}", vec![element; n].join(","));
    assert!(body.len() <= MAX_IMPORT_BYTES, "{}", body.len());
    assert!(body.len() > MAX_IMPORT_BYTES - 64, "{}", body.len());
    body.into_bytes()
}

#[test]
fn a_one_mebibyte_import_is_checked_within_the_stated_time_and_memory() {
    let pack = pack();
    let shapes = [
        // Every clause citing 100 comments: the most lookups 1 MiB holds.
        ("citations", import("x", 100), None),
        // Text of escapes only: every string decoded into a buffer of its own.
        ("escaped text", import(&"\\u00e9".repeat(600), 0), None),
        // Plain text at the clause limit.
        ("plain text", import(&"z".repeat(4000), 1), None),
        // Many tiny elements, each its own entry in a growing list: about
        // 70,000 empty sentences in one paragraph,
        (
            "tiny sentences",
            tiny(
                "\"paragraphs\":[{\"id\":\"p\",\"title\":\"t\",\"sentences\":[",
                "{\"clauses\":[]}",
                "]}]",
            ),
            Some(FailReason::SentenceCount),
        ),
        // about 37,000 one-letter clauses in one sentence,
        (
            "tiny clauses",
            tiny(
                "\"paragraphs\":[{\"id\":\"p\",\"title\":\"t\",\"sentences\":[{\"clauses\":[",
                "{\"text\":\"x\",\"citations\":[]}",
                "]}]}]",
            ),
            Some(FailReason::ClauseCount),
        ),
        // and about 23,000 empty paragraphs in one document.
        (
            "tiny paragraphs",
            tiny(
                "\"paragraphs\":[",
                "{\"id\":\"p\",\"title\":\"t\",\"sentences\":[]}",
                "]",
            ),
            Some(FailReason::ParagraphCount),
        ),
    ];
    for (name, body, want) in &shapes {
        let before = CURRENT.load(Relaxed);
        PEAK.store(before, Relaxed);
        let start = Instant::now();
        let verdict = check_narrative(body, &pack, Exported::WholePack);
        let took = start.elapsed();
        let peak = PEAK.load(Relaxed) - before;
        assert_eq!(verdict.reason(), *want, "{name}");
        drop(verdict);
        println!(
            "{name}: {} bytes checked in {took:?}, peak {} bytes allocated ({:.1} per input byte)",
            body.len(),
            peak,
            peak as f64 / body.len() as f64
        );
        assert!(took < MAX_TIME, "{name}: {took:?}");
        assert!(
            peak <= MAX_PEAK_PER_BYTE * body.len(),
            "{name}: peak {peak}"
        );
    }
}
