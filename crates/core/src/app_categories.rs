//! 应用归类（F-3 V1）：把应用名映射到「专注 / 中性 / 分心」三类。
//!
//! 存储：`data/app_categories.json`，形如 `{ "code.exe": "productive" }`。纯文本、可直接
//! 手改；与 `device_aliases.json` 同一族 —— 它在 `data/` 下、随数据目录整体迁移，
//! `--reset` 与按日期清理都不碰它，备份时另存一份 `backup/focusflow_categories_*.json`。
//!
//! 判定是**用户的主观归类**，不是程序替人打分：三类之外还有"没归类"这个正常状态，
//! 分析页必须把未归类单独列一桶，不许默认塞进"中性"或折成 0%。
//!
//! 写盘纪律（与别名表同一套）：读-改-写串行；原子替换；文件损坏时原文另存
//! `.json.bad` 再从空表开始，**另存失败则拒绝写回**（原文只剩这一份）；
//! 文件被占用/权限不足（读不出但内容可能完好）时同样**拒绝写回**，
//! 免得一次归类把其余全部归类抹掉。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::paths;

/// 三个归类。字面量与 JSON 文件里的一致（英文小写），屏上另有中文标签。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Productive,
    Neutral,
    Distracting,
}

impl Category {
    pub const ALL: [Category; 3] = [
        Category::Productive,
        Category::Neutral,
        Category::Distracting,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Category::Productive => "productive",
            Category::Neutral => "neutral",
            Category::Distracting => "distracting",
        }
    }

    /// 屏上那两个字（行内标签、分析页页签都用它）。
    pub fn label(self) -> &'static str {
        match self {
            Category::Productive => "专注",
            Category::Neutral => "中性",
            Category::Distracting => "分心",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "productive" => Some(Category::Productive),
            "neutral" => Some(Category::Neutral),
            "distracting" => Some(Category::Distracting),
            _ => None,
        }
    }
}

/// 归类表（应用名 → 三类之一）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    map: BTreeMap<String, Category>,
}

impl Table {
    pub fn get(&self, app: &str) -> Option<Category> {
        self.map.get(app).copied()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, Category)> {
        self.map.iter().map(|(k, v)| (k.as_str(), *v))
    }
}

/// 一次读取的结局：表 + 一句给人看的话（`None` = 一切正常）。
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub table: Table,
    /// 文件损坏/读不出来时的那句提示；界面上要能看见（"归类没生效"与"你没有归类"
    /// 在屏上长得一模一样，不说出来就没人知道该去修文件）。
    pub note: Option<String>,
}

pub fn file_path() -> PathBuf {
    paths::data_dir().join("app_categories.json")
}

/// 读取归类表。文件不存在是正常状态（返回空表、无提示）。
pub fn load() -> Loaded {
    match try_read(&file_path()) {
        Read::Good(good) => Loaded {
            table: Table { map: good.map },
            note: None,
        },
        Read::Broken { saved: true } => Loaded {
            table: Table::default(),
            note: Some(
                "应用归类文件损坏，已把原文另存为 app_categories.json.bad；这一轮按未归类显示"
                    .to_string(),
            ),
        },
        // 留档失败时不能再说「已另存」：原文此刻只剩原文件这一份，下一次写回已被拒绝，
        // 但用户得知道要先让目录可写/手动备份，否则以为 `.bad` 里已经有一份。
        Read::Broken { saved: false } => Loaded {
            table: Table::default(),
            note: Some(format!(
                "应用归类文件损坏，且原文另存为 {} 失败；为免覆盖唯一一份可手工修复的原文，\
                 这一轮只按未归类显示、不写回文件（文件位置 {}）",
                file_path().with_extension("json.bad").display(),
                file_path().display()
            )),
        },
        Read::Unreadable => Loaded {
            table: Table::default(),
            note: Some(
                "应用归类文件这一轮读不出来（可能被同步盘/杀软短暂占用），先按未归类显示；\
                 不会覆盖文件，稍后自动重读"
                    .to_string(),
            ),
        },
    }
}

/// 把某个应用归类；返回归类后的总数。空白应用名直接拒绝（它不可能出现在排行里）。
pub fn set(app: &str, category: Category) -> anyhow::Result<usize> {
    let app = normalize_app(app)?;
    let _serial = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = file_path();
    let mut good = match try_read(&path) {
        Read::Good(g) => g,
        Read::Broken { saved: true } => Good::default(),
        Read::Broken { saved: false } => return Err(broken_unsaved_err(&path)),
        Read::Unreadable => return Err(unreadable_err(&path)),
    };
    // 这次给了明确归类：文件里原来那个认不出的词被覆盖掉，不能两份都留着。
    good.unknown.remove(&app);
    good.map.insert(app, category);
    write_good(&good)?;
    Ok(good.map.len())
}

/// 取消某个应用的归类；返回是否确有删除。
pub fn clear_app(app: &str) -> anyhow::Result<bool> {
    let app = normalize_app(app)?;
    let _serial = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = file_path();
    let mut good = match try_read(&path) {
        Read::Good(g) => g,
        Read::Broken { saved: true } => Good::default(),
        Read::Broken { saved: false } => return Err(broken_unsaved_err(&path)),
        Read::Unreadable => return Err(unreadable_err(&path)),
    };
    let removed = good.map.remove(&app).is_some() | good.unknown.remove(&app).is_some();
    if removed {
        write_good(&good)?;
    }
    Ok(removed)
}

/// 清空全部归类；返回清掉了多少条。文件本来就空/不存在时不动盘。
pub fn clear_all() -> anyhow::Result<usize> {
    let _serial = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = file_path();
    let good = match try_read(&path) {
        Read::Good(g) => g,
        // 原文已经完整留档在 `.json.bad`：用户点了清空，就把坏文件换成合法空表。
        // 旧写法在这里当空表直接返回，坏文件原样留着，之后每次启动继续报损坏。
        Read::Broken { saved: true } => {
            write_map(&BTreeMap::new())?;
            return Ok(0);
        }
        Read::Broken { saved: false } => return Err(broken_unsaved_err(&path)),
        Read::Unreadable => return Err(unreadable_err(&path)),
    };
    let n = good.map.len();
    if n > 0 || !good.unknown.is_empty() {
        write_map(&BTreeMap::new())?;
    }
    Ok(n)
}

fn normalize_app(app: &str) -> anyhow::Result<String> {
    let trimmed = app.trim();
    if trimmed.is_empty() {
        anyhow::bail!("应用名为空，无法归类");
    }
    if trimmed.chars().count() > 260 {
        anyhow::bail!("应用名过长（超过 260 个字符），无法归类");
    }
    Ok(trimmed.to_string())
}

fn unreadable_err(path: &std::path::Path) -> anyhow::Error {
    anyhow::anyhow!(
        "应用归类文件此刻读不出来（常被同步盘或杀软短暂占用），已取消本次改动：\
         继续写会把其余归类一起抹掉。稍等几秒再试；文件位置 {}",
        path.display()
    )
}

/// 坏文件解析失败、且原文另存 `.json.bad` 也失败：原文件里的内容没有第二份拷贝，
/// 任何整表写回都会把它永久盖掉，所以这一次改动必须整体取消。
fn broken_unsaved_err(path: &std::path::Path) -> anyhow::Error {
    anyhow::anyhow!(
        "应用归类文件损坏，且原文另存为 {} 失败：为免覆盖唯一一份可手工修复的原文，\
         已取消本次改动。请先让该目录可写（或手动备份文件）再试；文件位置 {}",
        path.with_extension("json.bad").display(),
        path.display()
    )
}

/// 读到的一整份：认得的三类归 `map`，认出是条目但归类词不认识的放进 `unknown` 原样留着。
///
/// 为什么不在读时直接扔掉 `unknown`：这个文件在文档里写明“可直接手改”。手改敲错一个词
/// （如 `focus`）时那一项被跳过、应用显示未归类，可用户之后在界面上给**别的**应用归类
/// 触发整表写回，旧的 `map` 里没有这一项 —— 于是写回把它从文件里静默删掉了，用户连改
/// 错字的机会都没有。留到下一次针对该应用的明确归类（或清空全部）为止。
#[derive(Debug, Default)]
struct Good {
    map: BTreeMap<String, Category>,
    unknown: BTreeMap<String, String>,
}

enum Read {
    Good(Good),
    /// 解析失败。`saved` = 原文已经确实存进 `.json.bad`（含此前已存过同一份内容）；
    /// `false` = 另存失败，原文只剩原文件这一份，整表写回一律拒绝。
    Broken {
        saved: bool,
    },
    Unreadable,
}

fn try_read(path: &std::path::Path) -> Read {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Read::Good(Good::default()),
        Err(e) => {
            tracing::error!("读取应用归类文件失败（内容可能完好），本次不据此覆盖: {e}");
            return Read::Unreadable;
        }
    };
    // 记事本 / PowerShell 5.1 的 UTF-8 存档会先在开头写 UTF-8 BOM；serde_json 不认它，
    // 不剥掉就会把一份合法的手改归类文件报成「损坏」，随后一次归类把它整表覆盖掉。
    let json = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let parsed: Result<BTreeMap<String, String>, _> = serde_json::from_slice(json);
    match parsed {
        Ok(raw) => {
            let mut good = Good::default();
            for (app, cat) in raw {
                let app = app.trim();
                if app.is_empty() {
                    continue;
                }
                match Category::parse(&cat) {
                    Some(c) => {
                        good.unknown.remove(app);
                        good.map.insert(app.to_string(), c);
                    }
                    // 不认识的归类字符串只跳过该条，不整份作废：手改文件时敲错一个词
                    // 不该让其余几十条归类一起消失；原词留着，下一次写回不能把它删掉。
                    None => {
                        tracing::warn!("应用归类文件里 {app} 的归类「{cat}」认不出，已跳过该条");
                        if !good.map.contains_key(app) {
                            good.unknown.insert(app.to_string(), cat);
                        }
                    }
                }
            }
            Read::Good(good)
        }
        Err(e) => {
            tracing::error!("应用归类文件解析失败，尝试把原文另存为 .json.bad: {e}");
            let bad = path.with_extension("json.bad");
            let already_saved = std::fs::read(&bad).is_ok_and(|old| old == bytes);
            let saved = if already_saved {
                true
            } else {
                match std::fs::write(&bad, &bytes) {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::error!(
                            "应用归类坏文件另存失败（{}）：原文只剩这一份，下一次写回会覆盖它，\
                             先拒绝改动: {e}",
                            bad.display()
                        );
                        false
                    }
                }
            };
            Read::Broken { saved }
        }
    }
}

/// 三类占比 + 未归类桶（V1 只回答"当前这一周期的时长怎么分"，不做按天趋势）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Split {
    /// 当前周期应用时长总和（含未归类）。三类与未归类相加必须正好等于它。
    pub total_secs: i64,
    /// 三类各自的秒数，顺序同 [`Category::ALL`]。
    pub by_category: [i64; 3],
    /// 没归类的应用时长（**单独一桶**，不许折进"中性"）：没归类不是一种归类。
    pub unclassified: i64,
    /// 每类 Top 应用（按秒数降序；未归类单独一份）。
    pub top: [Vec<(String, i64)>; 3],
    pub top_unclassified: Vec<(String, i64)>,
}

impl Split {
    /// 三桶相加与总和是否对得上（判据与展示同源，别在两处各算一遍）。
    pub fn adds_up(&self) -> bool {
        self.by_category.iter().sum::<i64>() + self.unclassified == self.total_secs
    }
}

/// 把一屏应用时长按归类切成三桶 + 未归类，并各取前 `top` 个。
///
/// 不查库、不自己算总数：`apps` 就是本周期 `app_stats_totals` 交回的那一份，
/// 所以"三类 + 未归类 = 应用总时长"在结构上成立（有 `adds_up()` 与用例钉着）。
/// 负数时长按 0 计 —— 数据坏了也不许让两个桶合计超过总数。
pub fn split(apps: &[(String, i64)], table: &Table, top: usize) -> Split {
    let mut out = Split::default();
    let mut buckets: [Vec<(String, i64)>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut unclassified: Vec<(String, i64)> = Vec::new();
    for (app, secs) in apps {
        let secs = (*secs).max(0);
        out.total_secs += secs;
        match table.get(app) {
            Some(cat) => {
                let i = Category::ALL.iter().position(|c| *c == cat).unwrap_or(0);
                out.by_category[i] += secs;
                // 0 秒的应用仍计入总和（它本来就不影响），但不进 Top：那一列只回答"时间花在哪"。
                if secs > 0 {
                    buckets[i].push((app.clone(), secs));
                }
            }
            None => {
                out.unclassified += secs;
                if secs > 0 {
                    unclassified.push((app.clone(), secs));
                }
            }
        }
    }
    let sort = |v: &mut Vec<(String, i64)>| {
        v.sort_by(|a, b| crate::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));
        v.truncate(top);
    };
    for b in &mut buckets {
        sort(b);
    }
    sort(&mut unclassified);
    out.top = buckets;
    out.top_unclassified = unclassified;
    out
}

static WRITE_LOCK: Mutex<()> = Mutex::new(());

fn write_map(map: &BTreeMap<String, Category>) -> anyhow::Result<()> {
    write_entries(map, &BTreeMap::new())
}

/// 整表写回：认得的归类写标准词，认不出的原词原样带回（见 [`Good`]）。
fn write_good(good: &Good) -> anyhow::Result<()> {
    write_entries(&good.map, &good.unknown)
}

fn write_entries(
    map: &BTreeMap<String, Category>,
    unknown: &BTreeMap<String, String>,
) -> anyhow::Result<()> {
    let path = file_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut raw: BTreeMap<String, String> = unknown
        .iter()
        .map(|(app, cat)| (app.clone(), cat.clone()))
        .collect();
    for (app, cat) in map {
        raw.insert(app.clone(), cat.as_str().to_string());
    }
    let json = serde_json::to_string_pretty(&raw)?;
    crate::config::atomic_write(&path, &json)
        .map_err(|e| anyhow::anyhow!("应用归类文件原子替换失败: {e:#}"))
}

#[cfg(test)]
mod tests;
