//! Lua 源码扫描与控件解析：抹注释/长字符串、取顶层声明、把 Lua 表解析成 Widget。
//! 从 `manager/mod.rs` 抽出（O1.2 生产段按域拆），逻辑未改。

use super::*;

/// 把 Lua 源码里**不是代码**的部分抹掉：`--` 行注释、`--[[ ]]` / `[==[ ]==]` 块注释、
/// `[[ ]]` 长字符串。目标是让"这一行的第一个代码记号"这件事可以用**列号**回答：
/// - 整段正好从行首开始 → 直接删掉（调用处连它后面的空白一起吞掉），于是
///   `--[[ 说明 ]] PLUGIN_NAME = "值"` 这种"注释打头、后面跟着真声明"的一行仍算顶层；
/// - 否则等长换成空格（保住后面那些字节的列号）；
/// - 换行一律原样保留：行号不能错位，而块注释/长字符串**内部**那些顶在第 0 列的
///   假赋值整段都在被抹掉的区间里，这正是这一轮要挡掉的东西。
///
/// 为什么不写成"正经的 Lua 词法分析器"：这里只需要回答"这一行是不是顶层的
/// `KEY = "字面量"`"，而扫错名字的代价已经写在 `PluginManager::scan_meta` 上了。
/// 引号内的 `--` 不当注释（`PLUGIN_DESC = "a -- b"` 整值被抹掉就是假阴性）；
/// 单行字符串到行尾还没闭合时后半段原样保留（半截文件本来就语法错，别再把手上
/// 唯一一处真名字也吃掉）。所有切片走 `.get()`：读的是外部文件，release 是 abort。
pub(crate) fn strip_lua_non_code(src: &str) -> String {
    let b = src.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    // 刚删掉一段行首的注释/长字符串：连它后面到下一个代码记号之间的空白一起吞
    let mut swallow = false;
    while i < b.len() {
        match b[i] {
            b'-' if b.get(i + 1) == Some(&b'-') => {
                // `--[[ … ]]` 抹到配平的 `]==]`（没有结尾就是文件被写坏，抹到文件尾）；
                // `-- …` 抹到行尾（换行本身留着）。
                let end = match long_bracket_open(b, i + 2) {
                    Some((level, after)) => {
                        long_bracket_close_from(b, after, level).unwrap_or(b.len())
                    }
                    None => newline_from(b, i).unwrap_or(b.len()),
                };
                swallow = blank_non_code(&mut out, &b[i..end]);
                i = end;
            }
            b'[' if long_bracket_open(b, i).is_some() => {
                // 长字符串里的 `PLUGIN_NAME = "…"` 是数据，不是声明
                let (level, after) = long_bracket_open(b, i).expect("上面刚判定过是长括号");
                let end = long_bracket_close_from(b, after, level).unwrap_or(b.len());
                swallow = blank_non_code(&mut out, &b[i..end]);
                i = end;
            }
            q @ (b'"' | b'\'') => {
                // 字符串照原样保留（值正是我们要取的东西），整段"吃掉"不再往里看
                swallow = false;
                out.push(q);
                let mut j = i + 1;
                while let Some(&x) = b.get(j) {
                    if x == b'\\' {
                        out.push(x);
                        if let Some(&y) = b.get(j + 1) {
                            out.push(y);
                        }
                        j += 2;
                        continue;
                    }
                    j += 1;
                    out.push(x);
                    if x == b'\n' || x == q {
                        break; // 闭合，或这一行根本没闭合
                    }
                }
                i = j;
            }
            b' ' | b'\t' if swallow => {
                i += 1;
            }
            c => {
                swallow = false;
                out.push(c);
                i += 1;
            }
        }
    }
    // 正常一定解得开（只写 ASCII 空白 + 原文的合法片段）；解不开也不 panic，退化成 lossy。
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// 把一段"不是代码"的字节追加进 `out`（见 [`strip_lua_non_code`] 的两种形状）。
/// 返回 `true` = 这一段是从行首整段删掉的，后面的空白该一起吞掉。
pub(super) fn blank_non_code(out: &mut Vec<u8>, chunk: &[u8]) -> bool {
    if out.last().is_none_or(|&c| c == b'\n') {
        out.extend(chunk.iter().copied().filter(|&c| c == b'\n'));
        true
    } else {
        out.extend(chunk.iter().map(|&c| if c == b'\n' { b'\n' } else { b' ' }));
        false
    }
}

/// `i` 处是否是长括号起始 `[[` / `[=[` / `[==[`…：返回 (等号个数, 起始标记之后的下标)。
pub(super) fn long_bracket_open(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if b.get(i) != Some(&b'[') {
        return None;
    }
    let mut j = i + 1;
    let mut level = 0usize;
    while b.get(j) == Some(&b'=') {
        level += 1;
        j += 1;
    }
    if b.get(j) == Some(&b'[') {
        Some((level, j + 1))
    } else {
        None
    }
}

/// 从 `i` 起找配平的长括号结束标记 `]` + `=`×level + `]`，返回其之后的下标。
pub(super) fn long_bracket_close_from(b: &[u8], mut i: usize, level: usize) -> Option<usize> {
    loop {
        i = b.get(i..)?.iter().position(|&c| c == b']')? + i;
        let mut j = i + 1;
        let mut n = 0usize;
        while b.get(j) == Some(&b'=') {
            n += 1;
            j += 1;
        }
        if n == level && b.get(j) == Some(&b']') {
            return Some(j + 1);
        }
        i += 1;
    }
}

/// `i` 起第一个换行的下标（`None` = 到文件尾）。
pub(super) fn newline_from(b: &[u8], i: usize) -> Option<usize> {
    Some(b.get(i..)?.iter().position(|&c| c == b'\n')? + i)
}

/// 从一行**已抹掉注释**的 Lua 代码里取顶层元数据赋值 `KEY = "值"`（取不到 `None`）。
///
/// 刻意不做转义、不接受 `[[长字符串]]` 当值、也不接受 `KEY = 变量` 这类计算值：
/// 元数据这几个字段就是给人看的名字/简介/版本，扫不到时调用方回退成文件名，
/// 换来的是"列表刷新绝不执行插件代码"。
///
/// 两条判据都是为了"别把假名字当真的"（旧实现都不挡）：
/// - **不 trim 行首空白**：带缩进说明它写在某个块里，函数体里的
///   `PLUGIN_NAME = "…"` 只是个局部变量，加载后 `read_meta` 从 globals 里取不到它；
/// - **不接受 `local KEY = …`**：`local` 的同样不会成为全局变量。
pub(super) fn top_level_string_assign(line: &str, key: &str) -> Option<String> {
    let after_key = line.strip_prefix(key)?.trim_start();
    let value = after_key.strip_prefix('=')?.trim_start();
    let quote = *value.as_bytes().first()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let inner = value.get(1..)?;
    let end = inner.find(quote as char)?;
    Some(inner.get(..end)?.to_string())
}

/// 从一行**已抹掉注释**的 Lua 代码里取顶层整数赋值 `KEY = 123`（取不到 `None`）。
///
/// 与 [`top_level_string_assign`] 同一套纪律（不 trim 行首 ⇒ 挡掉函数体里的缩进赋值，
/// `strip_prefix(key)` 挡掉 `local KEY = …`），并且**只认裸的十进制整数**（可带一个负号）：
/// `PLUGIN_API = "2"` / `= 2.0` / `= 2 + 0` 一律算没声明。理由写在那两条缺省折叠里 ——
/// 加载侧读的是 Lua 整数，两侧认得动的项目必须完全一样，否则同一份文件两处折成两个值。
///
/// 负号**要认**：`PLUGIN_REFRESH_MS = -5` 是"写了但写坏了"，扫出来才谈得上出声一句；
/// 当成没声明的话，症状恰恰是作者最难受的那种（改了文件，屏上毫无反应）。
/// 折叠规则本身（负数 ⇒ 缺省 0）在 [`build_manifest`]，两侧共用。
pub(super) fn top_level_int_assign(line: &str, key: &str) -> Option<i64> {
    let after_key = line.strip_prefix(key)?.trim_start();
    let value = after_key.strip_prefix('=')?.trim_start();
    let digits = value.strip_prefix('-').unwrap_or(value);
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    value.parse::<i64>().ok()
}

/// 一行里出现的引号串内容（`{ "a", 'b' }` → `["a", "b"]`）。
///
/// 注释与长字符串早就被 `strip_lua_non_code` 处理过了，这里只看引号；
/// 反斜杠按 Lua 的转义吃掉下一个字符（`{ "a\"b" }` 不至于在 `\"` 中间断开）。
pub(super) fn quoted_strings_in(seg: &str) -> Vec<String> {
    let b = seg.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let q = b[i];
        if q != b'"' && q != b'\'' {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let mut piece = Vec::new();
        loop {
            match b.get(j) {
                None => break, // 这行没闭合：这段不要（半截文件本来就不是声明）
                Some(&b'\\') => {
                    if let Some(&c) = b.get(j + 1) {
                        piece.push(c);
                    }
                    j += 2;
                }
                Some(&c) if c == q => break, // 闭合
                Some(&c) => {
                    piece.push(c);
                    j += 1;
                }
            }
        }
        if j < b.len() && b[j] == q {
            if let Ok(s) = String::from_utf8(piece) {
                out.push(s);
            }
            i = j + 1;
            continue;
        }
        // 没找到闭合引号：整段放弃，别把行尾的半个串当成声明
        return out;
    }
    out
}

/// 从**已抹掉注释**的源码里取顶层表赋值 `KEY = { "a", "b" }` 的字符串项（取不到 `None`）。
///
/// 表可以跨行（作者们真会把它写成多行），但起始那一行仍受顶层纪律约束：从第 0 列起正好是
/// `KEY = {`，`local` 与缩进都不算。只在这一处开始往后读，读到配平的 `}` 为止；
/// 读不到 `}`（文件被写坏）当"没声明"，交缺省值 —— 加载侧遇到同样的半截表也拿不到东西。
/// 这一行是不是顶层的 `KEY = {`：是就交出花括号之后剩下的那段。
pub(super) fn table_opened_at(line: &str, key: &str) -> Option<String> {
    let after_key = line.strip_prefix(key)?.trim_start();
    let value = after_key.strip_prefix('=')?.trim_start();
    value.strip_prefix('{').map(|s| s.to_string())
}

/// 某个声明字段落在**原文件**的第几行（1 起）。
///
/// 传进来的必须是 [`strip_lua_non_code`] 之后的那一份：它把注释与长字符串整段抹成空格，
/// 但**逐字保住换行**（`blank_non_code` 只把非代码段里的 `\n` 原样吐回去），所以行号与
/// 原文件一一对应。判据用上面那三个顶层赋值谓词，与加载侧同一份规则 —— 校验器报的行号
/// 若与加载侧认的赋值不是同一行，作者就会照着错的那一行改。
pub(crate) fn field_line(code: &str, key: &str) -> Option<usize> {
    code.lines().enumerate().find_map(|(i, line)| {
        (top_level_string_assign(line, key).is_some()
            || top_level_int_assign(line, key).is_some()
            || table_opened_at(line, key).is_some())
        .then_some(i + 1)
    })
}

pub(super) fn top_level_table_strings(code: &str, key: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = code.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let Some(mut buf) = table_opened_at(lines[i], key) else {
            i += 1;
            continue;
        };
        let mut items = Vec::new();
        loop {
            match buf.find('}') {
                Some(close) => {
                    items.extend(quoted_strings_in(&buf[..close]));
                    return Some(items);
                }
                None => {
                    items.extend(quoted_strings_in(&buf));
                    i += 1;
                    let Some(next) = lines.get(i) else {
                        return None; // 表没闭合 = 文件被写坏，按"没声明"折回缺省
                    };
                    buf = next.to_string();
                }
            }
        }
    }
    None
}

/// 解析 Lua 表的 options 数组为 (value, label) 列表。
pub(super) fn parse_options(t: &mlua::Table) -> mlua::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    if let Ok(opts) = t.get::<mlua::Table>("options") {
        for (_, o) in opts.pairs::<mlua::Value, mlua::Table>().flatten() {
            out.push((
                o.get::<String>("value").unwrap_or_default(),
                o.get::<String>("label").unwrap_or_default(),
            ));
        }
    }
    Ok(out)
}

/// 内嵌控件解析失败：跳过它，但要说清为什么（与顶层那条 `跳过无法解析的控件` 同一口径）。
///
/// 顶层三年前踩过一次"静默丢掉"，内嵌那两处（`row.children` 与 `modal_form.widgets`）
/// 当时没跟着改：插件作者把上一行的 row 塞进新 row、或子控件的 `type` 打错一个字母，
/// 界面上就是少一块，而插件行不报红、日志里一个字都没有。
pub(super) fn skip_nested_widget(where_: &str, e: mlua::Error) {
    tracing::warn!("跳过无法解析的{where_}内嵌控件: {e}");
}

/// 弹窗缺 `id` 时按位置派生一个**稳定**的 id。
///
/// 前端把"哪个弹窗是开着的"记在 `openModals` 这把集合里，键就是元素的 DOM id；
/// `id` 为空时它退到 `"pf-modal-" + Math.random()` —— 于是每 2 秒一次的插件数据推送
/// 都会重画出一个新 id，正在填的弹窗下一次推送就自己关掉了（用户看到的是"填了一半没了"）。
/// 派生值只依赖控件在列表里的位置，同一份视图每轮渲染都一样的 ⇒ 稳定。
pub(super) fn modal_id(raw: mlua::Result<String>, auto_id: &str) -> String {
    let raw = raw.unwrap_or_default();
    if raw.trim().is_empty() {
        format!("pf-modal-{auto_id}")
    } else {
        raw
    }
}

/// 解析 Lua 表为声明式控件。
///
/// `auto_id` 是这一格在列表里的位置串（顶层 `w0`、弹窗内嵌 `w0m1`、行内 `w0r2`），
/// 只给"没写 id 的弹窗"派生稳定 id 用（见 [`modal_id`]）。
pub(super) fn parse_widget(
    w: &mlua::Table,
    depth: u32,
    auto_id: &str,
) -> mlua::Result<crate::plugins::Widget> {
    // 深度闸：`modal_form.widgets` 与 `row.children` 是递归下降解析的，而插件表是
    // **外部数据**。没有上限时一句 `local w={type="row",children={}}; w.children[1]=w`
    // 就成了自引用 → 递归无界 → 打穿线程栈。栈溢出是 SIGSEGV：不走 panic hook
    // （那场给 hook 加 flush 也救不了这条），release 又是 abort + 无控制台，
    // 用户看到的是"双击没反应/开着开着就没了"，连一行死因都没有。
    // 无环但要撞上限也只需要几千层，插件作者手滑（把上一行的 row 塞进新 row）即可命中。
    if depth > MAX_WIDGET_DEPTH {
        return Err(mlua::Error::RuntimeError(format!(
            "控件嵌套超过 {MAX_WIDGET_DEPTH} 层，已停止解析该控件（疑似自引用的控件表）"
        )));
    }
    let wtype: String = w.get("type")?;
    use crate::plugins::{FormField, Widget, MAX_CHART_POINTS};
    match wtype.as_str() {
        "label" => Ok(Widget::Label(w.get("text").unwrap_or_default())),
        "heading" => Ok(Widget::Heading(w.get("text").unwrap_or_default())),
        "keyvalue" => Ok(Widget::KeyValue(
            w.get("key").unwrap_or_default(),
            w.get("value").unwrap_or_default(),
        )),
        "separator" => Ok(Widget::Separator),
        "textarea" => Ok(Widget::TextArea(w.get("text").unwrap_or_default())),
        "textinput" => Ok(Widget::TextInput {
            field: w.get("field").unwrap_or_default(),
            label: w
                .get("label")
                .or_else(|_| w.get("text"))
                .unwrap_or_default(),
            value: w.get("value").unwrap_or_default(),
        }),
        "button" => Ok(Widget::Button {
            id: w.get("id").unwrap_or_default(),
            text: w.get("text").unwrap_or_default(),
            disabled: w.get("disabled").unwrap_or(false),
            modal: w.get::<Option<String>>("modal").unwrap_or(None),
            sel: w.get("sel").unwrap_or(false),
            group: w.get("group").unwrap_or_default(),
        }),
        "select" => Ok(Widget::Select {
            field: w.get("field").unwrap_or_default(),
            label: w
                .get("label")
                .or_else(|_| w.get("text"))
                .unwrap_or_default(),
            value: w.get("value").unwrap_or_default(),
            options: parse_options(w)?,
            refresh: w.get("refresh").unwrap_or(false),
        }),
        "modal_form" => {
            let mut fields = Vec::new();
            if let Ok(fields_val) = w.get::<mlua::Table>("fields") {
                for (_, f) in fields_val.pairs::<mlua::Value, mlua::Table>().flatten() {
                    fields.push(FormField {
                        kind: f.get("kind").unwrap_or_else(|_| "text".into()),
                        field: f.get("field").unwrap_or_default(),
                        label: f.get("label").unwrap_or_default(),
                        value: f.get("value").unwrap_or_default(),
                        options: parse_options(&f)?,
                        refresh: f.get("refresh").unwrap_or(false),
                    });
                }
            }
            // 弹窗内自定义操作按钮（(动作 id, 文字)）
            let mut buttons = Vec::new();
            if let Ok(btns_val) = w.get::<mlua::Table>("buttons") {
                for (_, b) in btns_val.pairs::<mlua::Value, mlua::Table>().flatten() {
                    buttons.push((
                        b.get::<String>("id").unwrap_or_default(),
                        b.get::<String>("text").unwrap_or_default(),
                    ));
                }
            }
            // 弹窗主体内嵌控件（表格等）
            let mut widgets = Vec::new();
            if let Ok(ws_val) = w.get::<mlua::Table>("widgets") {
                for (i, (_, c)) in ws_val
                    .pairs::<mlua::Value, mlua::Table>()
                    .flatten()
                    .enumerate()
                {
                    match parse_widget(&c, depth + 1, &format!("{auto_id}m{i}")) {
                        Ok(widget) => widgets.push(widget),
                        Err(e) => skip_nested_widget("弹窗", e),
                    }
                }
            }
            Ok(Widget::ModalForm {
                id: modal_id(w.get("id"), auto_id),
                title: w.get("title").unwrap_or_default(),
                submit: w.get("submit").unwrap_or_default(),
                submit_text: w.get("submit_text").unwrap_or_default(),
                cancel: w.get("cancel").unwrap_or_default(),
                content: w.get("content").unwrap_or_default(),
                open: w.get("open").unwrap_or(false),
                fields,
                buttons,
                widgets,
            })
        }
        "row" => {
            let mut children = Vec::new();
            if let Ok(children_val) = w.get::<mlua::Table>("children") {
                for (i, (_, c)) in children_val
                    .pairs::<mlua::Value, mlua::Table>()
                    .flatten()
                    .enumerate()
                {
                    match parse_widget(&c, depth + 1, &format!("{auto_id}r{i}")) {
                        Ok(widget) => children.push(widget),
                        Err(e) => skip_nested_widget("行", e),
                    }
                }
            }
            Ok(Widget::Row { children })
        }
        "pager" => Ok(Widget::Pager {
            page: w.get("page").unwrap_or(1),
            pages: w.get("pages").unwrap_or(1),
            total: w.get("total").unwrap_or(0),
            prev_id: w.get("prev").unwrap_or_default(),
            next_id: w.get("next").unwrap_or_default(),
        }),
        "table" => {
            let headers: Vec<String> = w.get("headers").unwrap_or_default();
            let mut rows = Vec::new();
            if let Ok(rows_val) = w.get::<mlua::Table>("rows") {
                for (_, row) in rows_val.pairs::<mlua::Value, mlua::Table>().flatten() {
                    let mut cols = Vec::new();
                    for (_, v) in row.pairs::<mlua::Value, mlua::Value>().flatten() {
                        if let Ok(s) = v.to_string() {
                            cols.push(s);
                        }
                    }
                    rows.push(cols);
                }
            }
            let ids: Vec<String> = w
                .get::<Vec<mlua::Value>>("ids")
                .unwrap_or_default()
                .iter()
                .map(|v| match v {
                    mlua::Value::Integer(n) => n.to_string(),
                    mlua::Value::String(s) => s.to_string_lossy().to_string(),
                    mlua::Value::Number(f) => (*f as i64).to_string(),
                    _ => v.to_string().unwrap_or_default(),
                })
                .collect();
            let mut actions = Vec::new();
            if let Ok(actions_val) = w.get::<mlua::Table>("actions") {
                for (_, a) in actions_val.pairs::<mlua::Value, mlua::Table>().flatten() {
                    actions.push((
                        a.get::<String>("prefix").unwrap_or_default(),
                        a.get::<String>("text").unwrap_or_default(),
                    ));
                }
            }
            Ok(Widget::Table {
                headers,
                rows,
                ids,
                actions,
                group: w.get("group").unwrap_or_default(),
                onselect: w.get("onselect").unwrap_or_default(),
            })
        }
        "chart" => {
            let mut labels = lua_text_list(w, "labels");
            let (raw_points, dropped) = lua_number_list(w, "points");
            if dropped > 0 && notice_once(&format!("chart-drop:{auto_id}:{dropped}")) {
                tracing::warn!(
                    "图表控件（{auto_id}）里有 {dropped} 个值不是数，已跳过、其余照常画 —— \
                     points 要给一串数字（{MAX_CHART_POINTS} 个以内）"
                );
            }
            // 标签按**位置**跟着点走：先让标签序列与原始点等长（多出来的头部标签是更早的
            // 点，与夹头同一口径；缺的位置留空），再跟着点一起被过滤、被夹头。
            // 从前是"先丢坏值、再按长度把标签从头砍一刀"——中间跳过一格坏值时，后面每个
            // 标签都前移一位，5 那根柱子顶着本该属于坏值那一格的标签。
            if labels.len() > raw_points.len() {
                labels.drain(..labels.len() - raw_points.len());
            }
            let offset = raw_points.len().saturating_sub(labels.len());
            let mut points: Vec<i64> = Vec::with_capacity(raw_points.len());
            let mut kept_labels: Vec<String> = Vec::with_capacity(raw_points.len());
            for (i, p) in raw_points.iter().enumerate() {
                let Some(v) = p else { continue };
                points.push(*v);
                kept_labels.push(
                    i.checked_sub(offset)
                        .and_then(|k| labels.get(k))
                        .cloned()
                        .unwrap_or_default(),
                );
            }
            let mut labels = kept_labels;
            // 上限挂在解析这一头，且夹的是**开头**：趋势图被夹掉的一定是最早那几个，
            // 留最近这段才是读者要看的那一段（夹尾部等于把最新数据藏起来）。
            if points.len() > MAX_CHART_POINTS {
                let over = points.len() - MAX_CHART_POINTS;
                points.drain(..over);
                // 过滤之后标签与点一一对应，夹头必须夹同样多格。
                labels.drain(..over);
                if notice_once(&format!("chart-cap:{auto_id}:{}", over + MAX_CHART_POINTS)) {
                    tracing::warn!(
                        "图表控件（{auto_id}）交了 {} 个点，只画最近 {MAX_CHART_POINTS} 个\
                         （夹掉最早的 {over} 个）：横轴范围请由插件自己收窄，别指望宿主画得下",
                        over + MAX_CHART_POINTS
                    );
                }
            }
            Ok(Widget::Chart {
                kind: w.get("kind").unwrap_or_default(),
                labels,
                points,
            })
        }
        _ => Ok(Widget::Label(format!("[未知控件: {wtype}]"))),
    }
}

/// 把 Lua 那一侧「一串文本」读成 `Vec<String>`：逐个元素自己转，**不按整表转**。
///
/// 整表 `w.get::<Vec<String>>("labels")` 在作者把横轴写成 `{1, 2, 3}`（日序号，很常见的写法）
/// 时整串转换失败，而这一族全都是 `.unwrap_or_default()` 的口径 —— 于是一格都不剩，
/// 症状是图画出来了、横轴空白，面板一句话不说。逐个转把"这一项不是文本"只算在它自己头上：
/// 数字变成自己的十进制文本，其它项照常。
pub(super) fn lua_text_list(w: &mlua::Table, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(list) = w.get::<mlua::Table>(key) else {
        return out;
    };
    for (_, v) in list.pairs::<mlua::Value, mlua::Value>().flatten() {
        out.push(match v {
            mlua::Value::String(s) => s.to_string_lossy().to_string(),
            mlua::Value::Integer(n) => n.to_string(),
            mlua::Value::Number(f) => f.to_string(),
            other => other.to_string().unwrap_or_default(),
        });
    }
    out
}

/// 把 Lua 那一侧「一串数值」读成 `Vec<i64>`，并交回**丢掉了几个不是数的元素**。
///
/// 与 [`lua_text_list`] 同一理由：整表转 `Vec<i64>` 会因为其中一个 `"12 万"`（作者从
/// 展示文本里抄来的）而一个都不剩，画出来是一张「暂无数据」的空图，而盘上明明有值。
/// 布尔/nil/表 这些是真的当不成数，丢掉并交回个数，由调用方出声。
/// 读一串数：`None` 是"这一项不是数"（这一格跳过，但**位置留着**）。
///
/// 为什么保留下标：图表的标签与点是按位置配对的。只交回"留下来的值"时，中间跳过一个
/// 坏值之后标签就无从知道该跟哪一格走 —— 调用方只能按长度把标签从头砍一刀，于是坏值
/// 之后每个标签都前移一位（5 那根柱子顶着 7 的标签）。
pub(super) fn lua_number_list(w: &mlua::Table, key: &str) -> (Vec<Option<i64>>, usize) {
    let mut out = Vec::new();
    let mut dropped = 0usize;
    let Ok(list) = w.get::<mlua::Table>(key) else {
        return (out, dropped);
    };
    for (_, v) in list.pairs::<mlua::Value, mlua::Value>().flatten() {
        let n = match v {
            mlua::Value::Integer(i) => Some(i),
            // 小数按既有那把尺子截断（表格读数把 Number 也 `as i64`），不另发明四舍五入
            mlua::Value::Number(f) => Some(f as i64),
            mlua::Value::String(s) => s.to_string_lossy().trim().parse::<i64>().ok(),
            _ => None,
        };
        match n {
            Some(v) => out.push(Some(v)),
            None => {
                out.push(None);
                dropped += 1;
            }
        }
    }
    (out, dropped)
}
