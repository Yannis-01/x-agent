//! SAM（后缀自动机）重复子串枚举：内容复读检测的算法核心。
//!
//! # 算法
//!
//! 1. 对传入的字符序列建后缀自动机。每个状态代表一族子串，它们共享同一组结束位置
//!    （endpos），其中最长的那个长度为 `len`，出现次数为 `occ`。
//! 2. 按长度计数排序后自长向短把 `occ` 累加到后缀链接，得到每个状态的 endpos 大小。
//! 3. 取 `len >= min_len && occ >= min_occ` 的状态作为候选。候选的最长子串可直接从
//!    状态记录的首次结束位置恢复：`chars[first_pos + 1 - len ..= first_pos]`。
//! 4. 精确评估候选：在文本里找出该子串的全部出现位置，按「相邻间隔」把它们切成链，
//!    链长即有效出现次数；重叠出现不计（起点落在上一次出现内部的直接跳过）。
//!    得分 = 子串字符数 × 链长；要求链长达到 `min_occ` 且得分达到 `min_score`。
//!
//! # 为什么先筛候选再精确评估
//!
//! 保存每个状态的完整 endpos 集合最坏是 O(n²) 内存；只在候选上做一次线性子串扫描
//! （`str::match_indices`）就够了。候选按 `len × occ` 的粗估分排序后取前
//! [`CANDIDATE_LIMIT`] 个，评估工作量与文本长度同阶、与状态数无关。

use super::filters::FalsePositiveFilter;
use context_management_contracts::context::context_loopdetect::SamLayerConfig;

/// 参与精确评估的候选上限。
///
/// 粗估分（长度 × 出现次数）与实际得分（长度 × 链长）的差异只来自间隔断链，排序后的前若干名
/// 已覆盖真正的高分候选；上限让最坏情况下的工作量可预期。
pub(super) const CANDIDATE_LIMIT: usize = 32_usize;

/// 后缀链接的空值：根状态没有后缀链接。
const NONE_LINK: u32 = u32::MAX;

/// 命中的重复子串。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SamRepeat {
    /// 重复出现的子串（代表串，状态上的最长串）。
    pub text: String,
    /// 子串字符数。
    pub len: usize,
    /// 链上的有效出现次数（不计重叠）。
    pub count: u32,
    /// 得分 = 字符数 × 出现次数。
    pub score: u64,
}

/// 后缀自动机的一个状态。
struct State {
    /// 该状态代表的最长子串长度。
    len: u32,
    /// 后缀链接；根状态为 [`NONE_LINK`]。
    link: u32,
    /// endpos 集合大小（出现次数）。
    occ: u32,
    /// 该状态最长子串的一个结束位置（字符下标）。
    first_pos: u32,
    /// 转移边：`(字符 id, 目标状态)`。
    next: Vec<(u32, u32)>,
}

impl State {
    fn new(len: u32, link: u32, first_pos: u32, occ: u32) -> Self {
        Self {
            len,
            link,
            occ,
            first_pos,
            next: Vec::new(),
        }
    }
}

/// 在 `chars` 上找出满足该层参数的最优重复子串。
///
/// `filter` 为 `None` 时跳过误报过滤（稀疏层）。候选一旦被过滤掉就继续看下一个候选，
/// 因此过滤不会把整层判定直接作废。
pub(super) fn find_repeat(
    chars: &[char],
    layer: &SamLayerConfig,
    filter: Option<&FalsePositiveFilter>,
) -> Option<SamRepeat> {
    // 至少要能放下两次出现，否则连窗口原文都不够。
    if layer.min_len < 1_usize || chars.len() < layer.min_len.saturating_mul(2_usize) {
        return None;
    }
    let text: String = chars.iter().collect();
    let mut char_start_bytes = Vec::with_capacity(chars.len());
    let mut offset = 0_usize;
    for ch in chars {
        char_start_bytes.push(offset);
        offset += ch.len_utf8();
    }
    let states = build(chars);
    let occ = occurrence_counts(&states, chars.len());

    // 候选按粗估分（长度 × 出现次数上界）降序，同分时长串优先，保证结果可复现。
    //
    // 出现次数上界取 `min(endpos 大小, 文本长度 / 子串长度)`：重叠出现不计，所以一条子串
    // 最多只有 `n / len` 次非重叠出现。这一步同时剪掉「长串靠重叠堆出来的高 endpos」——它们
    // 的非重叠次数根本不够阈值，粗估分也不会挤掉真正的高分候选。
    let mut candidates: Vec<(u64, u32, usize)> = Vec::new();
    for (index, state) in states.iter().enumerate().skip(1_usize) {
        let len = state.len as usize;
        if len < layer.min_len {
            continue;
        }
        let non_overlapping_bound = occ[index].min(chars.len() / len);
        if non_overlapping_bound < layer.min_occ {
            continue;
        }
        let estimate = (len as u64).saturating_mul(non_overlapping_bound as u64);
        if estimate < layer.min_score {
            continue;
        }
        candidates.push((estimate, state.len, index));
    }
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|left, right| right.cmp(left));
    candidates.truncate(CANDIDATE_LIMIT);

    let mut best: Option<SamRepeat> = None;
    for (_, _, index) in candidates {
        let state = &states[index];
        let len = state.len as usize;
        let end = state.first_pos as usize;
        let Some(start) = end
            .checked_add(1_usize)
            .and_then(|end| end.checked_sub(len))
        else {
            continue;
        };
        if end >= chars.len() {
            continue;
        }
        let candidate: String = chars[start..=end].iter().collect();
        if let Some(filter) = filter
            && filter.is_false_positive(&candidate)
        {
            continue;
        }
        let Some(count) = chain_count(&text, &char_start_bytes, &candidate, len, layer.max_gap)
        else {
            continue;
        };
        if count < layer.min_occ as u32 {
            continue;
        }
        let score = (len as u64).saturating_mul(count as u64);
        if score < layer.min_score {
            continue;
        }
        let replace = match &best {
            None => true,
            Some(current) => (score, len, &candidate) > (current.score, current.len, &current.text),
        };
        if replace {
            best = Some(SamRepeat {
                text: candidate,
                len,
                count,
                score,
            });
        }
    }
    best
}

/// 建后缀自动机。返回的状态表里 0 号是根。
fn build(chars: &[char]) -> Vec<State> {
    let mut states: Vec<State> = Vec::with_capacity(chars.len().saturating_mul(2_usize));
    states.push(State::new(0_u32, NONE_LINK, 0_u32, 0_u32));
    let mut char_ids: std::collections::HashMap<char, u32> = std::collections::HashMap::new();
    let mut last = 0_usize;
    for (pos, &ch) in chars.iter().enumerate() {
        let c = next_char_id(&mut char_ids, ch);
        let cur = states.len();
        let last_len = states[last].len;
        states.push(State::new(
            last_len + 1_u32,
            NONE_LINK,
            u32::try_from(pos).unwrap_or(u32::MAX),
            1_u32,
        ));

        // 沿后缀链接向上补边，直到某个状态已经有这个字符的转移。
        let mut cursor = Some(last);
        while let Some(state) = cursor {
            if get_edge(&states, state, c).is_some() {
                break;
            }
            states[state]
                .next
                .push((c, u32::try_from(cur).unwrap_or(u32::MAX)));
            cursor = link_of(&states, state);
        }

        match cursor {
            None => states[cur].link = 0_u32,
            Some(state) => {
                let Some(target) = get_edge(&states, state, c) else {
                    states[cur].link = 0_u32;
                    last = cur;
                    continue;
                };
                if states[state].len + 1_u32 == states[target].len {
                    states[cur].link = u32::try_from(target).unwrap_or(u32::MAX);
                } else {
                    let clone = states.len();
                    let clone_len = states[state].len + 1_u32;
                    let clone_link = states[target].link;
                    let clone_first = states[target].first_pos;
                    let clone_next = states[target].next.clone();
                    states.push(State::new(clone_len, clone_link, clone_first, 0_u32));
                    // 克隆状态继承 target 的全部转移，否则后续补边会漏掉已有字符。
                    states[clone].next = clone_next;
                    // 把原本指向 target 且对应这个字符的边改指 clone。
                    let mut redirect = Some(state);
                    while let Some(current) = redirect {
                        if get_edge(&states, current, c) != Some(target) {
                            break;
                        }
                        set_edge(&mut states, current, c, clone);
                        redirect = link_of(&states, current);
                    }
                    states[target].link = u32::try_from(clone).unwrap_or(u32::MAX);
                    states[cur].link = u32::try_from(clone).unwrap_or(u32::MAX);
                }
            }
        }
        last = cur;
    }
    states
}

/// 自长向短把出现次数累加到后缀链接，返回每个状态的 endpos 大小。
fn occurrence_counts(states: &[State], max_len: usize) -> Vec<usize> {
    let mut by_len = vec![0_usize; max_len.saturating_add(1_usize)];
    for state in states {
        let len = state.len as usize;
        if len < by_len.len() {
            by_len[len] += 1_usize;
        }
    }
    for index in 1_usize..by_len.len() {
        by_len[index] += by_len[index - 1_usize];
    }
    let mut order = vec![0_usize; states.len()];
    for (index, state) in states.iter().enumerate() {
        let len = state.len as usize;
        if len < by_len.len() {
            by_len[len] -= 1_usize;
            order[by_len[len]] = index;
        }
    }
    let mut occ = vec![0_usize; states.len()];
    for (index, state) in states.iter().enumerate() {
        occ[index] = state.occ as usize;
    }
    for &index in order.iter().rev() {
        let link = states[index].link;
        if link != NONE_LINK {
            let parent = link as usize;
            if parent < occ.len() {
                occ[parent] += occ[index];
            }
        }
    }
    occ
}

/// 统计 `candidate` 在 `text` 里的链长：相邻两次出现之间（以上一次出现的结束为界）的间隔
/// 不超过 `max_gap` 才留在同一条链上；起点落在上一次出现内部的属于重叠，不计。
///
/// 返回 `None` 表示文本里找不到该子串（理论上不会发生，作为防御保留）。
fn chain_count(
    text: &str,
    char_start_bytes: &[usize],
    candidate: &str,
    len: usize,
    max_gap: usize,
) -> Option<u32> {
    let mut chain = 0_usize;
    let mut best = 0_usize;
    let mut chain_end = 0_usize;
    for (byte_offset, _) in text.match_indices(candidate) {
        // 匹配必然落在字符边界上：候选是合法 UTF-8，首字节不可能是续字节。
        let start = char_start_bytes.partition_point(|&offset| offset < byte_offset);
        if chain > 0_usize && start < chain_end {
            continue;
        }
        let gap = start.saturating_sub(chain_end);
        if chain == 0_usize || gap <= max_gap {
            chain += 1_usize;
        } else {
            chain = 1_usize;
        }
        chain_end = start.saturating_add(len);
        best = best.max(chain);
    }
    if best == 0_usize {
        return None;
    }
    Some(u32::try_from(best).unwrap_or(u32::MAX))
}

fn next_char_id(ids: &mut std::collections::HashMap<char, u32>, ch: char) -> u32 {
    if let Some(&id) = ids.get(&ch) {
        return id;
    }
    let id = u32::try_from(ids.len()).unwrap_or(u32::MAX);
    ids.insert(ch, id);
    id
}

fn link_of(states: &[State], state: usize) -> Option<usize> {
    let link = states.get(state)?.link;
    if link == NONE_LINK {
        None
    } else {
        Some(link as usize)
    }
}

fn get_edge(states: &[State], state: usize, c: u32) -> Option<usize> {
    let state = states.get(state)?;
    state
        .next
        .iter()
        .find(|(id, _)| *id == c)
        .map(|(_, target)| *target as usize)
}

fn set_edge(states: &mut [State], state: usize, c: u32, target: usize) {
    if let Some(entry) = states
        .get_mut(state)
        .and_then(|state| state.next.iter_mut().find(|(id, _)| *id == c))
    {
        entry.1 = u32::try_from(target).unwrap_or(u32::MAX);
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_loopdetect/sam.rs"]
mod tests;
