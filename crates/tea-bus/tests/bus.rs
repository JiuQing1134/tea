//! Integration tests for the Tea interop bus: peer state, transcripts,
//! messages and read cursors, handoffs, persistence, torn-tail recovery,
//! validation limits, concurrency and directory discovery.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tea_bus::*;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-bus-test-{tag}-{}-{nanos}-{n}", std::process::id()));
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

fn temp_bus(tag: &str) -> (TempDir, Bus) {
    let dir = TempDir::new(tag);
    let bus = Bus::open(dir.path().join("bus")).expect("open bus");
    (dir, bus)
}

fn now_ms_rough() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn peer_state(peer: &str, status: PeerStatus) -> PeerState {
    PeerState { peer: peer.to_string(), provider: "claude".to_string(), name: format!("Peer {peer}"), status, ..Default::default() }
}

fn entry(role: TranscriptRole, text: &str) -> TranscriptEntry {
    TranscriptEntry { seq: 0, peer: String::new(), ts_ms: 0, role, text: text.to_string(), tool: None }
}

fn message(from: &str, to: &str, text: &str) -> BusMessage {
    BusMessage { id: String::new(), from: from.to_string(), to: to.to_string(), text: text.to_string(), ts_ms: 0, kind: String::new() }
}

fn handoff(from: &str, to: &str, task: &str, summary: &str) -> Handoff {
    Handoff { from: from.to_string(), to: to.to_string(), task: task.to_string(), summary: summary.to_string(), ..Default::default() }
}

fn read_lines(path: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).expect("read bus log");
    assert!(text.ends_with('\n'), "log must end with a newline");
    text.lines().map(|l| serde_json::from_str::<Value>(l).expect("each line is valid JSON")).collect()
}

fn bus_lines(bus: &Bus) -> Vec<Value> {
    read_lines(&bus.dir().join("bus.jsonl"))
}

/// Number of complete log lines so far (0 when the log does not exist yet).
fn bus_line_count(bus: &Bus) -> usize {
    let path = bus.dir().join("bus.jsonl");
    if !path.exists() {
        return 0;
    }
    bus_lines(bus).len()
}

// ---------------------------------------------------------------------------
// 1. Fresh bus: empty, lazy (nothing written until the first real mutation)
// ---------------------------------------------------------------------------

#[test]
fn fresh_bus_is_empty_and_lazy() {
    let (dir, bus) = temp_bus("fresh");
    let snap = bus.snapshot().unwrap();
    assert_eq!(snap, BusState::default());
    assert_eq!(snap.next_transcript_seq, 1);
    assert!(snap.peers.is_empty() && snap.messages.is_empty() && snap.handoffs.is_empty());
    assert!(bus.peers().is_empty());
    assert_eq!(bus.peer("nobody"), None);
    assert!(bus.transcript("nobody", 0, 10).is_empty());
    assert!(bus.transcript("*", 0, 10).is_empty());
    assert!(bus.transcript("nobody", 0, 0).is_empty());
    assert!(bus.inbox("nobody").is_empty());
    assert!(bus.inbox("bad\nid").is_empty());
    assert!(bus.handoffs_to("nobody").is_empty());
    assert!(bus.handoffs_to("*").is_empty());
    assert!(bus.handoffs_to("bad\nid").is_empty());
    assert!(bus.tail_events(0, 10).unwrap().is_empty());
    assert!(!bus.dir().join("bus.jsonl").exists(), "open does not write a log");
    assert_eq!(bus.dir(), dir.path().join("bus").as_path());

    // No-op mutations on a fresh bus write nothing at all (not even bus/created).
    assert!(bus.append_transcript("alice", &[]).unwrap().is_empty());
    bus.mark_read("alice", "M-1").expect("clamped to 0 -> no-op");
    assert!(!bus.dir().join("bus.jsonl").exists(), "no-op mutations do not create the log");
    assert!(bus.peers().is_empty());
    assert!(bus.tail_events(0, 10).unwrap().is_empty());
    drop(dir);
}

// ---------------------------------------------------------------------------
// 2. Peer state: publish / upsert / list / get
// ---------------------------------------------------------------------------

#[test]
fn publish_state_upserts_and_lists_peers() {
    let (dir, bus) = temp_bus("publish");
    let mut alice = peer_state("alice", PeerStatus::Working);
    alice.current_task = Some("Add bus crate".into());
    alice.progress = Some(Progress { done: 2, total: 5, step: Some("writing tests".into()) });
    alice.operation = Some(Operation { tool: "edit".into(), summary: "Edit lib.rs".into(), resource: Some("crates/tea-bus/src/lib.rs".into()), since_ms: 0 });
    alice.tasks = vec![
        BusTask { id: "T-1".into(), title: "Design bus".into(), status: "done".into(), owner: Some("alice".into()), updated_ms: 111 },
        BusTask { id: "T-2".into(), title: "Implement bus".into(), status: "in_progress".into(), owner: Some("alice".into()), updated_ms: 0 },
    ];
    alice.usage = Some(UsageSummary { tokens_in: 1200, tokens_out: 300, cost_cny: Some(0.42) });

    let before = now_ms_rough();
    let published = bus.publish_state(&alice).unwrap();
    assert_eq!(published.peer, "alice");
    assert_eq!(published.provider, "claude");
    assert_eq!(published.name, "Peer alice");
    assert!(published.online, "a working peer is online even though the input had online=false");
    assert!(published.last_seen_ms >= before);
    assert_eq!(published.updated_ms, published.last_seen_ms, "zero updated_ms is filled from the bus clock");
    let op = published.operation.as_ref().unwrap();
    assert_eq!(op.tool, "edit");
    assert!(op.since_ms >= before, "zero operation.since_ms is filled from the bus clock");
    assert_eq!(published.tasks[0].updated_ms, 111, "non-zero task updated_ms is preserved");
    assert!(published.tasks[1].updated_ms >= before, "zero task updated_ms is filled");
    assert_eq!(published.progress.as_ref().unwrap().step.as_deref(), Some("writing tests"));
    assert_eq!(published.usage.as_ref().unwrap().cost_cny, Some(0.42));

    let bob = bus.publish_state(&peer_state("bob", PeerStatus::Idle)).unwrap();
    assert!(bob.online);

    // List (sorted by peer id) and get (trimmed lookup).
    let ids: Vec<String> = bus.peers().into_iter().map(|p| p.peer).collect();
    assert_eq!(ids, vec!["alice".to_string(), "bob".to_string()]);
    assert_eq!(bus.peer("alice"), Some(published.clone()));
    assert_eq!(bus.peer(" bob ").map(|p| p.peer), Some("bob".to_string()));
    assert_eq!(bus.peer("carol"), None);
    assert_eq!(bus.snapshot().unwrap().peers.len(), 2);

    // Upsert replaces the state in place (no duplicate peer).
    let mut done = peer_state("alice", PeerStatus::Done);
    done.name = "Alice".into();
    let after = bus.publish_state(&done).unwrap();
    assert_eq!(after.status, PeerStatus::Done);
    assert!(after.online);
    assert!(after.current_task.is_none());
    assert!(after.usage.is_none());
    assert_eq!(bus.peers().len(), 2);
    assert_eq!(bus.peer("alice").unwrap().status, PeerStatus::Done);
    assert_eq!(bus.peer("alice").unwrap().name, "Alice");

    // Blank name/provider defaults, status wire strings.
    let bare = bus.publish_state(&PeerState { peer: "raw-peer".into(), ..Default::default() }).unwrap();
    assert_eq!(bare.name, "raw-peer");
    assert_eq!(bare.provider, "unknown");
    assert_eq!(bare.status, PeerStatus::Idle);
    assert!(bare.online);
    for (status, wire) in [
        (PeerStatus::Idle, "idle"),
        (PeerStatus::Working, "working"),
        (PeerStatus::WaitingApproval, "waiting_approval"),
        (PeerStatus::WaitingInput, "waiting_input"),
        (PeerStatus::Done, "done"),
        (PeerStatus::Offline, "offline"),
    ] {
        let sent = bus.publish_state(&peer_state("status-probe", status)).unwrap();
        assert_eq!(sent.online, status != PeerStatus::Offline);
        let line = bus_lines(&bus).pop().unwrap();
        assert_eq!(line["data"]["status"], json!(wire));
    }

    // Log shape: bus/created seq 1 then one peer/state per publish.
    let lines = bus_lines(&bus);
    assert_eq!(lines.len(), 4 + 1 + 6);
    assert_eq!(lines[0]["seq"], json!(1));
    assert_eq!(lines[0]["kind"], json!("bus/created"));
    assert_eq!(lines[0]["data"], json!({"version": 1}));
    for (i, line) in lines.iter().enumerate() {
        assert_eq!(line["seq"], json!(i as u64 + 1));
        let ts = line["ts"].as_str().unwrap();
        assert!(ts.ends_with('Z') && ts.contains('T'), "RFC3339 ts: {ts}");
        assert!(line["actor"].is_string());
    }
    assert_eq!(lines[1]["kind"], json!("peer/state"));
    assert_eq!(lines[1]["actor"], json!("alice"));
    assert_eq!(lines[1]["data"]["peer"], json!("alice"));
    assert_eq!(lines[1]["data"]["status"], json!("working"));
    assert_eq!(lines[1]["data"]["online"], json!(true));
    assert_eq!(lines[3]["data"]["name"], json!("Alice"));
    assert_eq!(lines[3]["data"]["status"], json!("done"));
    drop(dir);
}

#[test]
fn publish_state_maps_every_canonical_agent_state_to_a_peer_status() {
    let states = [
        AgentState::Starting,
        AgentState::Working,
        AgentState::WaitingApproval,
        AgentState::WaitingInput,
        AgentState::Paused,
        AgentState::Blocked,
        AgentState::Idle,
        AgentState::Done,
        AgentState::Failed,
        AgentState::Stopped,
        AgentState::Offline,
        AgentState::Unknown,
    ];
    let (dir, bus) = temp_bus("canonical-states");
    for (i, state) in states.iter().enumerate() {
        let peer = format!("peer-{i}");
        let status = PeerStatus::from(*state);
        let published = bus.publish_state(&peer_state(&peer, status)).unwrap();
        assert_eq!(published.status, status, "{state:?}");
        assert_eq!(published.online, state.is_online(), "{state:?}");
        assert_eq!(published.online, status.is_online(), "{state:?}");
    }
    // Unknown is never published as an online idle peer.
    let unknown = bus.peer("peer-11").unwrap();
    assert_eq!(unknown.status, PeerStatus::Offline);
    assert!(!unknown.online);
    assert!(!unknown.is_live(now_ms_rough(), DEFAULT_LEASE_MS));

    // Replaying the log from disk preserves every status and the online flag.
    let reopened = Bus::open(dir.path().join("bus")).unwrap();
    for (i, state) in states.iter().enumerate() {
        let peer = reopened.peer(&format!("peer-{i}")).expect("peer persisted");
        assert_eq!(peer.status, PeerStatus::from(*state), "{state:?}");
        assert_eq!(peer.online, state.is_online(), "{state:?}");
    }
}

// ---------------------------------------------------------------------------
// 3. Heartbeat and remove_peer
// ---------------------------------------------------------------------------

#[test]
fn heartbeat_and_remove_peer() {
    let (dir, bus) = temp_bus("heartbeat");
    assert!(matches!(bus.heartbeat("ghost", 1000), Err(BusError::NotFound(_))));
    assert!(matches!(bus.remove_peer("ghost"), Err(BusError::NotFound(_))));
    assert!(matches!(bus.heartbeat("", 1000), Err(BusError::Invalid(_))));
    assert!(matches!(bus.remove_peer("bad\nid"), Err(BusError::Invalid(_))));
    assert!(!bus.dir().join("bus.jsonl").exists(), "failed mutations write nothing");

    let mut st = peer_state("alice", PeerStatus::Working);
    st.updated_ms = 5000;
    let published = bus.publish_state(&st).unwrap();
    assert_eq!(published.updated_ms, 5000, "non-zero updated_ms is preserved");
    let base = published.last_seen_ms;
    let len0 = bus_lines(&bus).len();
    assert_eq!(len0, 2);

    // Identical timestamp: nothing changes, nothing is appended.
    assert_eq!(bus.heartbeat("alice", base).unwrap(), published);
    assert_eq!(bus_lines(&bus).len(), len0, "no-op heartbeat writes nothing");

    // Heartbeat advances last_seen_ms and leaves status/updated_ms alone.
    let hb = bus.heartbeat("alice", base + 5000).unwrap();
    assert_eq!(hb.last_seen_ms, base + 5000);
    assert_eq!(hb.updated_ms, 5000);
    assert_eq!(hb.status, PeerStatus::Working);
    assert!(hb.online);
    assert_eq!(bus_lines(&bus).len(), len0 + 1, "advancing heartbeat appends peer/state");
    assert_eq!(bus_lines(&bus).last().unwrap()["kind"], json!("peer/state"));
    assert_eq!(bus.peer("alice").unwrap(), hb);

    // An older timestamp never moves last_seen backwards.
    assert_eq!(bus.heartbeat("alice", base + 1000).unwrap(), hb);
    assert_eq!(bus_lines(&bus).len(), len0 + 1, "stale heartbeat writes nothing");

    // now_ms == 0 means the bus clock.
    let hb_now = bus.heartbeat("alice", 0).unwrap();
    assert!(hb_now.last_seen_ms >= base, "bus clock");
    assert!(hb_now.online);

    // remove_peer marks offline and keeps the record.
    let latest = bus.peer("alice").unwrap();
    assert!(latest.online);
    let removed = bus.remove_peer("alice").unwrap();
    assert_eq!(removed.status, PeerStatus::Offline);
    assert!(!removed.online);
    assert!(removed.updated_ms >= latest.updated_ms);
    assert_eq!(removed.last_seen_ms, latest.last_seen_ms, "last_seen keeps the last time the peer was alive");
    assert_eq!(bus.peer("alice").unwrap(), removed);
    let len = bus_lines(&bus).len();
    assert_eq!(bus.remove_peer("alice").unwrap(), removed, "already offline -> no-op");
    assert_eq!(bus_lines(&bus).len(), len);

    // A heartbeat revives an offline peer.
    let revived_at = removed.last_seen_ms + 1000;
    let revived = bus.heartbeat("alice", revived_at).unwrap();
    assert!(revived.online);
    assert_eq!(revived.status, PeerStatus::Idle);
    assert_eq!(revived.last_seen_ms, revived_at);
    assert_eq!(revived.updated_ms, revived_at);
    assert_eq!(bus.peer("alice").unwrap(), revived);

    // Publishing status Offline also marks the peer offline.
    let bob = bus.publish_state(&peer_state("bob", PeerStatus::Offline)).unwrap();
    assert!(!bob.online);
    assert_eq!(bob.status, PeerStatus::Offline);
    assert_eq!(bus.remove_peer("bob").unwrap(), bob, "already offline");
    drop(dir);
}

// ---------------------------------------------------------------------------
// 3b. Lease expiry: expire_stale
// ---------------------------------------------------------------------------

/// Seed a bus log directly with a `bus/created` marker followed by one
/// `peer/state` event per state, preserving exact timestamps.
fn seed_peer_states(bus: &Bus, states: &[PeerState]) {
    let mut log = String::new();
    let created = json!({"seq": 1, "ts": "2026-01-01T00:00:00Z", "actor": "bus", "kind": "bus/created", "data": {"version": 1}});
    log.push_str(&serde_json::to_string(&created).unwrap());
    log.push('\n');
    for (i, state) in states.iter().enumerate() {
        let event = json!({
            "seq": i as u64 + 2,
            "ts": "2026-01-01T00:00:00Z",
            "actor": state.peer,
            "kind": "peer/state",
            "data": state,
        });
        log.push_str(&serde_json::to_string(&event).unwrap());
        log.push('\n');
    }
    std::fs::write(bus.dir().join("bus.jsonl"), log).unwrap();
}

#[test]
fn expire_stale_expires_only_stale_online_peers_once() {
    // Empty bus: nothing expired, nothing written.
    let (empty_dir, empty_bus) = temp_bus("expire-empty");
    assert!(empty_bus.expire_stale(1_000_000, DEFAULT_LEASE_MS).unwrap().is_empty());
    assert!(!empty_bus.dir().join("bus.jsonl").exists(), "expiring nothing writes nothing");
    drop(empty_dir);

    let (dir, bus) = temp_bus("expire");
    let now = 1_000_000u64;
    let ttl = DEFAULT_LEASE_MS;

    let mut fresh = peer_state("fresh", PeerStatus::Working);
    fresh.online = true;
    fresh.updated_ms = now - 10;
    fresh.last_seen_ms = now - 10;

    // Exactly at the ttl boundary is still live.
    let mut edge = peer_state("edge", PeerStatus::Idle);
    edge.online = true;
    edge.updated_ms = now - ttl;
    edge.last_seen_ms = now - ttl;

    // One ms past the ttl is stale; all other fields must survive expiry.
    let mut stale = peer_state("stale", PeerStatus::Working);
    stale.online = true;
    stale.updated_ms = 123;
    stale.last_seen_ms = now - ttl - 1;
    stale.current_task = Some("doomed work".into());
    stale.progress = Some(Progress { done: 1, total: 2, step: Some("step".into()) });
    stale.operation = Some(Operation { tool: "bash".into(), summary: "ls".into(), resource: Some("src".into()), since_ms: 50 });
    stale.tasks = vec![BusTask { id: "T-1".into(), title: "task".into(), status: "in_progress".into(), owner: Some("stale".into()), updated_ms: 60 }];
    stale.usage = Some(UsageSummary { tokens_in: 1, tokens_out: 2, cost_cny: Some(0.5) });

    // Already offline: never returned or rewritten.
    let mut offline = peer_state("offline", PeerStatus::Offline);
    offline.online = false;
    offline.updated_ms = 1;
    offline.last_seen_ms = 1;

    // Zero last_seen_ms falls back to updated_ms.
    let mut fallback = peer_state("fallback", PeerStatus::Idle);
    fallback.online = true;
    fallback.last_seen_ms = 0;
    fallback.updated_ms = now - 5;

    // Both timestamps zero: never live, so it expires.
    let mut zero = peer_state("zero", PeerStatus::Idle);
    zero.online = true;
    zero.last_seen_ms = 0;
    zero.updated_ms = 0;

    seed_peer_states(&bus, &[fresh.clone(), edge.clone(), stale.clone(), offline.clone(), fallback.clone(), zero.clone()]);
    let seeded_lines = bus_line_count(&bus);
    assert_eq!(seeded_lines, 7);

    let expired = bus.expire_stale(now, ttl).unwrap();
    assert_eq!(expired, vec!["stale".to_string(), "zero".to_string()]);
    assert_eq!(bus_line_count(&bus), seeded_lines + 2, "one peer/state event per expired peer");

    let snap = bus.snapshot().unwrap();
    let got_stale = snap.peers.get("stale").unwrap();
    assert_eq!(got_stale.status, PeerStatus::Offline);
    assert!(!got_stale.online);
    assert_eq!(got_stale.updated_ms, now);
    assert_eq!(got_stale.last_seen_ms, stale.last_seen_ms, "last_seen_ms is preserved");
    assert_eq!(got_stale.peer, stale.peer);
    assert_eq!(got_stale.provider, stale.provider);
    assert_eq!(got_stale.name, stale.name);
    assert_eq!(got_stale.current_task, stale.current_task);
    assert_eq!(got_stale.progress, stale.progress);
    assert_eq!(got_stale.operation, stale.operation);
    assert_eq!(got_stale.tasks, stale.tasks);
    assert_eq!(got_stale.usage, stale.usage);

    let got_zero = snap.peers.get("zero").unwrap();
    assert_eq!(got_zero.status, PeerStatus::Offline);
    assert!(!got_zero.online);
    assert_eq!(got_zero.updated_ms, now);
    assert_eq!(got_zero.last_seen_ms, 0);

    // Live and already-offline peers are untouched.
    assert_eq!(snap.peers.get("fresh"), Some(&fresh));
    assert_eq!(snap.peers.get("edge"), Some(&edge));
    assert_eq!(snap.peers.get("fallback"), Some(&fallback));
    assert_eq!(snap.peers.get("offline"), Some(&offline));

    // Idempotent: a second call with the same arguments changes nothing.
    assert!(bus.expire_stale(now, ttl).unwrap().is_empty());
    assert_eq!(bus_line_count(&bus), seeded_lines + 2);
    assert_eq!(bus.snapshot().unwrap(), snap);

    // An expired peer can still be revived by a heartbeat.
    let revived = bus.heartbeat("stale", now + 10).unwrap();
    assert!(revived.online);
    assert_eq!(revived.status, PeerStatus::Idle);
    assert_eq!(revived.last_seen_ms, now + 10);
    drop(dir);
}

// ---------------------------------------------------------------------------
// 4. Transcripts: global seq, append/read since + limit, roles, truncation
// ---------------------------------------------------------------------------

#[test]
fn transcript_append_read_since_limit_and_roles() {
    let (dir, bus) = temp_bus("transcript");
    let before = now_ms_rough();

    // Input seq/peer/ts are normalized; roles are preserved.
    let inputs = vec![
        TranscriptEntry { seq: 99, peer: "ignored".into(), ts_ms: 0, role: TranscriptRole::User, text: "hello".into(), tool: None },
        TranscriptEntry { seq: 42, peer: String::new(), ts_ms: 1234, role: TranscriptRole::Assistant, text: "hi".into(), tool: None },
    ];
    let got = bus.append_transcript("alice", &inputs).unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].seq, 1);
    assert_eq!(got[1].seq, 2);
    assert_eq!(got[0].peer, "alice");
    assert_eq!(got[1].peer, "alice");
    assert!(got[0].ts_ms >= before, "zero ts_ms is filled from the bus clock");
    assert_eq!(got[1].ts_ms, 1234);
    assert_eq!(got[0].role, TranscriptRole::User);
    assert_eq!(got[1].role, TranscriptRole::Assistant);

    // Sequence numbers are global across peers.
    let bob_inputs = vec![
        TranscriptEntry { role: TranscriptRole::ToolCall, text: "run cargo".into(), tool: Some("  bash  ".into()), ..Default::default() },
        TranscriptEntry { role: TranscriptRole::Reasoning, text: "thinking".into(), ..Default::default() },
    ];
    let bob = bus.append_transcript("bob", &bob_inputs).unwrap();
    assert_eq!(bob.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3, 4]);
    assert!(bob.iter().all(|e| e.peer == "bob"));
    assert_eq!(bob[0].tool.as_deref(), Some("bash"), "tool is trimmed");
    assert_eq!(bob[1].tool, None);
    assert!(bob[0].ts_ms >= before);

    let alice2 = bus.append_transcript("alice", &[entry(TranscriptRole::ToolResult, "ok"), entry(TranscriptRole::Notice, "done")]).unwrap();
    assert_eq!(alice2.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![5, 6]);
    assert_eq!(bus.snapshot().unwrap().next_transcript_seq, 7);

    // Read with since + limit.
    let a = bus.transcript("alice", 0, 10);
    assert_eq!(a.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2, 5, 6]);
    assert_eq!(a[0], got[0]);
    assert_eq!(a[1], got[1]);
    assert_eq!(bus.transcript("alice", 2, 10).iter().map(|e| e.seq).collect::<Vec<_>>(), vec![5, 6]);
    assert_eq!(bus.transcript("alice", 0, 2).iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2]);
    assert!(bus.transcript("alice", 0, 0).is_empty());
    assert!(bus.transcript("alice", 6, 10).is_empty());
    assert_eq!(bus.transcript("bob", 0, 10).iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3, 4]);

    // "*" merges every peer in global sequence order.
    assert_eq!(bus.transcript("*", 0, 10).iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(bus.transcript("*", 2, 2).iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3, 4]);
    assert!(bus.transcript("nobody", 0, 10).is_empty());
    assert!(bus.transcript("bad\npeer", 0, 10).is_empty());

    // Empty batch is a no-op.
    let len = bus_lines(&bus).len();
    assert!(bus.append_transcript("alice", &[]).unwrap().is_empty());
    assert_eq!(bus_lines(&bus).len(), len);

    // Peer id validation still applies.
    assert!(matches!(bus.append_transcript("", &[entry(TranscriptRole::User, "x")]), Err(BusError::Invalid(_))));
    assert!(matches!(bus.append_transcript("a\nb", &[entry(TranscriptRole::User, "x")]), Err(BusError::Invalid(_))));
    assert!(matches!(bus.append_transcript("*", &[entry(TranscriptRole::User, "x")]), Err(BusError::Invalid(_))));
    assert_eq!(bus_lines(&bus).len(), len, "rejected appends write nothing");

    // JSON log carries the entries with their assigned seqs.
    let lines = bus_lines(&bus);
    assert_eq!(lines.len(), 4, "bus/created + 3 transcript events");
    assert_eq!(lines[0]["kind"], json!("bus/created"));
    assert_eq!(lines[1]["kind"], json!("peer/transcript"));
    assert_eq!(lines[1]["actor"], json!("alice"));
    assert_eq!(lines[1]["data"]["peer"], json!("alice"));
    assert_eq!(lines[1]["data"]["entries"][0]["seq"], json!(1));
    assert_eq!(lines[1]["data"]["entries"][0]["role"], json!("user"));
    assert_eq!(lines[1]["data"]["entries"][0]["peer"], json!("alice"));
    assert_eq!(lines[2]["data"]["entries"][0]["tool"], json!("bash"));
    assert_eq!(lines[2]["data"]["entries"][0]["role"], json!("tool_call"));
    assert_eq!(lines[2]["data"]["entries"][1]["role"], json!("reasoning"));
    assert_eq!(lines[3]["data"]["entries"][1]["role"], json!("notice"));
    drop(dir);
}

#[test]
fn transcript_text_truncates_with_ellipsis_and_tools_are_capped() {
    let (dir, bus) = temp_bus("truncate");
    let exact = "x".repeat(MAX_TRANSCRIPT_TEXT_BYTES);
    let over = format!("{exact}y");
    let wide = "汉".repeat(MAX_TRANSCRIPT_TEXT_BYTES / 3 + 10);
    assert!(wide.len() > MAX_TRANSCRIPT_TEXT_BYTES);
    let long_tool = "t".repeat(MAX_TOOL_NAME_CHARS + 20);
    let inputs = vec![
        TranscriptEntry { role: TranscriptRole::Assistant, text: exact.clone(), ..Default::default() },
        TranscriptEntry { role: TranscriptRole::Assistant, text: over, tool: Some(long_tool), ..Default::default() },
        TranscriptEntry { role: TranscriptRole::ToolResult, text: wide, tool: Some("   ".into()), ..Default::default() },
    ];
    let got = bus.append_transcript("alice", &inputs).unwrap();
    assert_eq!(got[0].text, exact, "text at the limit is untouched");
    assert_eq!(got[0].text.len(), MAX_TRANSCRIPT_TEXT_BYTES);

    assert_eq!(got[1].text.len(), MAX_TRANSCRIPT_TEXT_BYTES);
    assert!(got[1].text.ends_with('…'));
    let prefix = got[1].text.strip_suffix('…').unwrap();
    assert_eq!(prefix.len(), MAX_TRANSCRIPT_TEXT_BYTES - '…'.len_utf8());
    assert!(prefix.bytes().all(|b| b == b'x'), "cut on a char boundary");
    assert_eq!(got[1].tool.as_deref().map(|t| t.chars().count()), Some(MAX_TOOL_NAME_CHARS));

    assert!(got[2].text.len() <= MAX_TRANSCRIPT_TEXT_BYTES);
    assert!(got[2].text.ends_with('…'));
    let prefix = got[2].text.strip_suffix('…').unwrap();
    assert_eq!(prefix.len() % '汉'.len_utf8(), 0, "multi-byte text is cut on a char boundary");
    assert!(prefix.chars().all(|c| c == '汉'));
    assert_eq!(got[2].tool, None, "blank tool becomes None");

    // Persisted (replayed) entries are the truncated ones.
    assert_eq!(bus.transcript("alice", 0, 10), got);
    drop(dir);
}

// ---------------------------------------------------------------------------
// 5. Messages: send / inbox / mark_read
// ---------------------------------------------------------------------------

#[test]
fn send_inbox_and_mark_read() {
    let (dir, bus) = temp_bus("messages");
    let before = now_ms_rough();

    let m1 = bus.send(message("a", "b", "hi")).unwrap();
    assert_eq!(m1.id, "M-1");
    assert_eq!((m1.from.as_str(), m1.to.as_str(), m1.text.as_str(), m1.kind.as_str()), ("a", "b", "hi", "note"));
    assert!(m1.ts_ms >= before);

    let m2 = bus.send(message("a", "   ", "all")).unwrap();
    assert_eq!((m2.id.as_str(), m2.to.as_str()), ("M-2", "*"), "blank `to` broadcasts");
    let m3 = bus.send(message("b", "a", "yo")).unwrap();
    assert_eq!(m3.id, "M-3");
    let m4 = bus.send(message("c", "*", "news")).unwrap();
    assert_eq!(m4.id, "M-4");
    let m5 = bus.send(message("b", "*", "bcast")).unwrap();
    assert_eq!(m5.id, "M-5");

    let ids = |peer: &str| -> Vec<String> { bus.inbox(peer).into_iter().map(|m| m.id).collect() };
    assert_eq!(ids("b"), vec!["M-1", "M-2", "M-4"], "direct + broadcasts, own messages excluded");
    assert_eq!(ids("a"), vec!["M-3", "M-4", "M-5"], "own broadcast M-2 excluded");
    assert_eq!(ids("c"), vec!["M-2", "M-5"]);
    assert_eq!(ids("nobody"), vec!["M-2", "M-4", "M-5"], "any unknown peer sees the broadcasts");

    // mark_read advances the cursor; M-1 + M-2 are now read.
    let lines_before = bus_lines(&bus).len();
    bus.mark_read("b", "M-2").unwrap();
    assert_eq!(ids("b"), vec!["M-4"]);
    assert_eq!(bus_lines(&bus).len(), lines_before + 1, "mark_read appends peer/message_read");
    let read_line = bus_lines(&bus).into_iter().rev().find(|l| l["kind"] == json!("peer/message_read")).unwrap();
    assert_eq!(read_line["actor"], json!("b"));
    assert_eq!(read_line["data"], json!({"peer": "b", "cursor": 2}));

    // Rewinding (or repeating) is a no-op.
    bus.mark_read("b", "M-1").unwrap();
    bus.mark_read("b", "M-2").unwrap();
    assert_eq!(bus_lines(&bus).len(), lines_before + 1, "non-advancing mark_read writes nothing");
    assert_eq!(ids("b"), vec!["M-4"]);

    bus.mark_read("b", "M-4").unwrap();
    assert!(ids("b").is_empty());

    // A message sent after the cursor shows up again.
    let m6 = bus.send(message("a", "b", "after")).unwrap();
    assert_eq!(m6.id, "M-6");
    assert_eq!(ids("b"), vec!["M-6"]);

    // Future ids are clamped to the highest message number.
    bus.mark_read("b", "M-999").unwrap();
    assert!(ids("b").is_empty());
    let m7 = bus.send(message("a", "b", "again")).unwrap();
    assert_eq!(m7.id, "M-7");
    assert_eq!(ids("b"), vec!["M-7"]);

    // Unknown peers can read too; broadcasts from everyone else are unread.
    let m8 = bus.send(message("c", "*", "broadcast-8")).unwrap();
    assert_eq!(m8.id, "M-8");
    assert_eq!(ids("zed"), vec!["M-2", "M-4", "M-5", "M-8"]);
    bus.mark_read("zed", "M-5").unwrap();
    assert_eq!(ids("zed"), vec!["M-8"]);

    // Invalid input is rejected without writing.
    let lines = bus_lines(&bus).len();
    assert!(matches!(bus.mark_read("b", "nope"), Err(BusError::Invalid(_))));
    assert!(matches!(bus.mark_read("b", "M-"), Err(BusError::Invalid(_))));
    assert!(matches!(bus.mark_read("b", "m-1"), Err(BusError::Invalid(_))));
    assert!(matches!(bus.mark_read("b", ""), Err(BusError::Invalid(_))));
    assert!(matches!(bus.mark_read("", "M-1"), Err(BusError::Invalid(_))));
    assert!(matches!(bus.mark_read("bad\nid", "M-1"), Err(BusError::Invalid(_))));
    assert_eq!(bus_lines(&bus).len(), lines, "rejected mark_read writes nothing");

    // An explicit input id is ignored; the bus assigns the next one.
    let mut with_id = message("a", "b", "explicit");
    with_id.id = "M-999".into();
    with_id.kind = "question".into();
    with_id.ts_ms = 1234;
    let sent = bus.send(with_id).unwrap();
    assert_eq!(sent.id, "M-9");
    assert_eq!(sent.kind, "question");
    assert_eq!(sent.ts_ms, 1234);
    assert_eq!(ids("b"), vec!["M-7", "M-8", "M-9"], "M-8 is a broadcast so b receives it too");

    // Message JSON shape in the log.
    let lines = bus_lines(&bus);
    assert_eq!(lines[0]["kind"], json!("bus/created"));
    assert_eq!(lines[1]["kind"], json!("peer/message"));
    assert_eq!(lines[1]["actor"], json!("a"));
    assert_eq!(lines[1]["data"]["id"], json!("M-1"));
    assert_eq!(lines[1]["data"]["from"], json!("a"));
    assert_eq!(lines[1]["data"]["to"], json!("b"));
    assert_eq!(lines[1]["data"]["text"], json!("hi"));
    assert_eq!(lines[1]["data"]["kind"], json!("note"));
    assert_eq!(lines[1]["data"]["ts_ms"], json!(m1.ts_ms));
    assert_eq!(lines[2]["data"]["to"], json!("*"));
    let last = lines.last().unwrap();
    assert_eq!(last["data"]["id"], json!("M-9"));
    assert_eq!(last["data"]["kind"], json!("question"));
    assert_eq!(last["data"]["ts_ms"], json!(1234));
    drop(dir);
}

#[test]
fn message_validation_rejects_bad_input_without_writing() {
    let (dir, bus) = temp_bus("msg-validate");
    let too_long = "x".repeat(MAX_MESSAGE_BYTES + 1);
    let long_peer = "p".repeat(MAX_PEER_ID_CHARS + 1);
    let long_kind = "k".repeat(MAX_MESSAGE_KIND_CHARS + 1);

    // Failed sends on a fresh bus do not create the log or bus/created.
    assert!(matches!(bus.send(message("a", "b", "   ")), Err(BusError::Invalid(_))));
    assert!(matches!(bus.send(message("a", "b", "\n\t ")), Err(BusError::Invalid(_))));
    assert!(matches!(bus.send(message("a", "b", &too_long)), Err(BusError::Invalid(_))));
    assert!(matches!(bus.send(message("", "b", "hi")), Err(BusError::Invalid(_))));
    assert!(matches!(bus.send(message("*", "b", "hi")), Err(BusError::Invalid(_))));
    assert!(matches!(bus.send(message(&long_peer, "b", "hi")), Err(BusError::Invalid(_))));
    assert!(matches!(bus.send(message("a\tb", "b", "hi")), Err(BusError::Invalid(_))));
    assert!(matches!(bus.send(message("a", "bad\nid", "hi")), Err(BusError::Invalid(_))));
    assert!(matches!(bus.send(message("a", &long_peer, "hi")), Err(BusError::Invalid(_))));
    let mut bad_kind = message("a", "b", "hi");
    bad_kind.kind = long_kind;
    assert!(matches!(bus.send(bad_kind), Err(BusError::Invalid(_))));
    let mut ctrl_kind = message("a", "b", "hi");
    ctrl_kind.kind = "a\tb".into();
    assert!(matches!(bus.send(ctrl_kind), Err(BusError::Invalid(_))));
    assert!(!bus.dir().join("bus.jsonl").exists(), "failed sends write nothing");

    // Boundary: exactly 8 KiB is accepted; bad input after a success leaves the log untouched.
    let ok = bus.send(message("a", "b", &"m".repeat(MAX_MESSAGE_BYTES))).unwrap();
    assert_eq!(ok.id, "M-1");
    let lines = bus_lines(&bus).len();
    assert!(matches!(bus.send(message("a", "b", &too_long)), Err(BusError::Invalid(_))));
    assert!(matches!(bus.send(message("a", "", "")), Err(BusError::Invalid(_))));
    assert_eq!(bus_lines(&bus).len(), lines, "rejected sends write nothing");

    // Peer id boundary: 200 chars is accepted.
    let max_peer = "p".repeat(MAX_PEER_ID_CHARS);
    let ok = bus.send(message(&max_peer, "*", "from max id")).unwrap();
    assert_eq!(ok.from, max_peer);
    assert_eq!(ok.id, "M-2");

    // A custom kind and explicit ts are kept; blank `to` broadcasts.
    let mut custom = message("a", "  ", "custom");
    custom.kind = "question".into();
    custom.ts_ms = 4321;
    let sent = bus.send(custom).unwrap();
    assert_eq!(sent.id, "M-3");
    assert_eq!(sent.to, "*");
    assert_eq!(sent.kind, "question");
    assert_eq!(sent.ts_ms, 4321);

    // kind "   " falls back to "note"; id input is always overwritten.
    let mut blank_kind = message("a", "b", "blank kind");
    blank_kind.kind = "   ".into();
    blank_kind.id = "M-77".into();
    let sent = bus.send(blank_kind).unwrap();
    assert_eq!(sent.id, "M-4");
    assert_eq!(sent.kind, "note");
    drop(dir);
}

// ---------------------------------------------------------------------------
// 6. Handoffs
// ---------------------------------------------------------------------------

#[test]
fn handoff_assigns_id_delivers_message_and_caps_recent() {
    let (dir, bus) = temp_bus("handoff");
    let before = now_ms_rough();
    let mut h = handoff("alice", "bob", "  Ship bus  ", "  Handoff summary  ");
    h.files = vec![" src/lib.rs ".into(), "crates/tea-bus/Cargo.toml".into()];
    h.budget_tokens = Some(40_000);
    h.policy = Some(" read-only ".into());
    for i in 0..60u64 {
        h.recent.push(TranscriptEntry {
            seq: i + 1,
            peer: if i % 2 == 0 { "alice".into() } else { "bob".into() },
            ts_ms: 1000 + i,
            role: TranscriptRole::Assistant,
            text: format!("entry-{i}"),
            tool: None,
        });
    }
    // 61st entry: blank peer, zero ts, oversized text and tool.
    h.recent.push(TranscriptEntry {
        seq: 0,
        peer: String::new(),
        ts_ms: 0,
        role: TranscriptRole::ToolResult,
        text: "z".repeat(MAX_TRANSCRIPT_TEXT_BYTES + 10),
        tool: Some("  bash  ".into()),
    });

    let stored = bus.handoff(h).unwrap();
    assert_eq!(stored.id, "H-1");
    assert_eq!(stored.from, "alice");
    assert_eq!(stored.to, "bob");
    assert_eq!(stored.task, "Ship bus");
    assert_eq!(stored.summary, "Handoff summary");
    assert_eq!(stored.files, vec!["src/lib.rs".to_string(), "crates/tea-bus/Cargo.toml".to_string()]);
    assert_eq!(stored.budget_tokens, Some(40_000));
    assert_eq!(stored.policy.as_deref(), Some("read-only"));
    assert!(stored.ts_ms >= before);

    // recent: the most recent 50 of the 61 inputs survive.
    assert_eq!(stored.recent.len(), MAX_HANDOFF_RECENT);
    assert_eq!(stored.recent[0].text, "entry-11");
    assert_eq!(stored.recent[0].seq, 12, "already-assigned seq values are preserved");
    assert_eq!(stored.recent[48].text, "entry-59");
    let last = stored.recent.last().unwrap();
    assert_eq!(last.seq, 0);
    assert_eq!(last.peer, "alice", "blank entry peer defaults to the sender");
    assert!(last.ts_ms >= before, "zero ts_ms is filled from the bus clock");
    assert_eq!(last.role, TranscriptRole::ToolResult);
    assert_eq!(last.text.len(), MAX_TRANSCRIPT_TEXT_BYTES);
    assert!(last.text.ends_with('…'));
    assert_eq!(last.tool.as_deref(), Some("bash"));

    // The handoff is delivered to the target inbox as a handoff message.
    let inbox = bus.inbox("bob");
    assert_eq!(inbox.len(), 1);
    let msg = &inbox[0];
    assert_eq!(msg.id, "M-1");
    assert_eq!(msg.from, "alice");
    assert_eq!(msg.to, "bob");
    assert_eq!(msg.kind, "handoff");
    assert_eq!(msg.ts_ms, stored.ts_ms);
    assert_eq!(msg.text, "handoff H-1: Ship bus\nHandoff summary");
    assert!(bus.inbox("alice").is_empty(), "sender does not receive its own handoff");

    assert_eq!(bus.handoffs_to("bob"), vec![stored.clone()]);
    assert_eq!(bus.handoffs_to(" bob "), vec![stored.clone()]);
    assert!(bus.handoffs_to("alice").is_empty());
    assert!(bus.handoffs_to("carol").is_empty());

    // A second handoff (no recent entries) gets H-2 and M-2.
    let second = bus.handoff(handoff("bob", "alice", "Review bus", "Please review")).unwrap();
    assert_eq!(second.id, "H-2");
    assert!(second.recent.is_empty());
    assert_eq!(second.budget_tokens, None);
    assert_eq!(second.policy, None);
    assert_eq!(bus.handoffs_to("alice"), vec![second.clone()]);
    assert_eq!(bus.handoffs_to("bob"), vec![stored.clone()]);
    assert_eq!(bus.inbox("alice").iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["M-2"]);
    assert_eq!(bus.inbox("bob").iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["M-1"]);
    let snap = bus.snapshot().unwrap();
    assert_eq!(snap.handoffs, vec![stored, second]);
    assert_eq!(snap.messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["M-1", "M-2"]);

    // Event order per handoff: inbox message first, then the handoff record.
    let lines = bus_lines(&bus);
    assert_eq!(
        lines.iter().map(|l| l["kind"].as_str().unwrap()).collect::<Vec<_>>(),
        vec!["bus/created", "peer/message", "peer/handoff", "peer/message", "peer/handoff"]
    );
    assert_eq!(lines[1]["actor"], json!("alice"));
    assert_eq!(lines[1]["data"]["kind"], json!("handoff"));
    assert_eq!(lines[2]["actor"], json!("alice"));
    assert_eq!(lines[2]["data"]["id"], json!("H-1"));
    assert_eq!(lines[2]["data"]["recent"].as_array().unwrap().len(), MAX_HANDOFF_RECENT);
    assert_eq!(lines[4]["data"]["id"], json!("H-2"));
    drop(dir);
}

#[test]
fn handoff_validation_rejects_bad_input_without_writing() {
    let (dir, bus) = temp_bus("handoff-validate");
    let bad = |h: Handoff| {
        let before = bus_line_count(&bus);
        let result = bus.handoff(h);
        assert!(matches!(result, Err(BusError::Invalid(_))), "expected Invalid, got {result:?}");
        assert_eq!(bus_line_count(&bus), before, "rejected handoff must not write");
    };
    bad(handoff("", "b", "task", "summary"));
    bad(handoff("*", "b", "task", "summary"));
    bad(handoff("a\nb", "b", "task", "summary"));
    bad(handoff("a", "", "task", "summary"));
    bad(handoff("a", "   ", "task", "summary"));
    bad(handoff("a", "*", "task", "summary"));
    bad(handoff("a", "bad\nid", "task", "summary"));
    bad(handoff("a", "b", "   ", "summary"));
    bad(handoff("a", "b", &"t".repeat(MAX_HANDOFF_TASK_CHARS + 1), "summary"));
    bad(handoff("a", "b", "task", "   "));
    bad(handoff("a", "b", "task", &"s".repeat(MAX_HANDOFF_SUMMARY_BYTES + 1)));

    let mut too_many_files = handoff("a", "b", "task", "summary");
    too_many_files.files = vec!["f".into(); MAX_HANDOFF_FILES + 1];
    bad(too_many_files);
    let mut blank_file = handoff("a", "b", "task", "summary");
    blank_file.files = vec!["  ".into()];
    bad(blank_file);
    let mut long_file = handoff("a", "b", "task", "summary");
    long_file.files = vec!["f".repeat(MAX_HANDOFF_FILE_CHARS + 1)];
    bad(long_file);
    let mut long_policy = handoff("a", "b", "task", "summary");
    long_policy.policy = Some("p".repeat(MAX_POLICY_CHARS + 1));
    bad(long_policy);
    let mut bad_recent = handoff("a", "b", "task", "summary");
    bad_recent.recent = vec![TranscriptEntry { peer: "bad\npeer".into(), ..Default::default() }];
    bad(bad_recent);

    assert!(!bus.dir().join("bus.jsonl").exists(), "rejected handoffs write nothing");
    assert!(bus.inbox("b").is_empty());

    // Boundary: 50 recent entries are kept as-is; a 16 KiB summary is accepted
    // while the delivered message text is still capped to 8 KiB.
    let mut ok = handoff("a", "b", &"t".repeat(MAX_HANDOFF_TASK_CHARS), &"s".repeat(MAX_HANDOFF_SUMMARY_BYTES));
    ok.recent = (0..MAX_HANDOFF_RECENT as u64)
        .map(|i| TranscriptEntry { seq: i + 1, peer: "a".into(), ts_ms: 5, role: TranscriptRole::User, text: format!("r{i}"), tool: None })
        .collect();
    let stored = bus.handoff(ok).unwrap();
    assert_eq!(stored.id, "H-1");
    assert_eq!(stored.recent.len(), MAX_HANDOFF_RECENT);
    assert_eq!(stored.recent[0].seq, 1);
    assert_eq!(stored.recent[0].ts_ms, 5);
    let msg = &bus.inbox("b")[0];
    assert_eq!(msg.id, "M-1");
    assert_eq!(msg.kind, "handoff");
    assert_eq!(msg.text.len(), MAX_MESSAGE_BYTES);
    assert!(msg.text.ends_with('…'));

    // 51 recent entries keeps the newest 50.
    let mut over = handoff("a", "b", "task", "summary");
    over.recent = (0..MAX_HANDOFF_RECENT as u64 + 1)
        .map(|i| TranscriptEntry { seq: i + 1, peer: "a".into(), ts_ms: 5, role: TranscriptRole::User, text: format!("r{i}"), tool: None })
        .collect();
    let stored = bus.handoff(over).unwrap();
    assert_eq!(stored.id, "H-2");
    assert_eq!(stored.recent.len(), MAX_HANDOFF_RECENT);
    assert_eq!(stored.recent.first().unwrap().text, "r1");
    assert_eq!(stored.recent.last().unwrap().text, "r50");
    drop(dir);
}

// ---------------------------------------------------------------------------
// 7. Persistence: reopen, counters continue, tail_events, JSON snapshot
// ---------------------------------------------------------------------------

#[test]
fn reopen_persists_state_and_counters_continue() {
    let dir = TempDir::new("reopen");
    let path = dir.path().join("bus");
    let bus1 = Bus::open(&path).unwrap();
    bus1.publish_state(&peer_state("alice", PeerStatus::Working)).unwrap();
    let t12 = bus1.append_transcript("alice", &[entry(TranscriptRole::User, "q1"), entry(TranscriptRole::Assistant, "a1")]).unwrap();
    assert_eq!(t12.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2]);
    bus1.send(message("alice", "bob", "hi")).unwrap(); // M-1
    bus1.mark_read("bob", "M-1").unwrap();
    let h1 = bus1.handoff(handoff("alice", "bob", "task one", "summary one")).unwrap(); // H-1 + M-2
    assert_eq!(h1.id, "H-1");
    assert_eq!(bus1.inbox("bob").iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["M-2"]);
    let t3 = bus1.append_transcript("bob", &[entry(TranscriptRole::ToolCall, "run")]).unwrap();
    assert_eq!(t3[0].seq, 3);
    let snap_before = bus1.snapshot().unwrap();
    assert_eq!(snap_before.next_transcript_seq, 4);

    // A second handle (with no cached state) sees exactly the same projection.
    let bus2 = Bus::open(&path).unwrap();
    assert_eq!(bus2.dir(), path.as_path());
    assert_eq!(bus2.snapshot().unwrap(), snap_before);
    drop(bus1);

    // Counters resume from the replayed log.
    let t4 = bus2.append_transcript("bob", &[entry(TranscriptRole::ToolResult, "done")]).unwrap();
    assert_eq!(t4[0].seq, 4);
    let m3 = bus2.send(message("bob", "alice", "reply")).unwrap();
    assert_eq!(m3.id, "M-3");
    let h2 = bus2.handoff(handoff("bob", "alice", "task two", "summary two")).unwrap();
    assert_eq!(h2.id, "H-2");
    assert!(h2.ts_ms > 0);
    let m4 = bus2.inbox("alice").last().cloned().unwrap();
    assert_eq!(m4.id, "M-4");
    assert_eq!(m4.kind, "handoff");
    assert_eq!(bus2.snapshot().unwrap().next_transcript_seq, 5);
    assert_eq!(bus2.snapshot().unwrap().peers.len(), 1);

    // The persisted read cursor still hides M-1 for bob; only the handoff (M-2) is unread.
    assert_eq!(bus2.inbox("bob").iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["M-2"]);
    bus2.mark_read("bob", "M-2").unwrap();
    assert!(bus2.inbox("bob").is_empty());
    assert!(bus2.mark_read("bob", "M-2").is_ok(), "re-marking is a no-op");
    assert_eq!(bus2.inbox("alice").iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["M-3", "M-4"]);

    // tail_events sees every persisted envelope, in order, with pagination.
    let all = bus2.tail_events(0, 100).unwrap();
    assert_eq!(
        all.iter().map(|l| l["kind"].as_str().unwrap()).collect::<Vec<_>>(),
        vec![
            "bus/created",
            "peer/state",
            "peer/transcript",
            "peer/message",
            "peer/message_read",
            "peer/message",
            "peer/handoff",
            "peer/transcript",
            "peer/transcript",
            "peer/message",
            "peer/message",
            "peer/handoff",
            "peer/message_read",
        ]
    );
    assert_eq!(all.len(), 13);
    assert_eq!(all.iter().map(|l| l["seq"].as_u64().unwrap()).collect::<Vec<_>>(), (1..=13).collect::<Vec<u64>>());
    assert_eq!(bus2.tail_events(8, 100).unwrap(), all[8..].to_vec());
    assert_eq!(bus2.tail_events(0, 3).unwrap(), all[..3].to_vec());
    assert_eq!(bus2.tail_events(2, 2).unwrap(), vec![all[2].clone(), all[3].clone()]);
    assert!(bus2.tail_events(13, 10).unwrap().is_empty());
    assert!(bus2.tail_events(0, 0).unwrap().is_empty());

    // Snapshot JSON roundtrip.
    let snap = bus2.snapshot().unwrap();
    let json = serde_json::to_string(&snap).unwrap();
    let back: BusState = serde_json::from_str(&json).unwrap();
    assert_eq!(back, snap);
    let value: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["next_transcript_seq"], json!(5));
    assert_eq!(value["peers"]["alice"]["status"], json!("working"));
    assert_eq!(value["messages"][0]["id"], json!("M-1"));
    assert_eq!(value["handoffs"][0]["id"], json!("H-1"));
    assert_eq!(value["handoffs"][1]["id"], json!("H-2"));
    drop(dir);
}

#[test]
fn tail_events_envelope_shape() {
    let (dir, bus) = temp_bus("tail");
    bus.publish_state(&peer_state("alice", PeerStatus::Idle)).unwrap();
    bus.append_transcript("alice", &[entry(TranscriptRole::User, "hi")]).unwrap();
    bus.send(message("alice", "*", "hello")).unwrap();
    bus.handoff(handoff("alice", "bob", "task", "summary")).unwrap();
    let lines = bus_lines(&bus);
    assert_eq!(lines.len(), 6);
    assert_eq!(
        lines.iter().map(|l| l["kind"].as_str().unwrap()).collect::<Vec<_>>(),
        vec!["bus/created", "peer/state", "peer/transcript", "peer/message", "peer/message", "peer/handoff"]
    );
    for line in &lines {
        let obj = line.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["actor", "data", "kind", "seq", "ts"], "envelope keys");
        assert!(line["data"].is_object());
    }
    let all = bus.tail_events(0, 100).unwrap();
    assert_eq!(all, lines);
    assert_eq!(bus.tail_events(2, 2).unwrap(), vec![lines[2].clone(), lines[3].clone()]);
    assert_eq!(bus.tail_events(0, 1).unwrap(), vec![lines[0].clone()]);
    assert!(bus.tail_events(6, 10).unwrap().is_empty());
    drop(dir);
}

// ---------------------------------------------------------------------------
// 8. Torn last line / corrupt log handling
// ---------------------------------------------------------------------------

#[test]
fn replay_ignores_and_repairs_torn_last_line() {
    let (dir, bus) = temp_bus("torn");
    bus.publish_state(&peer_state("alice", PeerStatus::Working)).unwrap();
    bus.append_transcript("alice", &[entry(TranscriptRole::User, "before torn")]).unwrap();
    bus.send(message("alice", "bob", "before")).unwrap();
    let before = bus.snapshot().unwrap();
    assert_eq!(bus_lines(&bus).len(), 4);

    // Simulate a crashed writer: partial JSON line without trailing newline.
    let log = bus.dir().join("bus.jsonl");
    let torn = br#"{"seq":99,"ts":"2026-01-01T00:00:00Z","actor":"alice","kind":"peer/state","data":{"peer":"torn"#;
    OpenOptions::new().append(true).open(&log).unwrap().write_all(torn).unwrap();

    // Projection ignores the torn line and does not modify the file.
    let len_with_torn = std::fs::metadata(&log).unwrap().len();
    assert_eq!(bus.snapshot().unwrap(), before);
    let tail = bus.tail_events(0, 100).unwrap();
    assert_eq!(tail.len(), 4);
    assert_eq!(tail.last().unwrap()["seq"], json!(4));
    assert_eq!(std::fs::metadata(&log).unwrap().len(), len_with_torn);
    assert_eq!(Bus::open(bus.dir()).unwrap().snapshot().unwrap(), before);

    // The next writer truncates the torn tail under the lock and appends cleanly.
    let bob = bus.publish_state(&peer_state("bob", PeerStatus::Idle)).unwrap();
    assert_eq!(bob.peer, "bob");
    let snap = bus.snapshot().unwrap();
    assert_eq!(snap.peers.len(), 2);
    assert!(snap.peers.contains_key("bob"));
    let lines = bus_lines(&bus);
    assert_eq!(lines.len(), 5);
    assert_eq!(lines.iter().map(|l| l["seq"].as_u64().unwrap()).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5]);
    assert!(lines.iter().all(|l| l["seq"] != json!(99)));
    assert_eq!(lines[4]["kind"], json!("peer/state"));
    assert_eq!(lines[4]["data"]["peer"], json!("bob"));
    let raw = std::fs::read(&log).unwrap();
    assert_eq!(raw.last(), Some(&b'\n'));
    drop(dir);

    // A file containing only torn bytes behaves like an empty bus.
    let dir2 = TempDir::new("torn-only");
    let bus2_dir = dir2.path().join("bus");
    std::fs::create_dir_all(&bus2_dir).unwrap();
    std::fs::write(bus2_dir.join("bus.jsonl"), br#"{"seq":1,"ts""#).unwrap();
    let bus2 = Bus::open(&bus2_dir).unwrap();
    assert_eq!(bus2.snapshot().unwrap(), BusState::default());
    assert!(bus2.tail_events(0, 10).unwrap().is_empty());
    let m = bus2.send(message("a", "b", "fresh")).unwrap();
    assert_eq!(m.id, "M-1");
    let lines2 = bus_lines(&bus2);
    assert_eq!(lines2.len(), 2);
    assert_eq!(lines2[0]["kind"], json!("bus/created"));
    assert_eq!(lines2[1]["kind"], json!("peer/message"));
    assert_eq!(bus2.snapshot().unwrap().next_transcript_seq, 1);
}

#[test]
fn corrupt_complete_line_and_non_monotonic_seq_report_json_errors() {
    // Corrupt complete line in the middle of the log.
    let (dir, bus) = temp_bus("corrupt");
    bus.send(message("a", "b", "one")).unwrap();
    let log = bus.dir().join("bus.jsonl");
    OpenOptions::new().append(true).open(&log).unwrap().write_all(b"not json at all\n").unwrap();
    let len = std::fs::metadata(&log).unwrap().len();
    assert!(matches!(bus.snapshot(), Err(BusError::Json(_))));
    assert!(matches!(bus.tail_events(0, 10), Err(BusError::Json(_))));
    assert!(matches!(bus.send(message("a", "b", "two")), Err(BusError::Json(_))));
    assert!(matches!(bus.publish_state(&peer_state("a", PeerStatus::Idle)), Err(BusError::Json(_))));
    assert!(matches!(bus.handoff(handoff("a", "b", "t", "s")), Err(BusError::Json(_))));
    assert_eq!(std::fs::metadata(&log).unwrap().len(), len, "corrupt logs are never rewritten");
    // Best-effort readers degrade to empty results instead of panicking.
    assert!(bus.peers().is_empty());
    assert!(bus.peer("a").is_none());
    assert!(bus.inbox("b").is_empty());
    assert!(bus.transcript("*", 0, 10).is_empty());
    assert!(bus.handoffs_to("b").is_empty());
    drop(dir);

    // Non-monotonic sequence numbers are rejected during replay.
    let dir2 = TempDir::new("seq-gap");
    let bus_dir = dir2.path().join("bus");
    std::fs::create_dir_all(&bus_dir).unwrap();
    let log2 = bus_dir.join("bus.jsonl");
    let created = json!({"seq":1,"ts":"2026-01-01T00:00:00Z","actor":"bus","kind":"bus/created","data":{"version":1}});
    std::fs::write(&log2, format!("{created}\n{created}\n")).unwrap();
    let bus2 = Bus::open(&bus_dir).unwrap();
    match bus2.snapshot() {
        Err(BusError::Json(msg)) => assert!(msg.contains("expected seq 2"), "{msg}"),
        other => panic!("expected Json error, got {other:?}"),
    }
    // Unknown future event kinds are tolerated and still advance seq.
    std::fs::write(&log2, format!("{created}\n{}\n", json!({"seq":2,"ts":"t","actor":"x","kind":"future/thing","data":{}}))).unwrap();
    let snap = bus2.snapshot().unwrap();
    assert_eq!(snap, BusState::default());
    assert_eq!(bus2.tail_events(0, 10).unwrap().len(), 2);
    let msg = bus2.send(message("a", "*", "after future")).unwrap();
    assert_eq!(msg.id, "M-1");
    let lines = bus_lines(&bus2);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[2]["seq"], json!(3));
}

// ---------------------------------------------------------------------------
// 9. Peer state validation limits
// ---------------------------------------------------------------------------

#[test]
fn peer_state_validation_and_normalization_limits() {
    let (dir, bus) = temp_bus("state-limits");

    // A failed publish on a fresh bus writes nothing.
    assert!(matches!(bus.publish_state(&PeerState::default()), Err(BusError::Invalid(_))));
    assert!(!bus.dir().join("bus.jsonl").exists(), "rejected publish writes nothing");
    assert!(bus.peers().is_empty());

    // Peer id boundaries.
    let max_peer = "p".repeat(MAX_PEER_ID_CHARS);
    let ok = bus.publish_state(&PeerState { peer: format!("  {max_peer}  "), ..Default::default() }).unwrap();
    assert_eq!(ok.peer, max_peer);
    assert_eq!(ok.name, max_peer, "blank name falls back to the peer id");
    assert_eq!(ok.provider, "unknown");
    assert_eq!(ok.status, PeerStatus::Idle);
    assert!(ok.online);
    let before = bus_lines(&bus).len();
    for bad_peer in ["p".repeat(MAX_PEER_ID_CHARS + 1), "*".into(), "a\nb".into(), "   ".into()] {
        let result = bus.publish_state(&PeerState { peer: bad_peer.clone(), ..Default::default() });
        assert!(matches!(result, Err(BusError::Invalid(_))), "peer {bad_peer:?}");
    }
    assert_eq!(bus_lines(&bus).len(), before, "rejected publishes write nothing");
    assert!(bus.peer(&"p".repeat(MAX_PEER_ID_CHARS + 1)).is_none());

    // Task count boundary: 64 allowed, 65 rejected.
    let tasks = |n: usize| -> Vec<BusTask> {
        (0..n).map(|i| BusTask { id: format!("T-{i}"), title: format!("Task {i}"), status: "todo".into(), owner: None, updated_ms: 0 }).collect()
    };
    let max_tasks = bus.publish_state(&PeerState { peer: "t64".into(), tasks: tasks(MAX_TASKS_PER_STATE), ..Default::default() }).unwrap();
    assert_eq!(max_tasks.tasks.len(), MAX_TASKS_PER_STATE);
    assert!(max_tasks.tasks.iter().all(|t| t.updated_ms > 0), "zero task updated_ms filled");
    let over = bus.publish_state(&PeerState { peer: "t65".into(), tasks: tasks(MAX_TASKS_PER_STATE + 1), ..Default::default() });
    assert!(matches!(over, Err(BusError::Invalid(_))));
    assert!(bus.peer("t65").is_none());

    // Progress invariants.
    let bad_progress = PeerState { peer: "pg".into(), progress: Some(Progress { done: 3, total: 2, step: None }), ..Default::default() };
    assert!(matches!(bus.publish_state(&bad_progress), Err(BusError::Invalid(_))));
    let ok_progress = PeerState { peer: "pg".into(), progress: Some(Progress { done: 2, total: 2, step: Some("   ".into()) }), ..Default::default() };
    let got = bus.publish_state(&ok_progress).unwrap();
    assert_eq!(got.progress.as_ref().unwrap().done, 2);
    assert_eq!(got.progress.as_ref().unwrap().step, None, "blank step becomes None");
    let unknown_total = PeerState { peer: "pg2".into(), progress: Some(Progress { done: 3, total: 0, step: None }), ..Default::default() };
    assert_eq!(bus.publish_state(&unknown_total).unwrap().progress.unwrap().done, 3, "total 0 means unknown");

    // Usage cost must be finite and non-negative.
    for bad_cost in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let state = PeerState { peer: "u".into(), usage: Some(UsageSummary { tokens_in: 1, tokens_out: 2, cost_cny: Some(bad_cost) }), ..Default::default() };
        assert!(matches!(bus.publish_state(&state), Err(BusError::Invalid(_))), "cost {bad_cost} must be rejected");
    }
    assert!(bus.peer("u").is_none());
    let ok_usage = PeerState { peer: "u".into(), usage: Some(UsageSummary { tokens_in: 10, tokens_out: 20, cost_cny: Some(0.0) }), ..Default::default() };
    assert_eq!(bus.publish_state(&ok_usage).unwrap().usage.unwrap().tokens_out, 20);

    // current_task: exact 16 KiB allowed (after trim), over rejected, blank cleared.
    let max_task = "c".repeat(MAX_STATE_TEXT_BYTES);
    let ok_task = bus.publish_state(&PeerState { peer: "ct".into(), current_task: Some(max_task.clone()), ..Default::default() }).unwrap();
    assert_eq!(ok_task.current_task.as_deref().map(str::len), Some(MAX_STATE_TEXT_BYTES));
    let too_long = PeerState { peer: "ct".into(), current_task: Some(format!("{max_task}x")), ..Default::default() };
    assert!(matches!(bus.publish_state(&too_long), Err(BusError::Invalid(_))));
    let blank = bus.publish_state(&PeerState { peer: "ct".into(), current_task: Some("   ".into()), ..Default::default() }).unwrap();
    assert_eq!(blank.current_task, None);

    // Operation: blank tool rejected; long fields truncated; explicit since kept.
    let blank_tool = PeerState { peer: "op".into(), operation: Some(Operation { tool: "  ".into(), ..Default::default() }), ..Default::default() };
    assert!(matches!(bus.publish_state(&blank_tool), Err(BusError::Invalid(_))));
    let op = Operation {
        tool: format!("  {}  ", "t".repeat(MAX_OPERATION_TOOL_CHARS + 10)),
        summary: "s".repeat(MAX_OPERATION_SUMMARY_CHARS + 50),
        resource: Some("r".repeat(MAX_OPERATION_RESOURCE_CHARS + 50)),
        since_ms: 777,
    };
    let got_op = bus.publish_state(&PeerState { peer: "op".into(), operation: Some(op), ..Default::default() }).unwrap().operation.unwrap();
    assert_eq!(got_op.tool.chars().count(), MAX_OPERATION_TOOL_CHARS);
    assert_eq!(got_op.summary.chars().count(), MAX_OPERATION_SUMMARY_CHARS);
    assert_eq!(got_op.resource.as_deref().map(|r| r.chars().count()), Some(MAX_OPERATION_RESOURCE_CHARS));
    assert_eq!(got_op.since_ms, 777);

    // Bad tasks are rejected atomically.
    let before = bus_lines(&bus).len();
    let bad_tasks = [
        BusTask { id: "  ".into(), title: "t".into(), ..Default::default() },
        BusTask { id: "a\nb".into(), title: "t".into(), ..Default::default() },
        BusTask { id: "T-1".into(), title: "   ".into(), ..Default::default() },
        BusTask { id: "T-1".into(), title: "t".into(), owner: Some("*".into()), ..Default::default() },
        BusTask { id: "T-1".into(), title: "t".into(), owner: Some("a\tb".into()), ..Default::default() },
    ];
    for (i, task) in bad_tasks.into_iter().enumerate() {
        let state = PeerState { peer: format!("bad-task-{i}"), tasks: vec![task], ..Default::default() };
        assert!(matches!(bus.publish_state(&state), Err(BusError::Invalid(_))), "bad task {i}");
        assert!(bus.peer(&format!("bad-task-{i}")).is_none());
    }
    assert_eq!(bus_lines(&bus).len(), before, "rejected task states write nothing");

    // Task fields are normalized.
    let normalized_tasks = vec![
        BusTask {
            id: " T-1 ".into(),
            title: format!("  {}  ", "x".repeat(MAX_TASK_TITLE_CHARS + 5)),
            status: "  in_progress  ".into(),
            owner: Some(" bob ".into()),
            updated_ms: 0,
        },
        BusTask { id: "T-2".into(), title: "Second".into(), status: "  ".into(), owner: Some("   ".into()), updated_ms: 99 },
        BusTask { id: "T-3".into(), title: "Third".into(), status: "s".repeat(MAX_TASK_STATUS_CHARS + 5), ..Default::default() },
    ];
    let annotated = bus.publish_state(&PeerState { peer: "tasks".into(), tasks: normalized_tasks, ..Default::default() }).unwrap();
    assert_eq!(annotated.tasks[0].id, "T-1");
    assert_eq!(annotated.tasks[0].title.chars().count(), MAX_TASK_TITLE_CHARS);
    assert_eq!(annotated.tasks[0].status, "in_progress");
    assert_eq!(annotated.tasks[0].owner.as_deref(), Some("bob"));
    assert!(annotated.tasks[0].updated_ms > 0);
    assert_eq!(annotated.tasks[1].status, "todo", "blank status defaults to todo");
    assert_eq!(annotated.tasks[1].owner, None, "blank owner becomes None");
    assert_eq!(annotated.tasks[1].updated_ms, 99);
    assert_eq!(annotated.tasks[2].status.chars().count(), MAX_TASK_STATUS_CHARS);
    assert_eq!(annotated.tasks[2].owner, None);
    assert!(annotated.tasks[2].updated_ms > 0);

    // Long names/providers are truncated.
    let long = bus
        .publish_state(&PeerState {
            peer: "long".into(),
            name: format!("  {}  ", "n".repeat(MAX_PEER_NAME_CHARS + 5)),
            provider: "v".repeat(MAX_PROVIDER_CHARS + 5),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(long.name.chars().count(), MAX_PEER_NAME_CHARS);
    assert_eq!(long.provider.chars().count(), MAX_PROVIDER_CHARS);
    assert_eq!(bus.peer("long").unwrap(), long);
    drop(dir);
}

// ---------------------------------------------------------------------------
// 10. Concurrency: many threads mutating one bus
// ---------------------------------------------------------------------------

#[test]
fn concurrent_appends_across_threads_are_linearizable() {
    let (dir, bus) = temp_bus("concurrent");
    let threads = 8usize;
    let transcripts_per_thread = 5usize;
    let messages_per_thread = 5usize;

    let mut handles = Vec::new();
    for i in 0..threads {
        let b = bus.clone();
        handles.push(std::thread::spawn(move || {
            let peer = format!("worker-{i}");
            let mut st = peer_state(&peer, PeerStatus::Working);
            st.current_task = Some(format!("job-{i}"));
            b.publish_state(&st).expect("publish");
            for j in 0..transcripts_per_thread {
                let e = TranscriptEntry { role: TranscriptRole::Assistant, text: format!("t-{i}-{j}"), ..Default::default() };
                let out = b.append_transcript(&peer, &[e]).expect("append transcript");
                assert_eq!(out.len(), 1);
                assert!(out[0].seq >= 1);
            }
            for j in 0..messages_per_thread {
                let m = b.send(message(&peer, "*", &format!("m-{i}-{j}"))).expect("send");
                assert!(m.id.starts_with("M-"));
            }
            let h = b.handoff(handoff(&peer, "coach", &format!("task-{i}"), &format!("summary-{i}"))).expect("handoff");
            assert!(h.id.starts_with("H-"));
            b.heartbeat(&peer, 0).expect("heartbeat");
        }));
    }
    for h in handles {
        h.join().expect("worker thread");
    }

    let snap = bus.snapshot().unwrap();
    let total_t = (threads * transcripts_per_thread) as u64;
    let total_m = (threads * messages_per_thread) as u64;
    let total_h = threads as u64;
    assert_eq!(snap.peers.len(), threads);
    assert_eq!(snap.next_transcript_seq, total_t + 1);
    assert_eq!(snap.messages.len() as u64, total_m + total_h, "direct sends + one handoff message each");
    assert_eq!(snap.handoffs.len() as u64, total_h);

    let all = bus.transcript("*", 0, 10_000);
    assert_eq!(all.len() as u64, total_t);
    let seqs: BTreeSet<u64> = all.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (1..=total_t).collect::<BTreeSet<u64>>(), "transcript seqs are unique and consecutive");
    let texts: BTreeSet<String> = all.iter().map(|e| e.text.clone()).collect();
    let expected: BTreeSet<String> = (0..threads).flat_map(|i| (0..transcripts_per_thread).map(move |j| format!("t-{i}-{j}"))).collect();
    assert_eq!(texts, expected, "no transcript entry lost or duplicated");

    for i in 0..threads {
        let peer = format!("worker-{i}");
        let mine = bus.transcript(&peer, 0, 100);
        assert_eq!(mine.len(), transcripts_per_thread);
        assert!(mine.iter().all(|e| e.peer == peer));
        // Every other worker's broadcasts; own messages and handoffs to "coach" are excluded.
        assert_eq!(bus.inbox(&peer).len(), (threads - 1) * messages_per_thread);
    }
    // The coach is not a worker, so it sees every broadcast plus the handoff messages.
    assert_eq!(bus.inbox("coach").len(), threads * messages_per_thread + threads);
    assert_eq!(bus.handoffs_to("coach").len(), threads);

    let msg_ids: BTreeSet<String> = snap.messages.iter().map(|m| m.id.clone()).collect();
    let expected_m: BTreeSet<String> = (1..=total_m + total_h).map(|n| format!("M-{n}")).collect();
    assert_eq!(msg_ids, expected_m);
    let handoff_ids: BTreeSet<String> = snap.handoffs.iter().map(|h| h.id.clone()).collect();
    let expected_h: BTreeSet<String> = (1..=total_h).map(|n| format!("H-{n}")).collect();
    assert_eq!(handoff_ids, expected_h);

    let lines = bus_lines(&bus);
    let line_seqs: BTreeSet<u64> = lines.iter().map(|l| l["seq"].as_u64().unwrap()).collect();
    assert_eq!(line_seqs, (1..=lines.len() as u64).collect::<BTreeSet<u64>>(), "every event seq is unique and consecutive");
    assert_eq!(lines[0]["kind"], json!("bus/created"));
    assert_eq!(bus.tail_events(0, 100_000).unwrap().len(), lines.len());
    drop(dir);
}

// ---------------------------------------------------------------------------
// 11. Discovery: TEA_BUS_DIR override and <tea_home>/projects/<key>/bus
// ---------------------------------------------------------------------------

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvGuard {
    fn set(vars: &[(&'static str, Option<&OsStr>)]) -> Self {
        let mut saved = Vec::new();
        for (key, value) in vars {
            saved.push((*key, std::env::var_os(key)));
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        EnvGuard { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, prev) in self.saved.drain(..).rev() {
            match prev {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[test]
fn discover_honors_tea_bus_dir_and_project_layout() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cwd = TempDir::new("discover-cwd");
    let home = TempDir::new("discover-home");
    let custom_root = TempDir::new("discover-custom");
    let custom_dir = custom_root.path().join("my-bus");

    // TEA_BUS_DIR wins when set and non-empty.
    let env = EnvGuard::set(&[("TEA_BUS_DIR", Some(custom_dir.as_os_str()))]);
    let bus = Bus::discover(cwd.path(), home.path());
    assert_eq!(bus.dir(), custom_dir.as_path());
    assert!(custom_dir.is_dir(), "discover creates the bus directory");
    bus.send(message("a", "*", "via env")).unwrap();
    assert!(custom_dir.join("bus.jsonl").is_file());
    assert!(!home.path().join("projects").exists(), "env override bypasses tea_home layout");
    drop(env);

    // Without TEA_BUS_DIR: <tea_home>/projects/<key>/bus.
    let unset = EnvGuard::set(&[("TEA_BUS_DIR", None)]);
    let key = tea_team::project_key_for(cwd.path());
    assert_eq!(key, Bus::project_key_for(cwd.path()));
    assert_eq!(key, tea_bus::project_key_for(cwd.path()));
    let expected = home.path().join("projects").join(&key).join("bus");
    let bus2 = Bus::discover(cwd.path(), home.path());
    assert_eq!(bus2.dir(), expected.as_path());
    assert!(expected.is_dir());
    assert_ne!(bus2.dir(), custom_dir.as_path());
    bus2.send(message("a", "*", "via home")).unwrap();
    assert!(expected.join("bus.jsonl").is_file());
    // The Team board for the same workspace sits next to the bus.
    assert_eq!(expected.parent().unwrap().file_name(), Some(OsStr::new(&key)));

    // An empty TEA_BUS_DIR is ignored.
    drop(unset);
    let empty = EnvGuard::set(&[("TEA_BUS_DIR", Some(OsStr::new("")))]);
    let bus3 = Bus::discover(cwd.path(), home.path());
    assert_eq!(bus3.dir(), expected.as_path());
    drop(empty);

    // for_workspace resolves tea_home via tea_config::default_config_dir (TEA_CONFIG_DIR wins).
    let config_root = TempDir::new("discover-config");
    let config = EnvGuard::set(&[("TEA_BUS_DIR", None), ("TEA_CONFIG_DIR", Some(config_root.path().as_os_str()))]);
    let bus4 = Bus::for_workspace(cwd.path());
    assert_eq!(bus4.dir(), config_root.path().join("projects").join(&key).join("bus").as_path());
    assert!(bus4.dir().is_dir());
    bus4.send(message("a", "*", "via config dir")).unwrap();
    assert!(bus4.dir().join("bus.jsonl").is_file());
    drop(config);
}

#[test]
fn expire_stale_except_keeps_predicate_matched_peers() {
    let (dir, bus) = temp_bus("expire-except");
    let now = 1_000_000u64;
    let ttl = DEFAULT_LEASE_MS;
    let mut tea = peer_state("tea:1", PeerStatus::Idle);
    tea.provider = "tea".into();
    tea.online = true;
    tea.last_seen_ms = now - ttl - 5;
    tea.updated_ms = tea.last_seen_ms;
    let mut claude = peer_state("claude:1", PeerStatus::Working);
    claude.online = true;
    claude.last_seen_ms = now - ttl - 5;
    claude.updated_ms = claude.last_seen_ms;
    seed_peer_states(&bus, &[tea.clone(), claude.clone()]);

    let expired = bus.expire_stale_except(now, ttl, |p| p.provider == "tea").unwrap();
    assert_eq!(expired, vec!["claude:1".to_string()], "tea peers owned by the kernel are kept");
    let after_tea = bus.peer("tea:1").unwrap();
    assert!(after_tea.online && after_tea.status == PeerStatus::Idle, "tea peer stays live/idle");
    let after_claude = bus.peer("claude:1").unwrap();
    assert!(!after_claude.online && after_claude.status == PeerStatus::Offline);
    // A second sweep does not rewrite anything.
    assert!(bus.expire_stale_except(now, ttl, |p| p.provider == "tea").unwrap().is_empty());
    drop(dir);
}
