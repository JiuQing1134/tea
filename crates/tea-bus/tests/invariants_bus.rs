//! Model-based property tests for the interop bus log (INV-R-25/26):
//! append-only JSONL, consecutive `seq` from 1, replay equality, torn-tail
//! tolerance and crash-repair on the next write.

use proptest::prelude::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_bus::{Bus, BusMessage, BusState, Handoff, PeerState, PeerStatus, TranscriptEntry, TranscriptRole};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 12, max_shrink_iters: 256, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-bus-inv-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

const PEERS: [&str; 3] = ["alice", "bob", "carol"];

fn peer_state(peer: &str) -> PeerState {
    PeerState {
        peer: peer.into(),
        provider: "claude".into(),
        name: format!("Peer {peer}"),
        status: PeerStatus::Working,
        updated_ms: 1000,
        last_seen_ms: 1000,
        ..Default::default()
    }
}

fn message(from: &str, to: &str, text: &str) -> BusMessage {
    BusMessage { id: String::new(), from: from.into(), to: to.into(), text: text.into(), ts_ms: 1000, kind: String::new() }
}

fn handoff(from: &str, to: &str, task: &str) -> Handoff {
    Handoff { from: from.into(), to: to.into(), task: task.into(), summary: "summary".into(), ts_ms: 1000, ..Default::default() }
}

fn transcript_entry(text: &str) -> TranscriptEntry {
    TranscriptEntry { seq: 0, peer: String::new(), ts_ms: 1000, role: TranscriptRole::Assistant, text: text.into(), tool: None }
}

#[derive(Debug, Clone)]
enum Op {
    Publish(u8),
    Heartbeat(u8),
    Transcript(u8, u8),
    Send(u8, u8, u8),
    MarkRead(u8, u8),
    Handoff(u8, u8),
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0u8..3).prop_map(Op::Publish),
        (0u8..3).prop_map(Op::Heartbeat),
        (0u8..3, 0u8..3).prop_map(|(p, n)| Op::Transcript(p, n)),
        (0u8..3, 0u8..3, 0u8..3).prop_map(|(f, t, n)| Op::Send(f, t, n)),
        (0u8..3, 0u8..6).prop_map(|(p, n)| Op::MarkRead(p, n)),
        (0u8..3, 0u8..3).prop_map(|(f, t)| Op::Handoff(f, t)),
    ]
}

fn apply_op(bus: &Bus, op: &Op) {
    match *op {
        Op::Publish(p) => {
            bus.publish_state(&peer_state(PEERS[p as usize])).unwrap();
        }
        Op::Heartbeat(p) => {
            let peer = PEERS[p as usize];
            if bus.heartbeat(peer, 2000).is_err() {
                bus.publish_state(&peer_state(peer)).unwrap();
                bus.heartbeat(peer, 2000).unwrap();
            }
        }
        Op::Transcript(p, n) => {
            bus.append_transcript(PEERS[p as usize], &[transcript_entry(&format!("entry {n}"))]).unwrap();
        }
        Op::Send(f, t, n) => {
            let from = PEERS[f as usize];
            let to = if f == t { "*" } else { PEERS[t as usize] };
            bus.send(message(from, to, &format!("msg {n}"))).unwrap();
        }
        Op::MarkRead(p, n) => {
            bus.mark_read(PEERS[p as usize], &format!("M-{n}")).unwrap();
        }
        Op::Handoff(f, t) => {
            let from = PEERS[f as usize];
            let to = PEERS[if f == t { (t + 1) % 3 } else { t } as usize];
            bus.handoff(handoff(from, to, "do the thing")).unwrap();
        }
    }
}

fn read_log(path: &Path) -> Vec<serde_json::Value> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).expect("line is JSON")).collect()
}

/// Highest committed seq according to the public reader (`tail_events`),
/// ignoring a torn trailing line.
fn committed_seq(bus: &Bus) -> u64 {
    bus.tail_events(0, 1_000_000).unwrap().last().and_then(|e| e["seq"].as_u64()).unwrap_or(0)
}

fn check_log_invariants(path: &Path, bus: &Bus) {
    let lines = read_log(path);
    for (i, line) in lines.iter().enumerate() {
        assert_eq!(line["seq"].as_u64(), Some(i as u64 + 1), "seqs must be consecutive from 1: {line}");
    }
    let tail = bus.tail_events(0, 1_000_000).unwrap();
    assert_eq!(tail.len(), lines.len(), "tail_events(0) returns every committed event");
    assert_eq!(committed_seq(bus), lines.len() as u64, "committed seq equals log line count");
    for (ev, line) in tail.iter().zip(lines.iter()) {
        assert_eq!(&ev["seq"], &line["seq"]);
        assert_eq!(&ev["kind"], &line["kind"]);
    }
}

fn comparable_state(state: &BusState) -> serde_json::Value {
    let mut v = serde_json::to_value(state).unwrap();
    if let Some(peers) = v.get_mut("peers").and_then(|p| p.as_object_mut()) {
        for p in peers.values_mut() {
            if let Some(o) = p.as_object_mut() {
                o.remove("last_seen_ms");
            }
        }
    }
    v
}

/// A fresh temp dir holding a bus log with `bytes` preloaded.
fn scratch_bus(tag: &str, bytes: &[u8]) -> (TempDir, PathBuf) {
    let dir = TempDir::new(tag);
    let bus_dir = dir.path().join("bus");
    std::fs::create_dir_all(&bus_dir).unwrap();
    if !bytes.is_empty() {
        std::fs::write(bus_dir.join("bus.jsonl"), bytes).unwrap();
    }
    (dir, bus_dir)
}

#[test]
fn inv_r_25_crash_at_every_byte_offset_keeps_committed_prefix_and_next_write_repairs() {
    let dir = TempDir::new("crash");
    let bus = Bus::open(dir.path().join("bus")).unwrap();
    for op in [Op::Publish(0), Op::Transcript(0, 1), Op::Send(0, 1, 2), Op::Handoff(1, 2), Op::MarkRead(0, 2), Op::Transcript(1, 3)] {
        apply_op(&bus, &op);
    }
    let log = bus.dir().join("bus.jsonl");
    let bytes = std::fs::read(&log).unwrap();
    let full_state = bus.snapshot().unwrap();
    check_log_invariants(&log, &bus);

    // Expected state for every complete-line prefix length, cached.
    let mut expected_by_complete_len: HashMap<usize, BusState> = HashMap::new();
    let newline_positions: Vec<usize> = bytes.iter().enumerate().filter(|(_, b)| **b == b'\n').map(|(i, _)| i + 1).collect();
    expected_by_complete_len.insert(0, BusState::default());
    for &end in &newline_positions {
        let (holder, bus_dir) = scratch_bus("expected", &bytes[..end]);
        let snap = Bus::open(&bus_dir).unwrap().snapshot().unwrap();
        expected_by_complete_len.insert(end, snap);
        drop(holder);
    }
    assert_eq!(expected_by_complete_len.get(&bytes.len()), Some(&full_state), "full prefix state is the live projection");

    // Reader view: at EVERY byte cut (including mid-UTF-8 / mid-JSON), the
    // snapshot ignores the torn tail and equals the committed prefix state.
    let (holder, bus_dir) = scratch_bus("reader", b"");
    let reader = Bus::open(&bus_dir).unwrap();
    for cut in 0..=bytes.len() {
        std::fs::write(bus_dir.join("bus.jsonl"), &bytes[..cut]).unwrap();
        let snap = reader.snapshot().unwrap_or_else(|e| panic!("snapshot failed at cut {cut}: {e}"));
        let complete_end = newline_positions.iter().copied().filter(|end| *end <= cut).max().unwrap_or(0);
        assert_eq!(snap, *expected_by_complete_len.get(&complete_end).unwrap(), "cut={cut} (complete_end={complete_end})");
    }
    drop(holder);

    // Writer view: truncating at a torn byte and mutating repairs the tail and
    // yields exactly the state obtained by mutating the complete prefix.
    for cut in [bytes.len().saturating_sub(1), bytes.len().saturating_sub(3), bytes.len() / 2] {
        let complete_end = newline_positions.iter().copied().filter(|end| *end <= cut).max().unwrap_or(0);
        let (h1, dir1) = scratch_bus("torn_mutate", &bytes[..cut]);
        let bus1 = Bus::open(&dir1).unwrap();
        bus1.publish_state(&peer_state("zebra")).unwrap();
        let after1 = bus1.snapshot().unwrap();
        check_log_invariants(&dir1.join("bus.jsonl"), &bus1);
        assert!(after1.peers.contains_key("zebra"));

        let (h2, dir2) = scratch_bus("clean_mutate", &bytes[..complete_end]);
        let bus2 = Bus::open(&dir2).unwrap();
        bus2.publish_state(&peer_state("zebra")).unwrap();
        let after2 = bus2.snapshot().unwrap();
        // `last_seen_ms` is stamped from the bus clock on every publish, so
        // compare the projections with that clock field masked.
        assert_eq!(comparable_state(&after1), comparable_state(&after2), "mutating after a torn tail must equal mutating the clean prefix (cut={cut})");
        drop((h1, h2));
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_inv_r_25_26_random_ops_keep_log_model_and_torn_tail_invariance(ops in prop::collection::vec(op_strategy(), 0..10)) {
        let dir = TempDir::new("model");
        let bus = Bus::open(dir.path().join("bus")).unwrap();
        let log_path = bus.dir().join("bus.jsonl");
        let mut prev_bytes: Vec<u8> = Vec::new();
        let mut checkpoints: Vec<(BusState, Vec<u8>)> = vec![(bus.snapshot().unwrap(), prev_bytes.clone())];
        let mut prev_seq = 0u64;
        for op in &ops {
            apply_op(&bus, op);
            let after = bus.snapshot().unwrap();
            let bytes = std::fs::read(&log_path).unwrap_or_default();
            prop_assert!(bytes.starts_with(&prev_bytes), "log append-only: previous bytes must be a prefix");
            check_log_invariants(&log_path, &bus);
            let seq = committed_seq(&bus);
            prop_assert!(seq >= prev_seq, "committed seq is monotonic");
            prev_seq = seq;
            prev_bytes = bytes;
            checkpoints.push((after, prev_bytes.clone()));
        }

        // Replaying each intermediate byte snapshot in a fresh bus yields the
        // recorded projection; tail_events matches the log lines.
        for (i, (state, bytes)) in checkpoints.iter().enumerate().skip(1) {
            let (holder, bus_dir) = scratch_bus(&format!("cp{i}"), bytes);
            let fresh = Bus::open(&bus_dir).unwrap();
            let snap = fresh.snapshot().unwrap();
            prop_assert_eq!(&snap, state, "replay of checkpoint {} must equal live projection", i);
            let lines = read_log(&bus_dir.join("bus.jsonl"));
            let snap_seq = committed_seq(&fresh);
            prop_assert_eq!(lines.len() as u64, snap_seq);
            let since = (i as u64 / 2).min(snap_seq);
            let lim = 2usize;
            let tail = fresh.tail_events(since, lim).unwrap();
            let expected: Vec<&serde_json::Value> = lines.iter().filter(|l| l["seq"].as_u64().unwrap() > since).take(lim).collect();
            prop_assert_eq!(tail.len(), expected.len());
            for (a, b) in tail.iter().zip(expected.iter()) {
                prop_assert_eq!(&a["seq"], &b["seq"]);
            }
            prop_assert!(fresh.tail_events(0, 0).unwrap().is_empty(), "limit 0 returns empty");
            drop(holder);
        }

        // Truncating the final log by one byte (dropping the trailing newline)
        // makes the last line a torn line: readers ignore it, and the next
        // writer truncates it and appends cleanly.
        if prev_bytes.last() == Some(&b'\n') && !prev_bytes.is_empty() {
            let cut = prev_bytes.len() - 1;
            let total_lines = prev_bytes.iter().filter(|b| **b == b'\n').count();
            let (h1, bus_dir) = scratch_bus("torn_final", &prev_bytes[..cut]);
            let fresh = Bus::open(&bus_dir).unwrap();
            let snapped = fresh.snapshot().unwrap();
            let snapped_seq = committed_seq(&fresh);
            prop_assert_eq!(snapped_seq, (total_lines - 1) as u64, "unterminated last line is not committed");
            prop_assert!(!snapped.peers.contains_key("dave"));
            fresh.publish_state(&peer_state("dave")).unwrap();
            let after = fresh.snapshot().unwrap();
            check_log_invariants(&bus_dir.join("bus.jsonl"), &fresh);
            prop_assert_eq!(committed_seq(&fresh), total_lines as u64, "repaired tail + one event");
            prop_assert!(after.peers.contains_key("dave"));
            drop(h1);
        }
    }
}
