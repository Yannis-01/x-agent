//! Conditional rule glob matching.

fn normalize_separators(text: &str) -> String {
    let normalized = text.trim().replace('\\', "/");
    let trimmed = normalized.strip_prefix("./").unwrap_or(&normalized);
    let compact = trimmed.trim_matches('/').to_owned();
    if cfg!(windows) {
        compact.to_ascii_lowercase()
    } else {
        compact
    }
}

fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_owned()];
    };
    let Some(close_rel) = pattern[open + 1_usize..].find('}') else {
        return vec![pattern.to_owned()];
    };
    let close = open + 1_usize + close_rel;
    let prefix = &pattern[..open];
    let suffix = &pattern[close + 1_usize..];
    let inner = &pattern[open + 1_usize..close];
    let mut expanded = Vec::new();
    for option in inner.split(',') {
        let candidate = format!("{prefix}{option}{suffix}");
        expanded.extend(expand_braces(&candidate));
    }
    expanded
}

fn match_segment(pattern: &str, segment: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = segment.chars().collect();
    let mut memo = vec![vec![None; s.len() + 1_usize]; p.len() + 1_usize];
    fn go(p: &[char], s: &[char], i: usize, j: usize, memo: &mut Vec<Vec<Option<bool>>>) -> bool {
        if let Some(value) = memo[i][j] {
            return value;
        }
        let result = if i == p.len() {
            j == s.len()
        } else if p[i] == '*' {
            go(p, s, i + 1_usize, j, memo) || (j < s.len() && go(p, s, i, j + 1_usize, memo))
        } else if p[i] == '?' {
            j < s.len() && go(p, s, i + 1_usize, j + 1_usize, memo)
        } else if p[i] == '[' {
            match_class(p, s, i, j, memo)
        } else {
            j < s.len() && p[i] == s[j] && go(p, s, i + 1_usize, j + 1_usize, memo)
        };
        memo[i][j] = Some(result);
        result
    }
    go(&p, &s, 0_usize, 0_usize, &mut memo)
}

fn match_class(
    p: &[char],
    s: &[char],
    i: usize,
    j: usize,
    memo: &mut Vec<Vec<Option<bool>>>,
) -> bool {
    if j >= s.len() {
        return false;
    }
    let Some(end_rel) = p[i + 1_usize..].iter().position(|c| *c == ']') else {
        return p[i] == s[j] && go_class_tail(p, s, i, j, memo);
    };
    let end = i + 1_usize + end_rel;
    let mut negated = false;
    let mut start = i + 1_usize;
    if start < end && (p[start] == '!' || p[start] == '^') {
        negated = true;
        start += 1_usize;
    }
    let mut matched = false;
    let mut index = start;
    while index < end {
        if index + 2_usize < end && p[index + 1_usize] == '-' {
            if p[index] <= s[j] && s[j] <= p[index + 2_usize] {
                matched = true;
            }
            index += 3_usize;
        } else {
            if p[index] == s[j] {
                matched = true;
            }
            index += 1_usize;
        }
    }
    if negated {
        matched = !matched;
    }
    matched && go_after_class(p, s, end + 1_usize, j + 1_usize, memo)
}

fn go_class_tail(
    p: &[char],
    s: &[char],
    i: usize,
    j: usize,
    memo: &mut Vec<Vec<Option<bool>>>,
) -> bool {
    go_after_class(p, s, i + 1_usize, j + 1_usize, memo)
}

fn go_after_class(
    p: &[char],
    s: &[char],
    i: usize,
    j: usize,
    memo: &mut Vec<Vec<Option<bool>>>,
) -> bool {
    fn go(p: &[char], s: &[char], i: usize, j: usize, memo: &mut Vec<Vec<Option<bool>>>) -> bool {
        if i == p.len() {
            return j == s.len();
        }
        if p[i] == '*' {
            return go(p, s, i + 1_usize, j, memo)
                || (j < s.len() && go(p, s, i, j + 1_usize, memo));
        }
        if p[i] == '?' {
            return j < s.len() && go(p, s, i + 1_usize, j + 1_usize, memo);
        }
        if p[i] == '[' {
            return match_class(p, s, i, j, memo);
        }
        j < s.len() && p[i] == s[j] && go(p, s, i + 1_usize, j + 1_usize, memo)
    }
    go(p, s, i, j, memo)
}

fn match_segments(pattern: &[&str], path: &[&str]) -> bool {
    let mut dp = vec![vec![false; path.len() + 1_usize]; pattern.len() + 1_usize];
    dp[0][0] = true;
    for i in 0_usize..=pattern.len() {
        for j in 0_usize..=path.len() {
            if !dp[i][j] {
                continue;
            }
            if i < pattern.len() && pattern[i] == "**" {
                dp[i + 1_usize][j] = true;
                if j < path.len() {
                    dp[i][j + 1_usize] = true;
                }
            } else if i < pattern.len() && j < path.len() && match_segment(pattern[i], path[j]) {
                dp[i + 1_usize][j + 1_usize] = true;
            }
        }
    }
    dp[pattern.len()][path.len()]
}

/// Match one path against a glob pattern.
pub fn match_glob(pattern: &str, path: &str) -> bool {
    let pattern = normalize_separators(pattern);
    let path = normalize_separators(path);
    if pattern.is_empty() || path.is_empty() {
        return false;
    }
    for expanded in expand_braces(&pattern) {
        let pattern_segments: Vec<&str> = expanded.split('/').filter(|s| !s.is_empty()).collect();
        let path_segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if match_segments(&pattern_segments, &path_segments) {
            return true;
        }
    }
    false
}
