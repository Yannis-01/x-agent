//! 历史 UUID 的紧凑 Bloom 预筛：冷启动写侧初始化不再为正份历史构建大哈希表。
//!
//! 只用于判断「历史里是否可能出现该 uuid」：Bloom 为否一定不存在；为是再按目标 uuid
//! 做一次精确扫描确认并取首个修订号。内存约为文件大小的 0.8%（1GiB 约 10MiB）。

use serde_json::Value;

use super::identity::uuid_fingerprint;

const HASHES: u32 = 4;
const BITS_PER_RECORD: usize = 24;
const ESTIMATED_LINE_BYTES: u64 = 300;

#[derive(Debug, Default)]
pub(crate) struct UuidBloom {
    words: Vec<u64>,
}

impl Clone for UuidBloom {
    fn clone(&self) -> Self {
        Self {
            words: self.words.clone(),
        }
    }
}

impl UuidBloom {
    pub(crate) fn for_file_len(file_len: u64) -> Self {
        let estimated = usize::try_from((file_len / ESTIMATED_LINE_BYTES).max(16)).unwrap_or(16);
        Self::for_records(estimated)
    }

    pub(crate) fn for_records(records: usize) -> Self {
        let bits = records.max(16).saturating_mul(BITS_PER_RECORD).max(1024);
        let words = bits.div_ceil(64);
        Self {
            words: vec![0_u64; words],
        }
    }

    pub(crate) fn add_uuid(&mut self, uuid: &str) {
        let hash = uuid_fingerprint(uuid);
        let bit_len = self.words.len().saturating_mul(64);
        if bit_len == 0 {
            return;
        }
        for round in 0..HASHES {
            let index = bit_index(hash, round, bit_len);
            self.words[index / 64] |= 1_u64 << (index % 64);
        }
    }

    pub(crate) fn add_entry(&mut self, entry: &Value) {
        if let Some(uuid) = entry
            .get("uuid")
            .and_then(Value::as_str)
            .filter(|uuid| !uuid.is_empty())
        {
            self.add_uuid(uuid);
        }
    }

    pub(crate) fn may_contain_uuid(&self, uuid: &str) -> bool {
        let bit_len = self.words.len().saturating_mul(64);
        if bit_len == 0 {
            return false;
        }
        let hash = uuid_fingerprint(uuid);
        (0..HASHES).all(|round| {
            let index = bit_index(hash, round, bit_len);
            self.words[index / 64] & (1_u64 << (index % 64)) != 0
        })
    }
}

fn bit_index(hash: u64, round: u32, bit_len: usize) -> usize {
    let mixed = splitmix64(
        hash.wrapping_add(
            u64::from(round)
                .wrapping_add(1)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15),
        ),
    );
    (mixed as usize) % bit_len
}

fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}
