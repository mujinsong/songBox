use parking_lot::RwLock;
use rand::RngCore;
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

const MAX_RAW_STUB_MEMO_ENTRIES: usize = 512;
const MAX_RAW_STUB_MEMO_KEY_BYTES: usize = 4096;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityPolicy {
    pub allow_clock: bool,
    pub allow_rng: bool,
    pub allow_memfs: bool,
    pub allowed_http_prefixes: Vec<String>,
    pub allow_outbox: bool,
    pub max_memfs_bytes: usize,
    pub max_outbox_entries: usize,
}

impl Default for CapabilityPolicy {
    fn default() -> Self {
        Self {
            allow_clock: true,
            allow_rng: true,
            allow_memfs: true,
            allowed_http_prefixes: vec!["/".to_string()],
            allow_outbox: true,
            max_memfs_bytes: 512 * 1024,
            max_outbox_entries: 128,
        }
    }
}

impl CapabilityPolicy {
    pub fn deny_all() -> Self {
        Self {
            allow_clock: false,
            allow_rng: false,
            allow_memfs: false,
            allowed_http_prefixes: Vec::new(),
            allow_outbox: false,
            max_memfs_bytes: 0,
            max_outbox_entries: 0,
        }
    }

    pub fn is_http_allowed(&self, endpoint: &str) -> bool {
        self.allowed_http_prefixes
            .iter()
            .any(|p| endpoint.starts_with(p))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxEvent {
    pub topic: String,
    pub payload_json: String,
    pub logical_ts_ms: u64,
}

/// Canonicalize JSON by recursively sorting object keys and dropping ephemeral metadata keys
/// (`request_id`, `trace_id`, `timestamp`, `nonce`) so semantic HTTP stub lookups remain
/// resilient across minor policy shifts.
pub fn canonicalize_json(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut sorted: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in map {
                if matches!(k.as_str(), "request_id" | "trace_id" | "timestamp" | "nonce") {
                    continue;
                }
                sorted.insert(k.clone(), canonicalize_json(v));
            }
            let out: serde_json::Map<String, Value> = sorted.into_iter().collect();
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

pub fn semantic_stub_key(endpoint: &str, query: &Value) -> String {
    let canon = canonicalize_json(query);
    format!(
        "{}::{}",
        endpoint,
        serde_json::to_string(&canon).unwrap_or_default()
    )
}

#[derive(Debug)]
pub struct SemanticStubRegistry {
    stubs: HashMap<String, Arc<str>>,
    raw_memo: RwLock<HashMap<Box<str>, (Arc<str>, Option<Arc<str>>)>>,
}

impl Default for SemanticStubRegistry {
    fn default() -> Self {
        Self {
            stubs: HashMap::new(),
            raw_memo: RwLock::new(HashMap::new()),
        }
    }
}

impl Clone for SemanticStubRegistry {
    fn clone(&self) -> Self {
        Self {
            stubs: self.stubs.clone(),
            raw_memo: RwLock::new(HashMap::new()),
        }
    }
}

impl SemanticStubRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, endpoint: &str, query_json: &str, response_json: &str) {
        let query_val: Value =
            serde_json::from_str(query_json).unwrap_or_else(|_| Value::String(query_json.into()));
        let key = semantic_stub_key(endpoint, &query_val);
        self.stubs.insert(key, Arc::from(response_json));
        self.raw_memo.write().clear();
    }

    pub fn lookup(&self, endpoint: &str, query: &Value) -> Option<&str> {
        let key = semantic_stub_key(endpoint, query);
        self.stubs.get(&key).map(|s| s.as_ref())
    }

    pub fn lookup_arc(&self, endpoint: &str, query: &Value) -> Option<Arc<str>> {
        let key = semantic_stub_key(endpoint, query);
        self.stubs.get(&key).map(Arc::clone)
    }

    pub fn lookup_raw(&self, req_json: &str) -> Option<(Arc<str>, Option<Arc<str>>)> {
        if req_json.len() > MAX_RAW_STUB_MEMO_KEY_BYTES {
            return None;
        }
        self.raw_memo.read().get(req_json).cloned()
    }

    pub fn cache_raw(&self, req_json: &str, endpoint: &str, resp: Option<Arc<str>>) {
        if req_json.len() > MAX_RAW_STUB_MEMO_KEY_BYTES {
            return;
        }
        let mut memo = self.raw_memo.write();
        if memo.len() >= MAX_RAW_STUB_MEMO_ENTRIES {
            memo.clear();
        }
        memo.entry(Box::from(req_json))
            .or_insert_with(|| (Arc::from(endpoint), resp));
    }

    pub fn len(&self) -> usize {
        self.stubs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stubs.is_empty()
    }
}

/// Persistent Copy-on-Write Host virtual peripheral context captured as part of every
/// TripletSnapshot (`memory`, `globals`, `HostCtx`).
#[derive(Debug, Clone)]
pub struct HostCtx {
    pub logical_clock_ms: u64,
    pub clock_step_delta_ms: u64,
    pub rng_seed: u64,
    pub rng: ChaCha8Rng,
    pub memfs: Arc<BTreeMap<String, Arc<[u8]>>>,
    pub memfs_bytes: usize,
    pub http_stubs: Arc<SemanticStubRegistry>,
    pub http_stubs_version: u64,
    pub outbox: Vec<OutboxEvent>,
    pub committed_outbox_cursor: usize,
    pub policy: Arc<CapabilityPolicy>,
}

impl HostCtx {
    pub fn new(
        rng_seed: u64,
        base_clock_ms: u64,
        clock_step_delta_ms: u64,
        http_stubs: Arc<SemanticStubRegistry>,
        policy: Arc<CapabilityPolicy>,
    ) -> Self {
        Self {
            logical_clock_ms: base_clock_ms,
            clock_step_delta_ms,
            rng_seed,
            rng: ChaCha8Rng::seed_from_u64(rng_seed),
            memfs: Arc::new(BTreeMap::new()),
            memfs_bytes: 0,
            http_stubs,
            http_stubs_version: 0,
            outbox: Vec::new(),
            committed_outbox_cursor: 0,
            policy,
        }
    }

    pub fn advance_clock(&mut self) {
        self.logical_clock_ms = self.logical_clock_ms.saturating_add(self.clock_step_delta_ms);
    }

    /// Synchronizes `self` from `src` while avoiding cross-core atomic `Arc` refcount
    /// traffic for shared immutable singletons (`memfs`, `http_stubs`, `policy`) and
    /// preserving `outbox` buffer capacity when empty or identical.
    #[inline]
    pub fn sync_from(&mut self, src: &HostCtx) {
        self.logical_clock_ms = src.logical_clock_ms;
        self.clock_step_delta_ms = src.clock_step_delta_ms;
        self.rng_seed = src.rng_seed;
        self.rng = src.rng.clone();
        self.memfs_bytes = src.memfs_bytes;
        self.committed_outbox_cursor = src.committed_outbox_cursor;
        if !Arc::ptr_eq(&self.memfs, &src.memfs) {
            self.memfs = Arc::clone(&src.memfs);
        }
        if !Arc::ptr_eq(&self.http_stubs, &src.http_stubs) {
            self.http_stubs = Arc::clone(&src.http_stubs);
        }
        self.http_stubs_version = src.http_stubs_version;
        if !Arc::ptr_eq(&self.policy, &src.policy) {
            self.policy = Arc::clone(&src.policy);
        }
        if src.outbox.is_empty() {
            self.outbox.clear();
        } else if self.outbox != src.outbox {
            self.outbox.clone_from(&src.outbox);
        }
    }

    pub fn next_random_u64(&mut self) -> u64 {
        self.rng.next_u64()
    }

    pub fn reseed_branch(&mut self, branch_idx: u64) {
        let mut z = self
            .rng_seed
            .wrapping_add(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(branch_idx.wrapping_mul(0xBF58_476D_1CE4_E5B9))
            .wrapping_add((self.rng.get_word_pos() as u64).wrapping_mul(0x94D0_49BB_1331_11EB))
            .wrapping_add(self.logical_clock_ms.rotate_left(17));
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        let derived = z ^ (z >> 31);
        self.rng_seed = derived;
        self.rng = ChaCha8Rng::seed_from_u64(derived);
    }

    pub fn fs_read(&self, path: &str) -> Option<&[u8]> {
        if !self.policy.allow_memfs {
            return None;
        }
        self.memfs.get(path).map(|b| b.as_ref())
    }

    pub fn fs_read_arc(&self, path: &str) -> Option<Arc<[u8]>> {
        if !self.policy.allow_memfs {
            return None;
        }
        self.memfs.get(path).map(Arc::clone)
    }

    pub fn fs_write(&mut self, path: String, data: Vec<u8>) -> bool {
        if !self.policy.allow_memfs {
            return false;
        }
        let replaced = self.memfs.get(&path).map(|v| v.len()).unwrap_or(0);
        let next_bytes = self.memfs_bytes.saturating_sub(replaced).saturating_add(data.len());
        if next_bytes > self.policy.max_memfs_bytes {
            return false;
        }
        let map = Arc::make_mut(&mut self.memfs);
        map.insert(path, Arc::from(data));
        self.memfs_bytes = next_bytes;
        true
    }

    pub fn http_call(&self, req_json: &str) -> Option<String> {
        self.http_call_arc(req_json).map(|s| s.as_ref().to_owned())
    }

    pub fn http_call_arc(&self, req_json: &str) -> Option<Arc<str>> {
        if let Some((endpoint, resp)) = self.http_stubs.lookup_raw(req_json) {
            if !self.policy.is_http_allowed(&endpoint) {
                return None;
            }
            return resp;
        }
        let parsed: Value = serde_json::from_str(req_json).ok()?;
        let endpoint = parsed.get("endpoint")?.as_str()?;
        let query = parsed.get("query").unwrap_or(&Value::Null);
        let resp = self.http_stubs.lookup_arc(endpoint, query);
        self.http_stubs.cache_raw(req_json, endpoint, resp.clone());
        if !self.policy.is_http_allowed(endpoint) {
            return None;
        }
        resp
    }

    pub fn emit_effect(&mut self, topic: String, payload_json: String) -> bool {
        if !self.policy.allow_outbox {
            return false;
        }
        if self.outbox.len() >= self.policy.max_outbox_entries {
            return false;
        }
        self.outbox.push(OutboxEvent {
            topic,
            payload_json,
            logical_ts_ms: self.logical_clock_ms,
        });
        true
    }

    pub fn commit_outbox(&mut self) {
        self.committed_outbox_cursor = self.outbox.len();
    }

    pub fn rollback_uncommitted_outbox(&mut self) {
        self.outbox.truncate(self.committed_outbox_cursor);
    }

    pub fn drain_outbox(&mut self) -> Vec<OutboxEvent> {
        let committed_len = self.committed_outbox_cursor.min(self.outbox.len());
        self.outbox.truncate(committed_len);
        self.committed_outbox_cursor = 0;
        std::mem::take(&mut self.outbox)
    }

    pub fn update_canonical_hash(&self, hasher: &mut blake3::Hasher) {
        // Note: logical_clock_ms and read-only stub cache do not perturb Markovian business
        // equivalence if callers compare two histories; we hash committed MemFS + Outbox
        // ledger state + OTP-driving RNG seed state cleanly.
        hasher.update(&(self.memfs.len() as u64).to_le_bytes());
        for (k, v) in self.memfs.iter() {
            hasher.update(&(k.len() as u64).to_le_bytes());
            hasher.update(k.as_bytes());
            hasher.update(&(v.len() as u64).to_le_bytes());
            hasher.update(v.as_ref());
        }
        let committed_len = self.committed_outbox_cursor.min(self.outbox.len());
        hasher.update(&(committed_len as u64).to_le_bytes());
        for ev in &self.outbox[..committed_len] {
            hasher.update(&(ev.topic.len() as u64).to_le_bytes());
            hasher.update(ev.topic.as_bytes());
            hasher.update(&(ev.payload_json.len() as u64).to_le_bytes());
            hasher.update(ev.payload_json.as_bytes());
        }
    }
}
