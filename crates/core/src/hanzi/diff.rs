//! 两段文本的最小前后缀差分。
//!
//! 只回答一件事：**从 `old` 变成 `new`，中间多出来的是哪一段**。
//! 典型用法是同一段落相邻两次快照：
//!   * 纯插入：`今天` → `今天真`，inserted=`真`，removed=空；
//!   * 输入法上屏：`ni'ha'o` → `泥蛤哦`，inserted=`泥蛤哦`，removed=`ni'ha'o`；
//!   * 删除：`今天真` → `今天`，inserted=空，removed=`真`。
//!
//! 差分在 `char` 边界上做（UTF-8 字节切片不会切进汉字中间）。

/// 一次文本变化的差分结果（借用输入的两段文本）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextDiff<'a> {
    /// `new` 中间新出现的那一段（纯插入时就是键入/上屏的内容）。
    pub inserted: &'a str,
    /// `old` 中间被替换掉的那一段（纯插入时为空）。
    pub removed: &'a str,
    /// 两段文本共有、未被改动的字符数（公共前缀 + 公共后缀，不重叠）。
    pub kept_chars: usize,
    /// `old` 被替换/删掉的字符数（即 `removed` 的字符数）。
    pub removed_chars: usize,
}

impl TextDiff<'_> {
    /// `old` 里有多少比例的字符被保留下来（0.0–1.0；`old` 为空时记 1.0）。
    pub fn kept_ratio(&self) -> f64 {
        let total = self.kept_chars + self.removed_chars;
        if total == 0 {
            1.0
        } else {
            self.kept_chars as f64 / total as f64
        }
    }
}

/// 对 `old`/`new` 做最小前后缀差分（按 Unicode 标量值逐字符比较）。
pub fn diff_text<'a>(old: &'a str, new: &'a str) -> TextDiff<'a> {
    if old == new {
        return TextDiff {
            inserted: "",
            removed: "",
            kept_chars: old.chars().count(),
            removed_chars: 0,
        };
    }
    let old_chars: Vec<char> = old.chars().collect();
    let new_chars: Vec<char> = new.chars().collect();
    let min_len = old_chars.len().min(new_chars.len());

    let mut prefix = 0usize;
    while prefix < min_len && old_chars[prefix] == new_chars[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < min_len - prefix
        && old_chars[old_chars.len() - 1 - suffix] == new_chars[new_chars.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_removed_chars = old_chars.len() - prefix - suffix;
    let new_inserted_chars = new_chars.len() - prefix - suffix;
    let old_start = byte_offset_of_char(old, prefix);
    let old_end = byte_offset_of_char(old, prefix + old_removed_chars);
    let new_start = byte_offset_of_char(new, prefix);
    let new_end = byte_offset_of_char(new, prefix + new_inserted_chars);
    TextDiff {
        inserted: &new[new_start..new_end],
        removed: &old[old_start..old_end],
        kept_chars: prefix + suffix,
        removed_chars: old_removed_chars,
    }
}

/// 第 `char_idx` 个字符在 UTF-8 字符串里的字节偏移（越界时返回 `s.len()`）。
fn byte_offset_of_char(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(byte_idx, _)| byte_idx)
        .unwrap_or(s.len())
}
