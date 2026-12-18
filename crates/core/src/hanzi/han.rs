//! 汉字判定与计数。
//!
//! 口径是 **Unicode Script=Han**（与 `docs`/README 里写的「汉字上屏数」一致）：
//! 只看字符码点本身，不做中文分词，也不把标点、数字、拉丁字母、假名算进来。
//! 区间取自 Unicode `Scripts.txt`（latest，2026-12 抓取）里所有 `; Han` 的码点，
//! 相邻区间已合并：共 21 段，含扩展区 B–I 与兼容表意文字补充区。
//!
//! 生僻字（扩展区）在 Rust 里是单个 `char`（UTF-16 代理对会被解码成一个码点），
//! 因此按 `chars()` 数正好一字算一个；按 UTF-16 长度数会把它们算成两个，不采用。

/// 这个字符是不是 Unicode Han 文字。
///
/// 说明：日文汉字、朝鲜汉字与国字（如 `働`）同属 Han，字符层面无法再按语言区分；
/// `々`（U+3005）等 Han script 的记号也按 Unicode 口径计入。
pub fn is_han(c: char) -> bool {
    matches!(
        c as u32,
        0x2E80..=0x2E99
            | 0x2E9B..=0x2EF3
            | 0x2F00..=0x2FD5
            | 0x3005
            | 0x3007
            | 0x3021..=0x3029
            | 0x3038..=0x303B
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFA6D
            | 0xFA70..=0xFAD9
            | 0x16FE2..=0x16FE3
            | 0x16FF0..=0x16FF6
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B81E
            | 0x2B820..=0x2CEAD
            | 0x2CEB0..=0x2EBE0
            | 0x2EBF0..=0x2EE5D
            | 0x2F800..=0x2FA1D
            | 0x30000..=0x3134A
            | 0x31350..=0x33479
    )
}

/// 一段文本里的汉字个数（按 Unicode 码点，一个汉字算 1）。
pub fn count_han(text: &str) -> usize {
    text.chars().filter(|&c| is_han(c)).count()
}
