//! 剪贴板文本加工（从 `clipboard/mod.rs` 抽出，逻辑未改）。
//!
//! `Transform` 是弹窗里的"去首尾空白 / 合并空白 / URL 去追踪 / JSON 美化 / 大小写"。
//! 纯文本变换，不碰库、不碰剪贴板；何时提供哪几项由 UI 决定。

// ---------------------------------------------------------------------------
// 文本加工
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transform {
    Trim,
    CollapseWhitespace,
    StripTracking,
    PrettyJson,
    Upper,
    Lower,
}

impl Transform {
    pub const ALL: [Transform; 6] = [
        Transform::Trim,
        Transform::CollapseWhitespace,
        Transform::StripTracking,
        Transform::PrettyJson,
        Transform::Upper,
        Transform::Lower,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Transform::Trim => "去首尾空白",
            Transform::CollapseWhitespace => "合并空白与空行",
            Transform::StripTracking => "URL 去追踪参数",
            Transform::PrettyJson => "JSON 美化",
            Transform::Upper => "转大写",
            Transform::Lower => "转小写",
        }
    }

    pub fn apply(self, text: &str) -> Result<String, String> {
        match self {
            Transform::Trim => Ok(text.trim().to_string()),
            Transform::CollapseWhitespace => Ok(collapse_whitespace(text)),
            Transform::StripTracking => Ok(strip_tracking(text)),
            Transform::PrettyJson => serde_json::from_str::<serde_json::Value>(text)
                .map_err(|e| format!("不是合法 JSON：{e}"))
                .and_then(|v| {
                    serde_json::to_string_pretty(&v).map_err(|e| format!("JSON 格式化失败：{e}"))
                }),
            Transform::Upper => Ok(text.to_uppercase()),
            Transform::Lower => Ok(text.to_lowercase()),
        }
    }
}

fn collapse_whitespace(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let joined = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !joined.is_empty() {
            out.push(joined);
        }
    }
    out.join("\n")
}

fn is_tracking_key(key: &str) -> bool {
    key.starts_with("utm_")
        || matches!(
            key,
            "fbclid" | "gclid" | "yclid" | "msclkid" | "mc_eid" | "mc_cid" | "igshid"
        )
}

/// 文字里出现这些标点时，URL 到这儿就结束了：后面那半句不是查询参数。
fn is_url_stop(c: char) -> bool {
    matches!(
        c,
        ',' | ';'
            | '"'
            | '\''
            | '<'
            | '>'
            | ')'
            | ']'
            | '}'
            | '\u{0060}'
            | '（'
            | '［'
            | '【'
            | '《'
            | '「'
            | '『'
            | '“'
            | '‘'
            | '，'
            | '。'
            | '；'
            | '：'
            | '！'
            | '？'
            | '、'
            | '）'
            | '】'
            | '》'
            | '」'
            | '』'
            | '”'
            | '’'
    )
}

/// 追踪参数的值里，哪些字符算「URL 查询串的一部分」。
///
/// 按 RFC 3986 的 query 字符集（`pchar / "/" / "?"`）来认：浏览器复制出来的参数值
/// 是 ASCII / 百分号编码形态，落在集合外的字符（中文正文、`]`、`}`、反引号……）
/// 是紧贴 URL 后面的人话，拆掉追踪参数时必须留在原位，不能跟着被删。
fn is_query_value_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '-' | '.'
                | '_'
                | '~'
                | '!'
                | '$'
                | '&'
                | '\''
                | '('
                | ')'
                | '*'
                | '+'
                | ','
                | ';'
                | '='
                | ':'
                | '@'
                | '/'
                | '?'
                | '%'
        )
}

/// 追踪参数的值里，从哪儿开始不再是参数而是紧贴的正文（没有就是 `None`）。
///
/// 只认「以一个合法参数值字符开头、以非法字符结尾」这种尾巴：`utm_source=x看看`
/// 的值是 `x看看`，正文是 `看看`。整段都是非 ASCII（`utm_source=看看`）时无法与
/// 真正的非 ASCII 参数值区分，按参数值整段丢掉（保持旧口径）。
fn trailing_prose_start(value: &str) -> Option<usize> {
    let valid_len = value
        .char_indices()
        .take_while(|(_, c)| is_query_value_char(*c))
        .map(|(i, c)| i + c.len_utf8())
        .last()
        .unwrap_or(0);
    if valid_len == 0 || valid_len >= value.len() {
        return None;
    }
    Some(valid_len)
}

/// 只改一个词里的 URL：没带追踪参数就原样返回 `None`。
fn strip_tracking_in_word(word: &str) -> Option<String> {
    let q = word.find('?')?;
    // `#` 之前的那一段才是 HTTP 查询串。`#` 出现在 `?` 前面时，这个问号已经在
    // fragment 里（哈希路由 `#/route?utm_source=…` 就是这种形状），拆掉的会是页面
    // 自己的路由参数而不是追踪参数 —— 原样返回，不许改。
    let hash = match word.find('#') {
        Some(h) if h < q => return None,
        Some(h) => h,
        None => word.len(),
    };
    let base = &word[..q];
    let query = &word[q + 1..hash];
    let frag = &word[hash..];
    let pairs: Vec<&str> = query.split('&').collect();
    let last_non_empty = pairs.iter().rposition(|p| !p.is_empty());
    let mut kept: Vec<&str> = Vec::new();
    let mut removed = false;
    let mut prose = "";
    for (i, pair) in pairs.iter().copied().enumerate() {
        // `?utm_source=x&` 这类尾随空项：丢掉追踪参数后不能留下一个孤零零的 `?`/`&`。
        if pair.is_empty() {
            continue;
        }
        let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
        if is_tracking_key(&key) {
            removed = true;
            // 被拆掉的参数若是最后一个，它值尾紧贴的正文（`x看看` 的 `看看`）要留下。
            if Some(i) == last_non_empty {
                if let Some((_, value)) = pair.split_once('=') {
                    if let Some(cut) = trailing_prose_start(value) {
                        prose = &value[cut..];
                    }
                } else if let Some(cut) = trailing_prose_start(pair) {
                    // `?utm_source看看`：没有 `=` 时追踪键名后面紧贴的正文同样要留下
                    // （键名本身只可能是 ASCII；非 ASCII 尾巴是紧贴 URL 的人话）。
                    prose = &pair[cut..];
                }
            }
            continue;
        }
        kept.push(pair);
    }
    if !removed {
        return None;
    }
    let mut out = String::with_capacity(word.len());
    out.push_str(base);
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    out.push_str(prose);
    out.push_str(frag);
    Some(out)
}

fn strip_tracking(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    // 逐行、逐词处理：查询串只到空白或标点为止，URL 后面的字与后续行都不是
    // 参数，不能被当成查询串一起扔掉。
    for line in text.split_inclusive('\n') {
        let (body, newline) = match line.strip_suffix('\n') {
            Some(body) => (body, "\n"),
            None => (line, ""),
        };
        let mut rebuilt = String::with_capacity(body.len());
        let mut line_changed = false;
        let mut idx = 0;
        while idx < body.len() {
            let ch = body[idx..].chars().next().expect("idx 落在字符边界上");
            if ch.is_whitespace() || is_url_stop(ch) {
                rebuilt.push(ch);
                idx += ch.len_utf8();
                continue;
            }
            let start = idx;
            while idx < body.len() {
                let c = body[idx..].chars().next().expect("idx 落在字符边界上");
                if c.is_whitespace() || is_url_stop(c) {
                    break;
                }
                idx += c.len_utf8();
            }
            match strip_tracking_in_word(&body[start..idx]) {
                Some(word) => {
                    rebuilt.push_str(&word);
                    line_changed = true;
                }
                None => rebuilt.push_str(&body[start..idx]),
            }
        }
        if line_changed {
            changed = true;
            out.push_str(&rebuilt);
            out.push_str(newline);
        } else {
            out.push_str(line);
        }
    }
    if changed {
        out
    } else {
        text.to_string()
    }
}
