//! 记账面板的跨会话偏好：上次用的分类/渠道、常用模板、月度预算。
//!
//! 从前这三组值住在插件自己的 `state.json`（`data/plugins/state/accounting_plugin/state.json`）：
//! Lua 只管 `focusflow.store.get/set`，落盘、去抖、越界键的拦截都在宿主那一头。插件系统要拆，
//! 页面状态得有自己的家，于是有了 `data/accounting_prefs.json`（与记账库同级，跟着数据目录搬家）。
//!
//! 三条刻意保留的口径：
//! 1. **旧文件一个字节都不动**：迁移只读旧文件、写新文件，用户在 `data/plugins` 里的东西不受影响；
//! 2. **读不动要说出来**：模板与预算各留一句 `*_gap`（与 Lua 的 `tpl_gap` / `budget_gap` 同一族），
//!    否则「读失败」在页面上就是「我从没设过预算」—— 本仓为这一族吃过好几回；
//! 3. **坏条目逐条跳过并计数**：模板缺名称/金额/类型、或超过 20 条一律不收，留下的才是能一键记账的。
//!
//! 瞬时状态（弹窗开关、草稿、子页、结果文本）**不在这里**：那是页面自己的事，关面板就清。

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use crate::paths;

/// 新文件落点：`<data_home>/data/accounting_prefs.json`。
pub fn path() -> std::path::PathBuf {
    paths::data_dir().join("accounting_prefs.json")
}

/// 迁移来源的插件 stem（就是被原生页顶掉的那份 `accounting_plugin.lua`）。
pub const LEGACY_STEM: &str = "accounting_plugin";

/// 常用模板上限（与 Lua 的 `TPL_MAX` 同一数：20 条，再多按坏条目跳过）。
pub const TPL_MAX: usize = 20;

/// 文件版本：将来换存储形状时按它区分。现在只有 1。
const VERSION: u32 = 1;

/// 一条常用模板：一键记固定的一笔。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Template {
    pub name: String,
    #[serde(rename = "type")]
    pub rtype: String,
    pub amount: f64,
    pub item: String,
    pub cat: String,
    pub sub: String,
}

impl Template {
    /// 从磁盘上的一条读出来；读不懂（缺名称/金额/类型）就是 `None`，由调用方计入跳过数。
    fn from_value(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let name = obj.get("name").and_then(Value::as_str).unwrap_or_default();
        let item = obj.get("item").and_then(Value::as_str).unwrap_or_default();
        let amount = obj.get("amount").and_then(num).unwrap_or(0.0);
        let rtype = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        if name.is_empty() || item.is_empty() || amount <= 0.0 {
            return None;
        }
        if !matches!(rtype, "支出" | "收入") {
            return None;
        }
        Some(Self {
            name: name.to_string(),
            rtype: rtype.to_string(),
            amount,
            item: item.to_string(),
            cat: str_of(obj.get("cat")),
            sub: str_of(obj.get("sub")),
        })
    }
}

/// 月度预算：每月同一份、只算支出；可以只有总预算，也可以只有分类预算。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Budget {
    pub total: f64,
    pub cats: BTreeMap<String, f64>,
}

/// 记账面板需要跨会话记住的全部东西。
#[derive(Debug, Clone, PartialEq)]
pub struct Prefs {
    /// 「支出」/「收入」—— 只认这两个值，别的写法退回默认。
    pub last_type: String,
    pub last_cat: String,
    pub last_sub: String,
    pub last_store: String,
    pub templates: Vec<Template>,
    pub budget: Budget,
    /// 「模板这一轮没读全」的说法（空串 = 全读出来了），页面上要看得见。
    pub template_gap: String,
    /// 预算那一半的同款说法。
    pub budget_gap: String,
    /// 写屏障：读盘/迁移在哪一步失败就记下原因（None = 这份偏好可写回）。
    ///
    /// 为什么需要它：旧 plugin_store 读失败后进 Load::Failed，之后每次 set() 都返回错误、
    /// 一个字节都不写；新写法原先只留两句 *_gap，内存里是默认值而 save() 照样 atomic_write
    /// 整份 —— 用户坏了一次文件，之后记一笔账或改个预算就把模板、预算、上次分类一起覆盖成
    /// 默认值，连旧 state.json 也不会再触发迁移（新文件已经存在了）。
    pub write_blocked: Option<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            last_type: "支出".to_string(),
            last_cat: String::new(),
            last_sub: String::new(),
            last_store: String::new(),
            templates: Vec::new(),
            budget: Budget::default(),
            template_gap: String::new(),
            budget_gap: String::new(),
            write_blocked: None,
        }
    }
}

/// 读偏好：新文件在就用它；不在就试一次旧 `state.json` 的迁移。
///
/// 任何读失败都退回默认值 + 留下一句 `*_gap`，绝不因为偏好读不动而挡住记账。
pub fn load() -> Prefs {
    let p = path();
    match std::fs::read_to_string(&p) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(v) => from_value(&v, &p),
            Err(e) => unreadable(&p, &e.to_string()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => migrate(),
        Err(e) => unreadable(&p, &e.to_string()),
    }
}

impl Prefs {
    /// 写回整个文件（模板/预算/上次分类这三类改动都走这里）。
    ///
    /// 失败只交回原因，由页面拼成「模板没存下来：…」这种句子：
    /// 一句悄悄丢掉的话，第二天就会变成「我没设过预算吗」。
    pub fn save(&self) -> Result<(), String> {
        // 写屏障：读盘失败之后内存里这份是默认值，落盘就等于用空模板/空预算/空上次分类
        // 覆盖用户那份。用户要能自己修回来（改好或删掉文件后重启），所以这里只拒绝、不修。
        if let Some(why) = &self.write_blocked {
            return Err(format!(
                "{why}；为避免把模板、预算和上次分类覆盖成默认值，这次没有写盘。\
                 修好或删掉它之后重启程序再保存"
            ));
        }
        let disk = Disk {
            version: VERSION,
            last_type: &self.last_type,
            last_cat: &self.last_cat,
            last_sub: &self.last_sub,
            last_store: &self.last_store,
            templates: &self.templates,
            budget: BudgetOut {
                total: self.budget.total,
                cats: &self.budget.cats,
            },
        };
        let json = serde_json::to_string_pretty(&disk).map_err(|e| format!("序列化失败：{e}"))?;
        crate::config::atomic_write(&path(), &json).map_err(|e| format!("{e}"))
    }
}

/// 新文件不存在时的一次性迁移：读旧 `state.json` → 校验 → 写新文件 → 旧文件原样留着。
fn migrate() -> Prefs {
    let legacy = paths::plugin_state_path(LEGACY_STEM).join("state.json");
    match std::fs::read_to_string(&legacy) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(v) => {
                let prefs = from_value(&v, &legacy);
                // 旧文件读不懂（根不是对象）：不拿默认值生成新文件。生成了就等于「迁移已完成」，
                // 旧文件从此再也不会被读 —— 用户那份还在，却再也用不上。
                if prefs.write_blocked.is_some() {
                    tracing::warn!(
                        "记账偏好没有迁移：旧 {} 读不懂（{}）；旧文件保留，下一轮再试",
                        legacy.display(),
                        prefs.write_blocked.as_deref().unwrap_or("")
                    );
                    return prefs;
                }
                match prefs.save() {
                    Ok(()) => tracing::info!(
                        "记账偏好已从插件 state.json 迁到 {}（旧文件保留）",
                        path().display()
                    ),
                    // 写不进去不是致命错：这一轮用内存里这份，下一轮再试（旧文件还在）。
                    Err(e) => tracing::warn!(
                        "记账偏好迁移写盘失败（{}）：{e} —— 本轮用内存里的那份，旧文件保留",
                        path().display()
                    ),
                }
                prefs
            }
            Err(e) => unreadable(&legacy, &e.to_string()),
        },
        // 旧文件本来就没有 = 新用户，不需要说任何话。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Prefs::default(),
        Err(e) => unreadable(&legacy, &e.to_string()),
    }
}

/// 读不动的统一出口：默认值 + 模板/预算各一句（与 Lua 的 store 失败同款两句话）。
fn unreadable(where_path: &std::path::Path, why: &str) -> Prefs {
    tracing::warn!("记账偏好读不出来（{}）：{why}", where_path.display());
    blocked(where_path, why)
}

/// 读不动时造的那份偏好：默认值 + 两句 gap + 写屏障。
///
/// 写屏障里带读不动的**位置与原因**：页面只能把 save() 交回的这一句拼在「模板没存下来：」
/// 后面，读不到具体原因的话，用户就只剩下「存不进去」这一条无从修起的提示。
fn blocked(where_path: &std::path::Path, why: &str) -> Prefs {
    Prefs {
        template_gap: format!("模板这次没读出来：{why}"),
        budget_gap: format!("预算这次没读出来：{why}"),
        write_blocked: Some(format!("{} 这次读不出来（{why}）", where_path.display())),
        ..Prefs::default()
    }
}

/// 把一份 JSON 值按 Lua 的口径读成偏好（迁移与日常读盘共用）。
fn from_value(v: &Value, where_path: &std::path::Path) -> Prefs {
    let mut prefs = Prefs::default();
    let Some(obj) = v.as_object() else {
        // 不是对象：旧 plugin_store 判成读取失败（Lua 里 type(v) ~= "table" 的那几支）。
        // 原先静默返回默认值 —— 而「文件里是一份 JSON、只是形状不对」恰恰是下一次保存会覆盖掉它的形状。
        let kind = json_kind(v);
        tracing::warn!(
            "记账偏好内容不是一个对象（{}）：读到{kind}",
            where_path.display()
        );
        return blocked(where_path, &format!("内容不是 JSON 对象（读到{kind}）"));
    };
    // 两大组值的容器类型不对同样不是「从没设过」：只静默退回空表，下一次保存就会把
    // 用户那份（哪怕只是形状手滑写错）覆盖掉。与根不是对象同一道待遇：说清哪里不对、
    // 留写屏障，修好或删掉文件重启前不写盘。
    for (field, expected, ok) in [
        (
            "templates",
            "数组",
            obj.get("templates").map(Value::is_array),
        ),
        ("budget", "对象", obj.get("budget").map(Value::is_object)),
    ] {
        let Some(value) = obj.get(field) else {
            continue;
        };
        if ok == Some(true) {
            continue;
        }
        let why = format!("{field} 字段应为{expected}，实际是{}", json_kind(value));
        tracing::warn!(
            "记账偏好文件的字段形状不对（{}）：{why}",
            where_path.display()
        );
        return blocked(where_path, &why);
    }
    if let Some(budget) = obj.get("budget") {
        if let Some(why) = budget_shape_issue(budget) {
            tracing::warn!(
                "记账偏好文件的预算形状不对（{}）：{why}",
                where_path.display()
            );
            return blocked(where_path, &why);
        }
    }
    if let Some(t @ ("支出" | "收入")) = obj.get("last_type").and_then(Value::as_str) {
        prefs.last_type = t.to_string();
    }
    prefs.last_cat = str_of(obj.get("last_cat"));
    prefs.last_sub = str_of(obj.get("last_sub"));
    prefs.last_store = str_of(obj.get("last_store"));
    prefs.templates = templates_from(obj.get("templates"), &mut prefs.template_gap);
    prefs.budget = budget_from(obj.get("budget"));
    prefs
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "布尔值",
        Value::Number(_) => "数字",
        Value::String(_) => "字符串",
        Value::Array(_) => "数组",
        Value::Object(_) => "对象",
    }
}

/// 预算对象里的两个子字段形状：容器类型不对或 total 不是有限数字（数字串也收）。
/// 负数仍按原口径归 0，不在这里挡；`cats` 内单条值仍按旧口径逐条筛选。
fn budget_shape_issue(v: &Value) -> Option<String> {
    let obj = v.as_object()?;
    if let Some(total) = obj.get("total") {
        let valid = match total {
            Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
            Value::String(s) => s.trim().parse::<f64>().ok().is_some_and(f64::is_finite),
            _ => false,
        };
        if !valid {
            return Some(format!(
                "budget.total 应为数字，实际是{}（数字串也行）",
                json_kind(total)
            ));
        }
    }
    if let Some(cats) = obj.get("cats") {
        if !cats.is_object() {
            return Some(format!("budget.cats 应为对象，实际是{}", json_kind(cats)));
        }
    }
    None
}

/// 模板数组：逐条校验、超过上限的按坏条目计。
fn templates_from(v: Option<&Value>, gap: &mut String) -> Vec<Template> {
    let Some(Value::Array(items)) = v else {
        return Vec::new();
    };
    let mut out: Vec<Template> = Vec::new();
    let mut dropped = 0usize;
    for item in items {
        match Template::from_value(item) {
            Some(t) if out.len() < TPL_MAX => out.push(t),
            _ => dropped += 1,
        }
    }
    if dropped > 0 {
        push_gap(
            gap,
            &format!("有 {dropped} 条模板读不懂（缺名称/金额/类型，或超过 {TPL_MAX} 条），已跳过"),
        );
    }
    out
}

/// 预算对象：总预算负数/非有限数归 0；分类值只收大于 0 的。
fn budget_from(v: Option<&Value>) -> Budget {
    let mut budget = Budget::default();
    let Some(obj) = v.and_then(Value::as_object) else {
        return budget;
    };
    if let Some(total) = obj.get("total").and_then(num) {
        if total >= 0.0 {
            budget.total = total;
        }
    }
    if let Some(Value::Object(cats)) = obj.get("cats") {
        for (name, val) in cats {
            if name.is_empty() {
                continue;
            }
            if let Some(n) = num(val) {
                if n > 0.0 {
                    budget.cats.insert(name.clone(), n);
                }
            }
        }
    }
    budget
}

/// 同一条 gap 只拼一次（与 Lua 的 `tpl_bad` 末尾那个「；」同一形态）。
fn push_gap(gap: &mut String, why: &str) {
    if gap.is_empty() {
        gap.push_str(why);
    } else {
        gap.push('；');
        gap.push_str(why);
    }
}

/// Lua 的 `type(v) == "string"` 那几支：非字符串一律当空串。
fn str_of(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or_default().to_string()
}

/// Lua 的 `tonumber(...) or 0`：数字与数字串都收，非有限数（inf/NaN）不算数。
fn num(v: &Value) -> Option<f64> {
    let n = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    n.is_finite().then_some(n)
}

/// 落盘的形状（键名与旧 `state.json` 保持一致，方便对账与手工修）。
#[derive(Serialize)]
struct Disk<'a> {
    version: u32,
    last_type: &'a str,
    last_cat: &'a str,
    last_sub: &'a str,
    last_store: &'a str,
    templates: &'a [Template],
    budget: BudgetOut<'a>,
}

#[derive(Serialize)]
struct BudgetOut<'a> {
    total: f64,
    cats: &'a BTreeMap<String, f64>,
}

#[cfg(test)]
mod tests;
