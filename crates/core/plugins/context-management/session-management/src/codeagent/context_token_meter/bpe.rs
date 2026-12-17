//! 紧凑 BPE 编码器：只保留估算需要的 ranks 与预分词正则。
//!
//! tiktoken-rs 的 `CoreBPE` 会同时持有 `encoder`、`decoder` 和 `sorted_token_bytes`，
//! 而估算路径只调用 `encode_ordinary`；后两者只在 decode 与 unstable 编码时使用。
//! 本模块把词表压成「单 arena + 按 hash 排序的 `(hash, offset, rank)` 索引」，只留下
//! 计数需要的数据：arena 约等于词表文本长度，索引每条 12 字节。
//!
//! 计数口径与 tiktoken-rs 的 `encode_ordinary` 保持一致：先按预分词正则切分，命中整词
//! 直接计 1，否则按 BPE 合并出最少 token。合并算法移植自 tiktoken 的堆式实现，合并顺序
//! 相同（rank 小者优先、同 rank 取较小起点）。

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::Mutex;

use fancy_regex::Regex;
use tiktoken_rs::Rank;

/// 一条索引：同一 hash 的条目相邻存放，字节长度由相邻 `offset` 推导。
#[derive(Clone, Copy)]
struct Entry {
    hash: u32,
    offset: u32,
    rank: Rank,
}

/// BPE 合并的滚动状态：一个片段从 `start` 到 `end`，以及它和右邻可合并的 rank。
struct State {
    prev: usize,
    end: usize,
    next_end: usize,
    next_rank: Rank,
    cur_rank: Rank,
}

/// 待合并的候选：按 rank 升序、同 rank 按起点升序出堆。
#[derive(Clone, Copy, Eq, PartialEq)]
struct Merge {
    start: usize,
    rank: Rank,
}

impl Ord for Merge {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .rank
            .cmp(&self.rank)
            .then_with(|| other.start.cmp(&self.start))
    }
}

impl PartialOrd for Merge {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 紧凑 BPE：arena 存放全部 token 字节，索引按 hash 排序。
pub(crate) struct BpeEncoder {
    regex: Mutex<Regex>,
    arena: Box<[u8]>,
    entries: Box<[Entry]>,
    single_ranks: [Rank; 256],
}

impl BpeEncoder {
    /// 从 tiktoken 词表文本（每行 `<base64 token> <rank>`）构建编码器。
    pub(crate) fn from_vocabulary(vocabulary: &str, pattern: &str) -> Result<Self, String> {
        let pending = parse_vocabulary(vocabulary)?;
        let regex = Regex::new(pattern).map_err(|error| format!("compile bpe pattern: {error}"))?;
        let mut arena = Vec::new();
        let mut entries = Vec::with_capacity(pending.len());
        let mut single_ranks = [Rank::MAX; 256];
        for (hash, bytes, rank) in pending {
            if bytes.len() == 1 {
                single_ranks[usize::from(bytes[0])] = rank;
            }
            let offset =
                u32::try_from(arena.len()).map_err(|_| "bpe arena exceeds 4 GiB".to_owned())?;
            arena.extend_from_slice(&bytes);
            entries.push(Entry { hash, offset, rank });
        }
        Ok(Self {
            regex: Mutex::new(regex),
            arena: arena.into_boxed_slice(),
            entries: entries.into_boxed_slice(),
            single_ranks,
        })
    }

    /// 词表条目数（供诊断与日志使用）。
    pub(crate) fn vocabulary_len(&self) -> usize {
        self.entries.len()
    }

    /// 索引 + arena 的字节数（供内存断言与诊断使用）。
    #[cfg(test)]
    pub(crate) fn byte_len(&self) -> usize {
        self.arena.len() + self.entries.len() * std::mem::size_of::<Entry>()
    }

    /// 与 `CoreBPE::encode_ordinary` 等价的 token 数；词表或正则不可用时为 `None`。
    pub(crate) fn count(&self, text: &str) -> Option<u64> {
        if text.is_empty() {
            return Some(0);
        }
        let regex = self.regex.lock().ok()?;
        let mut total = 0_u64;
        for capture in regex.find_iter(text) {
            let piece = capture.ok()?.as_str().as_bytes();
            total = total.checked_add(self.piece_tokens(piece)?)?;
        }
        Some(total)
    }

    /// 单个 piece 的 token 数：整词命中计 1，否则走 BPE 合并。
    fn piece_tokens(&self, piece: &[u8]) -> Option<u64> {
        match piece.len() {
            0 => Some(0),
            1 => {
                let rank = self.single_ranks[usize::from(piece[0])];
                (rank != Rank::MAX).then_some(1_u64)
            }
            _ => {
                if self.rank_of(piece).is_some() {
                    return Some(1);
                }
                self.merge_count(piece)
            }
        }
    }

    /// 按 hash 索引查找 token 的 rank；同 hash 的条目逐条比较字节以处理碰撞。
    fn rank_of(&self, bytes: &[u8]) -> Option<Rank> {
        let hash = hash_bytes(bytes);
        let mut index = self.entries.partition_point(|entry| entry.hash < hash);
        while let Some(entry) = self.entries.get(index) {
            if entry.hash != hash {
                break;
            }
            let start = usize::try_from(entry.offset).ok()?;
            let end = self
                .entries
                .get(index + 1)
                .map_or(self.arena.len(), |next| next.offset as usize);
            if start <= end && self.arena.get(start..end) == Some(bytes) {
                return Some(entry.rank);
            }
            index += 1;
        }
        None
    }

    /// BPE 合并计数：堆式合并，返回合并后的片段数。
    fn merge_count(&self, piece: &[u8]) -> Option<u64> {
        let length = piece.len();
        if length < 2 {
            return Some(length as u64);
        }
        let mut state = Vec::with_capacity(length);
        state.push(State {
            prev: usize::MAX,
            end: 1,
            next_end: 2,
            next_rank: Rank::MAX,
            cur_rank: Rank::MAX,
        });
        let mut heap = BinaryHeap::with_capacity(length);
        for index in 0..length - 1 {
            if let Some(rank) = self.rank_of(&piece[index..index + 2]) {
                heap.push(Merge { start: index, rank });
                state[index].next_rank = rank;
            }
            state.push(State {
                prev: index,
                end: index + 2,
                next_end: index + 3,
                next_rank: Rank::MAX,
                cur_rank: Rank::MAX,
            });
        }
        while let Some(left) = heap.pop() {
            if left.rank == Rank::MAX {
                break;
            }
            if left.rank != state[left.start].next_rank {
                continue;
            }
            let left_start = left.start;
            let right_start = state[left_start].end;
            let right_end = state[left_start].next_end;
            let right_next_end = state[right_start].next_end;
            state[left_start].cur_rank = state[left_start].next_rank;
            state[left_start].end = right_end;
            self.push_merge(&mut state, &mut heap, left_start, right_next_end, piece);
            if right_end < state.len() {
                state[right_end].prev = left_start;
            }
            if left_start > 0 {
                let previous = state[left_start].prev;
                self.push_merge(&mut state, &mut heap, previous, right_end, piece);
            }
            state[right_start].next_rank = Rank::MAX;
        }
        let mut segments = 0_u64;
        let mut cursor = 0_usize;
        while cursor < state.len() {
            let end = state[cursor].end;
            if end <= cursor || end > length {
                return None;
            }
            if state[cursor].cur_rank == Rank::MAX {
                self.rank_of(&piece[cursor..end])?;
            }
            segments += 1;
            cursor = end;
        }
        Some(segments)
    }

    /// 登记或作废 `start` 与右邻的候选合并。
    fn push_merge(
        &self,
        state: &mut [State],
        heap: &mut BinaryHeap<Merge>,
        start: usize,
        next_end: usize,
        piece: &[u8],
    ) {
        state[start].next_end = next_end;
        state[start].next_rank = Rank::MAX;
        if next_end <= piece.len()
            && let Some(rank) = self.rank_of(&piece[start..next_end])
        {
            heap.push(Merge { start, rank });
            state[start].next_rank = rank;
        }
    }
}

/// 解析 tiktoken 词表文本并做重复检查。
fn parse_vocabulary(vocabulary: &str) -> Result<Vec<(u32, Vec<u8>, Rank)>, String> {
    let mut pending = Vec::new();
    for (index, line) in vocabulary.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let number = index + 1;
        let mut fields = line.split_ascii_whitespace();
        let token = fields
            .next()
            .ok_or_else(|| format!("missing token on vocabulary line {number}"))?;
        let rank = fields
            .next()
            .ok_or_else(|| format!("missing rank on vocabulary line {number}"))?;
        let rank: Rank = rank
            .parse()
            .map_err(|_| format!("invalid rank on vocabulary line {number}: {rank}"))?;
        let bytes = decode_base64(token)
            .ok_or_else(|| format!("invalid base64 token on vocabulary line {number}"))?;
        pending.push((hash_bytes(&bytes), bytes, rank));
    }
    if pending.is_empty() {
        return Err("glm4 vocabulary is empty".to_owned());
    }
    pending.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    for pair in pending.windows(2) {
        if pair[0].0 == pair[1].0 && pair[0].1 == pair[1].1 {
            return Err(format!("duplicate token with hash {:#010x}", pair[0].0));
        }
    }
    Ok(pending)
}

/// 标准 base64 解码（tiktoken 词表的 token 均为标准字母表 + `=` 填充）。
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut buffer = 0_u32;
    let mut bits = 0_u32;
    let mut decoded = Vec::with_capacity(input.len() * 3 / 4);
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            decoded.push((buffer >> bits) as u8);
        }
    }
    Some(decoded)
}

/// FNV-1a 32 位：词表用短字节串，足够分散且无额外依赖。
fn hash_bytes(bytes: &[u8]) -> u32 {
    let mut hash = 0x811C_9DC5_u32;
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193_u32);
    }
    hash
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_token_meter/bpe.rs"]
mod tests;
