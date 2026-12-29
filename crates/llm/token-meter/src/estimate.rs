//! Fixed-density heuristic token pricing shared by the meter service and the
//! pure context-breakdown projection. Rust port of
//! `packages/llm/token-meter/src/estimate.ts`.
//!
//! # Incremental estimation
//!
//! Per-round pressure measurements re-price a mostly unchanged context, which
//! used to re-run `serde_json::to_string` plus full char counting for every
//! block on every round. Each priced leaf block now goes through a bounded
//! identity cache keyed by a 128-bit structural content hash (block kind +
//! field bytes + total byte length; attachment and extension payloads are
//! hashed from their fields, never from their serialization). Unchanged
//! blocks skip re-serialization and recounting; the cached value is exactly
//! the previous arm expression, so totals stay bit-identical to the naive
//! recompute. The cache holds fixed-size entries only (128-bit key + u64
//! value + LRU stamp) and evicts the least-recently-used entry past a hard
//! entry cap, so its memory use is bounded.

use std::collections::HashMap;
use std::sync::OnceLock;

use dsh_llm::ContentBlock;
use dsh_session::EpochHeader;
use parking_lot::Mutex;

/// Fixed text-density estimate used until exact tokenization is needed.
const CHARS_PER_TOKEN: usize = 4;

/// Per-block structural overhead for JSON framing and type tags.
const BLOCK_OVERHEAD: u64 = 4;

/// Role-field framing overhead added to every priced message.
pub const ROLE_OVERHEAD: u64 = 4;

/// Hard entry cap for the shared estimate cache. Entries are fixed-size
/// (128-bit key + u64 value + LRU stamp), so this bounds the cache's memory
/// regardless of block sizes.
const ESTIMATE_CACHE_MAX_ENTRIES: usize = 8_192;

static ESTIMATE_CACHE: OnceLock<Mutex<EstimateCache>> = OnceLock::new();

/// Price content blocks recursively under the fixed density heuristic (TS
/// `estimateContent`). Unchanged blocks are served from the shared bounded
/// identity cache; the returned total equals the naive per-block recompute.
pub fn estimate_content(blocks: &[ContentBlock]) -> u64 {
    let shared = ESTIMATE_CACHE.get_or_init(|| {
        Mutex::new(EstimateCache::new(ESTIMATE_CACHE_MAX_ENTRIES))
    });
    let mut cache = shared.lock();
    estimate_content_cached(&mut cache, blocks)
}

/// Heuristically price one model-visible message (TS `estimateMessage`).
pub fn estimate_message(message: &dsh_llm::Message) -> u64 {
    estimate_content(&message.content) + ROLE_OVERHEAD
}

/// Price the system-prompt part of a canonical request envelope (TS
/// `estimateSystemTokens`).
pub fn estimate_system_tokens(header: Option<&EpochHeader>) -> u64 {
    match header.and_then(|header| header.system.as_deref()) {
        Some(system) => ceil_div(system.chars().count(), CHARS_PER_TOKEN) + ROLE_OVERHEAD,
        None => 0,
    }
}

/// Price the tool-schema part of a canonical request envelope (TS
/// `estimateToolsTokens`).
pub fn estimate_tools_tokens(header: Option<&EpochHeader>) -> u64 {
    let Some(tools) = header.and_then(|header| header.tools.as_deref()) else {
        return 0;
    };
    if tools.is_empty() {
        return 0;
    }
    let json = serde_json::to_string(tools).unwrap_or_default();
    ceil_div(json.chars().count(), CHARS_PER_TOKEN) + BLOCK_OVERHEAD
}

/// Price the complete non-surface request envelope (TS `estimateHeader`).
pub fn estimate_header(header: Option<&EpochHeader>) -> u64 {
    estimate_system_tokens(header) + estimate_tools_tokens(header)
}

fn ceil_div(numerator: usize, denominator: usize) -> u64 {
    numerator.div_ceil(denominator) as u64
}

/// Block-kind discriminator folded into every cache key so equal byte
/// sequences under different arms never share an entry (e.g. a text body and
/// a tool-call argument price differently).
#[derive(Clone, Copy)]
enum BlockKind {
    Text = 1,
    Reasoning = 2,
    ToolCall = 3,
    ImageAttachment = 4,
    File = 5,
    ToolAddition = 6,
    ToolRemoval = 7,
    Extension = 8,
}

/// 128-bit cache key: two independently seeded splitmix lanes over the block
/// contents, finalized with the total byte length.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct CacheKey([u64; 2]);

struct CachedEstimate {
    value: u64,
    stamp: u64,
}

/// Bounded LRU identity cache for per-block token contributions. Entries are
/// fixed-size; `max_entries == 0` disables caching entirely.
struct EstimateCache {
    entries: HashMap<CacheKey, CachedEstimate>,
    max_entries: usize,
    clock: u64,
    hits: u64,
    misses: u64,
}

impl EstimateCache {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries,
            clock: 0,
            hits: 0,
            misses: 0,
        }
    }

    fn lookup(&mut self, key: CacheKey) -> Option<u64> {
        let Some(entry) = self.entries.get_mut(&key) else {
            self.misses = self.misses.wrapping_add(1);
            return None;
        };
        self.clock = self.clock.wrapping_add(1);
        entry.stamp = self.clock;
        self.hits = self.hits.wrapping_add(1);
        Some(entry.value)
    }

    fn insert(&mut self, key: CacheKey, value: u64) {
        if self.max_entries == 0 {
            return;
        }
        if self.entries.len() >= self.max_entries {
            // Evict the least-recently-used entry; stamps make the oldest
            // entry trivial to find and the map never grows past the cap.
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.stamp)
                .map(|(key, _)| *key);
            if let Some(oldest) = oldest {
                self.entries.remove(&oldest);
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            key,
            CachedEstimate {
                value,
                stamp: self.clock,
            },
        );
    }
}

/// Serve `compute()` from the cache, keyed by the finished 128-bit hash. The
/// miss computation is the original per-arm expression, so cached and naive
/// totals agree bit for bit.
fn cached_tokens(
    cache: &mut EstimateCache,
    hash: ContentHasher,
    compute: impl FnOnce() -> u64,
) -> u64 {
    let key = CacheKey(hash.finish());
    if let Some(value) = cache.lookup(key) {
        return value;
    }
    let value = compute();
    cache.insert(key, value);
    value
}

fn estimate_content_cached(cache: &mut EstimateCache, blocks: &[ContentBlock]) -> u64 {
    let mut tokens = 0u64;
    for block in blocks {
        tokens += estimate_block_cached(cache, block);
    }
    tokens
}

/// Price one block, consulting the cache for every leaf kind. The cached
/// value is exactly the prior arm expression; only the recomputation is
/// skipped for unchanged blocks. This match must stay exhaustive: a new
/// `ContentBlock` variant needs an arm here *and* a `BlockKind` so its cache
/// keys cannot alias an existing kind.
fn estimate_block_cached(cache: &mut EstimateCache, block: &ContentBlock) -> u64 {
    match block {
        ContentBlock::Image {
            offloaded: Some(true),
            ..
        } => {
            ceil_div(
                dsh_llm::OFFLOADED_IMAGE_TEXT.chars().count(),
                CHARS_PER_TOKEN,
            ) + BLOCK_OVERHEAD
        }
        ContentBlock::Text { text } => cached_tokens(
            cache,
            block_hash(BlockKind::Text, |hash| hash.absorb_str(text)),
            || ceil_div(text.chars().count(), CHARS_PER_TOKEN) + BLOCK_OVERHEAD,
        ),
        ContentBlock::Reasoning { text } => cached_tokens(
            cache,
            block_hash(BlockKind::Reasoning, |hash| hash.absorb_str(text)),
            || ceil_div(text.chars().count(), CHARS_PER_TOKEN) + BLOCK_OVERHEAD,
        ),
        ContentBlock::ToolCall {
            name, arguments, ..
        } => cached_tokens(
            cache,
            block_hash(BlockKind::ToolCall, |hash| {
                hash.absorb_str(name);
                hash.absorb_str(arguments);
            }),
            || {
                ceil_div(name.chars().count(), CHARS_PER_TOKEN)
                    + ceil_div(arguments.chars().count(), CHARS_PER_TOKEN)
                    + BLOCK_OVERHEAD
            },
        ),
        ContentBlock::ToolResult { content, .. } => {
            estimate_content_cached(cache, content) + BLOCK_OVERHEAD
        }
        ContentBlock::Image { attachment, .. } => cached_tokens(
            cache,
            image_attachment_hash(attachment),
            // Provider-neutral folds retain structural pricing. The
            // routed token meter replaces this with visual pricing only
            // when the selected adapter declares one.
            || {
                let json = serde_json::to_string(attachment).unwrap_or_default();
                BLOCK_OVERHEAD + ceil_div(json.chars().count(), CHARS_PER_TOKEN)
            },
        ),
        other @ ContentBlock::File { attachment } => cached_tokens(
            cache,
            block_hash(BlockKind::File, |hash| {
                hash.absorb_str(attachment.attachment_id.as_str());
                hash.absorb_str(&attachment.name);
                hash.absorb_u64(attachment.bytes);
            }),
            || {
                let json = serde_json::to_string(other).unwrap_or_default();
                BLOCK_OVERHEAD + ceil_div(json.chars().count(), CHARS_PER_TOKEN)
            },
        ),
        other @ ContentBlock::ToolAddition { tool_name } => cached_tokens(
            cache,
            block_hash(BlockKind::ToolAddition, |hash| hash.absorb_str(tool_name)),
            || {
                let json = serde_json::to_string(other).unwrap_or_default();
                BLOCK_OVERHEAD + ceil_div(json.chars().count(), CHARS_PER_TOKEN)
            },
        ),
        other @ ContentBlock::ToolRemoval { tool_name } => cached_tokens(
            cache,
            block_hash(BlockKind::ToolRemoval, |hash| hash.absorb_str(tool_name)),
            || {
                let json = serde_json::to_string(other).unwrap_or_default();
                BLOCK_OVERHEAD + ceil_div(json.chars().count(), CHARS_PER_TOKEN)
            },
        ),
        other @ ContentBlock::Extension(block) => cached_tokens(
            cache,
            block_hash(BlockKind::Extension, |hash| {
                hash.absorb_str(&block.type_);
                // Map iteration order equals serialization order under any
                // serde_json feature set (BTreeMap sorts; `preserve_order`
                // preserves), so this structural walk is stable.
                for (field, value) in &block.fields {
                    hash.absorb_str(field);
                    hash_json_value(hash, value);
                }
            }),
            || {
                let json = serde_json::to_string(other).unwrap_or_default();
                BLOCK_OVERHEAD + ceil_div(json.chars().count(), CHARS_PER_TOKEN)
            },
        ),
    }
}

fn image_attachment_hash(attachment: &dsh_llm::ImageAttachmentRef) -> ContentHasher {
    let mut hash = ContentHasher::new(BlockKind::ImageAttachment);
    hash.absorb_str(&attachment.attachment_id);
    hash.absorb_option_str(attachment.media_type.as_deref());
    hash.absorb_option_u64(attachment.bytes);
    hash.absorb_option_u64(attachment.width);
    hash.absorb_option_u64(attachment.height);
    hash.absorb_option_str(attachment.name.as_deref());
    hash
}

/// Structurally hash a JSON payload without serializing it. Numbers are
/// hashed by their canonical serialized fragment, so `-0.0`, `0.0`, integer
/// `42`, and float `42.0` land on distinct keys exactly as their distinct
/// serializations require.
fn hash_json_value(hash: &mut ContentHasher, value: &serde_json::Value) {
    match value {
        serde_json::Value::Null => hash.absorb_u64(0),
        serde_json::Value::Bool(inner) => {
            hash.absorb_u64(1);
            hash.absorb_u64(u64::from(*inner));
        }
        serde_json::Value::Number(number) => {
            hash.absorb_u64(2);
            // Hash the canonical fragment that serialization would emit, so
            // integer `42`, float `42.0`, `-0.0`, and `0.0` land on distinct
            // keys exactly as their distinct serializations price them — no
            // reliance on `as_u64`/`as_i64`/`as_f64` conversion semantics.
            hash.absorb_str(&number.to_string());
        }
        serde_json::Value::String(inner) => {
            hash.absorb_u64(3);
            hash.absorb_str(inner);
        }
        serde_json::Value::Array(items) => {
            hash.absorb_u64(4);
            hash.absorb_u64(items.len() as u64);
            for item in items {
                hash_json_value(hash, item);
            }
        }
        serde_json::Value::Object(fields) => {
            hash.absorb_u64(5);
            hash.absorb_u64(fields.len() as u64);
            for (field, item) in fields {
                hash.absorb_str(field);
                hash_json_value(hash, item);
            }
        }
    }
}

/// Seed a two-lane hash with the block kind so keys from different match
/// arms can never collide by construction.
fn block_hash(kind: BlockKind, absorb: impl FnOnce(&mut ContentHasher)) -> ContentHasher {
    let mut hash = ContentHasher::new(kind);
    absorb(&mut hash);
    hash
}

/// Deterministic 128-bit content hash: splitmix64 finalizers over two
/// independently seeded lanes, chunked byte absorption, and a total-length
/// finish. Same bytes always produce the same key; a 128-bit aliasing
/// between different contents is treated as impossible.
struct ContentHasher {
    lane_a: u64,
    lane_b: u64,
    bytes_hashed: u64,
}

impl ContentHasher {
    fn new(kind: BlockKind) -> Self {
        let kind = kind as u64;
        Self {
            lane_a: 0x243F_6A88_85A3_08D3 ^ kind.wrapping_mul(0xA076_1D64_78BD_642F),
            lane_b: 0x1319_8A2E_0370_7344 ^ kind.wrapping_mul(0xE703_7ED1_A0B4_28DB),
            bytes_hashed: 0,
        }
    }

    fn absorb_u64(&mut self, value: u64) {
        self.lane_a = mix(self.lane_a ^ value);
        self.lane_b = mix(self.lane_b ^ mix(value));
    }

    fn absorb_str(&mut self, value: &str) {
        self.absorb_bytes(value.as_bytes());
    }

    fn absorb_bytes(&mut self, data: &[u8]) {
        let mut chunks = data.chunks_exact(8);
        for chunk in &mut chunks {
            let chunk: [u8; 8] = chunk.try_into().expect("8-byte chunk");
            self.absorb_u64(u64::from_le_bytes(chunk));
        }
        let remainder = chunks.remainder();
        if !remainder.is_empty() {
            // Pad the tail with an explicit terminator so distinct tails
            // never fold to the same absorbed word.
            let mut tail = [0u8; 8];
            tail[..remainder.len()].copy_from_slice(remainder);
            tail[remainder.len()] = 0x80;
            self.absorb_u64(u64::from_le_bytes(tail));
        }
        self.bytes_hashed = self.bytes_hashed.wrapping_add(data.len() as u64);
    }

    fn absorb_option_u64(&mut self, value: Option<u64>) {
        match value {
            Some(inner) => {
                self.absorb_u64(1);
                self.absorb_u64(inner);
            }
            None => self.absorb_u64(0),
        }
    }

    fn absorb_option_str(&mut self, value: Option<&str>) {
        match value {
            Some(inner) => {
                self.absorb_u64(1);
                self.absorb_str(inner);
            }
            None => self.absorb_u64(0),
        }
    }

    fn finish(self) -> [u64; 2] {
        let length = mix(self.bytes_hashed ^ 0x517C_C1B7_2722_0A95);
        [mix(self.lane_a ^ length), mix(self.lane_b ^ length)]
    }
}

fn mix(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Map, Value};

    /// Naive reference implementation: the original uncached arm math, kept
    /// verbatim as the identity ground truth for the cached paths.
    fn naive_estimate_content(blocks: &[ContentBlock]) -> u64 {
        let mut tokens = 0u64;
        for block in blocks {
            match block {
                ContentBlock::Image {
                    offloaded: Some(true),
                    ..
                } => {
                    tokens += ceil_div(
                        dsh_llm::OFFLOADED_IMAGE_TEXT.chars().count(),
                        CHARS_PER_TOKEN,
                    ) + BLOCK_OVERHEAD;
                }
                ContentBlock::Text { text } | ContentBlock::Reasoning { text } => {
                    tokens += ceil_div(text.chars().count(), CHARS_PER_TOKEN) + BLOCK_OVERHEAD
                }
                ContentBlock::ToolCall {
                    name, arguments, ..
                } => {
                    tokens += ceil_div(name.chars().count(), CHARS_PER_TOKEN)
                        + ceil_div(arguments.chars().count(), CHARS_PER_TOKEN)
                        + BLOCK_OVERHEAD
                }
                ContentBlock::ToolResult { content, .. } => {
                    tokens += naive_estimate_content(content) + BLOCK_OVERHEAD
                }
                ContentBlock::Image { attachment, .. } => {
                    let json = serde_json::to_string(attachment).unwrap_or_default();
                    tokens += BLOCK_OVERHEAD + ceil_div(json.chars().count(), CHARS_PER_TOKEN)
                }
                other => {
                    let json = serde_json::to_string(other).unwrap_or_default();
                    tokens += BLOCK_OVERHEAD + ceil_div(json.chars().count(), CHARS_PER_TOKEN);
                }
            }
        }
        tokens
    }

    fn text(value: &str) -> ContentBlock {
        ContentBlock::Text {
            text: value.to_string(),
        }
    }

    fn extension_block(type_: &str, fields: Map<String, Value>) -> ContentBlock {
        ContentBlock::Extension(dsh_llm::ExtensionContentBlock {
            type_: type_.to_string(),
            fields,
        })
    }

    fn ordered_map(entries: &[(&str, Value)]) -> Map<String, Value> {
        let mut map = Map::new();
        for (key, value) in entries {
            map.insert((*key).to_string(), value.clone());
        }
        map
    }

    fn image_ref(name: Option<&str>, bytes: Option<u64>) -> dsh_llm::ImageAttachmentRef {
        dsh_llm::ImageAttachmentRef {
            attachment_id: "att-😊-01".to_string(),
            media_type: Some("image/png".to_string()),
            bytes,
            width: Some(64),
            height: bytes.map(|size| size * 2),
            name: name.map(str::to_string),
        }
    }

    /// Identity samples: plain/empty text, non-ASCII, large blocks, tool
    /// calls, nested tool results, image refs (offloaded or not), file and
    /// tool-addition/removal blocks, extension payloads with `-0.0`,
    /// integers vs floats, escape-heavy strings, and duplicate blocks.
    fn sample_contexts() -> Vec<Vec<ContentBlock>> {
        let large_ascii: String = "token estimate ".repeat(20_000);
        let large_mixed: String = "汉字混排 ascii 混排 ".repeat(24_000);
        vec![
            Vec::new(),
            vec![text("")],
            vec![text("hello"), text("hello")],
            vec![
                text("你好，世界 🌏🚀"),
                text("👨‍👩‍👧‍👦 family emoji"),
                ContentBlock::Reasoning {
                    text: "推理步骤：先算 chars/4……".to_string(),
                },
            ],
            vec![text(&large_ascii), text(&large_mixed)],
            vec![
                ContentBlock::ToolCall {
                    id: "call-1".into(),
                    name: "read_file".to_string(),
                    arguments: "{\"path\":\"/tmp/配置.json\"}".to_string(),
                },
                ContentBlock::ToolCall {
                    id: "call-2".into(),
                    name: String::new(),
                    arguments: String::new(),
                },
            ],
            vec![ContentBlock::ToolResult {
                tool_call_id: "call-1".into(),
                content: vec![
                    text("工具输出第一段"),
                    ContentBlock::ToolResult {
                        tool_call_id: "call-1".into(),
                        content: vec![text("nested"), text("")],
                        is_error: None,
                    },
                ],
                is_error: Some(true),
            }],
            vec![
                ContentBlock::Image {
                    attachment: image_ref(None, Some(1024)),
                    offloaded: Some(true),
                },
                ContentBlock::Image {
                    attachment: image_ref(Some("截图 📷.png"), None),
                    offloaded: Some(false),
                },
                ContentBlock::Image {
                    attachment: image_ref(None, None),
                    offloaded: None,
                },
            ],
            vec![
                ContentBlock::File {
                    attachment: dsh_llm::FileAttachmentRef {
                        attachment_id: "file-1".into(),
                        name: "报告.pdf".to_string(),
                        bytes: 2048,
                    },
                },
                ContentBlock::ToolAddition {
                    tool_name: "web_search".to_string(),
                },
                ContentBlock::ToolRemoval {
                    tool_name: "旧工具 ✂️".to_string(),
                },
            ],
            vec![
                extension_block(
                    "x-metrics",
                    ordered_map(&[
                        ("negativeZero", serde_json::json!(-0.0)),
                        ("zero", serde_json::json!(0.0)),
                        ("int", serde_json::json!(42)),
                        ("float", serde_json::json!(1.5)),
                        ("huge", serde_json::json!(1e300)),
                        (
                            "escapes",
                            serde_json::json!("引号\"换行\n制表\t反斜杠\\中文"),
                        ),
                    ]),
                ),
                extension_block("x-empty", Map::new()),
                extension_block(
                    "x-nested",
                    ordered_map(&[
                        (
                            "arr",
                            serde_json::json!([null, true, [1, -2, 3.25], {"k": "v"}]),
                        ),
                        (
                            "obj",
                            Value::Object(ordered_map(&[
                                ("second", serde_json::json!(2)),
                                ("first", serde_json::json!(1)),
                            ])),
                        ),
                    ]),
                ),
            ],
            vec![text("重复块"), text("重复块"), text("重复块")],
        ]
    }

    #[test]
    fn estimate_matches_naive_recompute_across_samples() {
        let contexts = sample_contexts();
        for (index, blocks) in contexts.iter().enumerate() {
            let expected = naive_estimate_content(blocks);
            // Cold private cache.
            let mut fresh = EstimateCache::new(64);
            let cold = estimate_content_cached(&mut fresh, blocks);
            // Warm private cache (all hits).
            let warm = estimate_content_cached(&mut fresh, blocks);
            // Shared global cache, called twice through the public API.
            let global_first = estimate_content(blocks);
            let global_second = estimate_content(blocks);
            assert_eq!(cold, expected, "context #{index} cold mismatch");
            assert_eq!(warm, expected, "context #{index} warm mismatch");
            assert_eq!(global_first, expected, "context #{index} global mismatch");
            assert_eq!(
                global_second, expected,
                "context #{index} global repeat mismatch"
            );
        }
    }

    #[test]
    fn number_fragments_never_share_a_cache_entry() {
        let mut cache = EstimateCache::new(64);
        for number in [
            serde_json::json!(42),
            serde_json::json!(42.0),
            serde_json::json!(-0.0),
            serde_json::json!(0.0),
            serde_json::json!(1e300),
        ] {
            let blocks = vec![extension_block(
                "x-number",
                ordered_map(&[("n", number.clone())]),
            )];
            // One shared cache across fragments: an aliasing key would serve
            // the first fragment's price to every later one.
            let cached = estimate_content_cached(&mut cache, &blocks);
            assert_eq!(cached, naive_estimate_content(&blocks));
        }
        // Distinct fragments must have occupied distinct entries.
        assert_eq!(cache.entries.len(), 5);
    }

    #[test]
    fn unchanged_blocks_hit_cache_and_changed_block_recounts() {
        let mut blocks = vec![
            text("alpha"),
            text("beta 🌙"),
            text("gamma"),
            ContentBlock::ToolCall {
                id: "call-9".into(),
                name: "tool".to_string(),
                arguments: "{}".to_string(),
            },
            text("delta"),
        ];
        let mut cache = EstimateCache::new(4_096);

        let first = estimate_content_cached(&mut cache, &blocks);
        assert_eq!(cache.hits, 0, "cold pass must not hit");
        assert_eq!(cache.misses, 5, "cold pass must miss every leaf block");

        let second = estimate_content_cached(&mut cache, &blocks);
        assert_eq!(cache.hits, 5, "warm pass must hit every leaf block");
        assert_eq!(cache.misses, 5);
        assert_eq!(second, first);
        assert_eq!(first, naive_estimate_content(&blocks));

        // Change exactly one block: the other four must still hit.
        let ContentBlock::Text { text } = &mut blocks[2] else {
            panic!("expected a text block");
        };
        text.clear();
        text.push_str("gamma-改");

        let third = estimate_content_cached(&mut cache, &blocks);
        assert_eq!(cache.hits, 9, "four unchanged blocks hit on the third pass");
        assert_eq!(cache.misses, 6, "only the edited block recomputes");
        assert_eq!(third, naive_estimate_content(&blocks));
    }

    #[test]
    fn cache_stays_bounded_and_identity_holds_after_eviction() {
        let blocks: Vec<ContentBlock> = (0..12)
            .map(|index| text(&"块内容 ".repeat(index + 1)))
            .collect();
        let expected = naive_estimate_content(&blocks);
        let mut cache = EstimateCache::new(2);
        for round in 0..4 {
            let total = estimate_content_cached(&mut cache, &blocks);
            assert_eq!(total, expected, "round {round} mismatch after eviction");
            assert!(
                cache.entries.len() <= 2,
                "cache exceeded its entry cap: {}",
                cache.entries.len()
            );
        }
    }

    #[test]
    fn zero_capacity_cache_disables_entries_but_keeps_identity() {
        let blocks = vec![text("a"), text("b"), text("c")];
        let mut cache = EstimateCache::new(0);
        let total = estimate_content_cached(&mut cache, &blocks);
        assert_eq!(total, naive_estimate_content(&blocks));
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn empty_and_single_block_boundaries() {
        let mut cache = EstimateCache::new(16);
        assert_eq!(estimate_content_cached(&mut cache, &[]), 0);
        assert_eq!(naive_estimate_content(&[]), 0);

        let single = vec![text("")];
        assert_eq!(
            estimate_content_cached(&mut cache, &single),
            naive_estimate_content(&single)
        );
        assert_eq!(estimate_content_cached(&mut cache, &single), BLOCK_OVERHEAD);

        let single_tool_result = vec![ContentBlock::ToolResult {
            tool_call_id: "call-0".into(),
            content: Vec::new(),
            is_error: None,
        }];
        assert_eq!(
            estimate_content_cached(&mut cache, &single_tool_result),
            naive_estimate_content(&single_tool_result)
        );
        assert_eq!(
            estimate_content_cached(&mut cache, &single_tool_result),
            BLOCK_OVERHEAD
        );
    }
}
