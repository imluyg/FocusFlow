//! 设备别名：把自动解析出来的设备名（`HID 鼠标 · 24AE/1464`）换成用户看得懂的名字。
//!
//! 存储：`data/device_aliases.json`，形如 `{ "HID#VID_24AE&PID_1464&MI_00#7&...": "新鼠标" }`。
//! 纯文本、可直接手改；解析侧按文件 mtime 变化自动重载（无需重启）。
//!
//! 归属是**用户数据**而不是配置：它住在 `data/` 下、随数据目录整体迁移，`--reset` 与
//! 按日期清理都不碰它；每次备份还会顺带快照一份到 `backup/focusflow_aliases_*.json`
//! （内容没变不重复留，见 `db::maintenance::backup_alias_snapshot`）。理由是重建代价
//! 不对称 —— `config.ini` 丢了能靠默认值跑回来，别名丢了找不回来（库里只有自动名）。
//!
//! 匹配分两层（`AliasTable::resolve`）：
//! 1. **精确匹配** device_key（Raw Input 设备实例路径）
//! 2. 未命中时按 **型号 + 接口** 回退 —— 同型号设备换 USB 口、接收器重插后实例路径会变，
//!    但型号与接口不变，别名仍然生效。复合设备（一个接收器的键盘面 `&MI_00` 与
//!    鼠标面 `&MI_01`）按接口分开，不共用同一个回退键。
//!    同一回退键下出现多个**不同**别名时视为歧义，该键不再参与回退（避免张冠李戴）。
//!
//! 注意：别名只影响展示，不改动统计口径，也不回写 `devices` 登记表。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use crate::db::queries::parse_vid_pid;
use crate::paths;

/// 别名长度上限（字符数）：超长会在 UI 里撑破表格。
pub const MAX_ALIAS_CHARS: usize = 24;

/// 别名表（精确 + 型号两层索引，查找 O(1)）。
#[derive(Default, Clone)]
pub struct AliasTable {
    exact: HashMap<String, String>,
    /// VID/PID -> 别名；None 表示该型号有多个不同别名（歧义，不参与回退）
    model: HashMap<String, Option<String>>,
}

impl AliasTable {
    fn from_map(map: &BTreeMap<String, String>) -> Self {
        let mut exact: HashMap<String, String> = HashMap::new();
        let mut model: HashMap<String, Option<String>> = HashMap::new();
        for (key, alias) in entries_in_order(map) {
            // 长度闸必须在读侧：文件按模块头注释「可直接手改」，只在 `set()` 里钳
            // 挡不住手写进来的超长值 —— 那样 MAX_ALIAS_CHARS 那条"撑破表格"的防线
            // 从下一次读起就失效。`clamp_alias` 顺带去首尾空白，与 `set()` 存的形态一致。
            let alias = clamp_alias(alias);
            if alias.is_empty() {
                continue;
            }
            // 索引一律按**硬件身份键**建：文件里的键可能是历史形态的完整实例路径
            // （`migrate_exact_keys_to_identity` 之前写下的，或历史库没迁成时界面写下的），
            // 而界面交回来的查询键是新形态。不在这里归一，同一台设备的别名就只认
            // 其中一种形态 —— 换个统计周期名字消失、点「还原」还删不掉另一种形态。
            let identity = hardware_identity_key(key);
            let won = match exact.entry(identity.clone()) {
                // 同一身份的多个键形态：序在前的赢（与 `migrate_exact_keys_to_identity`
                // 同一套取舍；BTreeMap 迭代有序，完整路径以枚举器名开头必在前）
                std::collections::hash_map::Entry::Occupied(existing) => {
                    if existing.get() != &alias {
                        tracing::warn!(
                            "别名文件里 {key} 与另一条同身份键的别名不同，保留「{}」、忽略「{alias}」",
                            existing.get()
                        );
                    }
                    false
                }
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(alias.clone());
                    true
                }
            };
            // 型号回退只收"赢下来的那条"：被忽略的另一形态本就不参与展示，
            // 拿它去判歧义会把一个好端端的回退白白打掉。
            if !won {
                continue;
            }
            if let Some(model_key) = model_key(&identity) {
                match model.get(&model_key) {
                    None => {
                        model.insert(model_key, Some(alias));
                    }
                    // 同型号已有不同别名 → 标记歧义
                    Some(Some(existing)) if *existing != alias => {
                        // 精确层那一条冲突有 warn（上面"保留…忽略…"），这一半过去是静默的：
                        // 症状是"换过 USB 口的设备从此退回自动名"，而原因只是文件里两行起了
                        // 两个名字 —— 不说出来，这一刻只有用户在猜是不是软件不认他的设备。
                        tracing::warn!(
                            "别名回退键 {model_key} 歧义：两个不同别名（「{existing}」与「{alias}」），\
                             这个型号不再参与回退：实例路径变过的设备会退回自动名，\
                             精确别名照旧生效",
                        );
                        model.insert(model_key, None);
                    }
                    Some(_) => {}
                }
            }
        }
        Self { exact, model }
    }

    /// 是否为空（无任何别名）。
    pub fn is_empty(&self) -> bool {
        self.exact.is_empty()
    }

    /// 解析某设备的展示名：精确（身份键）→ 型号回退，都没有则 None（调用方用自动名）。
    ///
    /// 传进来的可以是任意键形态（完整实例路径或身份段）：先归一成身份键再查，
    /// 所以读侧不再关心库里存的是哪一种。
    pub fn resolve(&self, device_key: &str) -> Option<&str> {
        let identity = hardware_identity_key(device_key);
        if let Some(alias) = self.exact.get(&identity) {
            return Some(alias.as_str());
        }
        let model_key = model_key(&identity)?;
        self.model.get(&model_key)?.as_deref()
    }

    /// 已有别名（供 UI / CLI 展示与编辑回填）。
    pub fn exact_alias(&self, device_key: &str) -> Option<&str> {
        self.exact
            .get(&hardware_identity_key(device_key))
            .map(|s| s.as_str())
    }
}

/// 比较键序用的形态：去掉设备路径可能带的 `\\?\` 前缀。
///
/// 否则带前缀的完整路径以 `\\`(0x5C) 开头，会排到身份键 `VID_…`(0x56) 后面，
/// 把「完整路径优先」的取舍整个翻过来，还随前缀有无给出相反结果。
fn ordering_key(key: &str) -> &str {
    key.strip_prefix(r"\\?\").unwrap_or(key)
}

/// 按比较键排序后的条目，原始键作平手裁决，保证确定性。
fn entries_in_order(map: &BTreeMap<String, String>) -> Vec<(&String, &String)> {
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_by(|a, b| {
        ordering_key(a.0)
            .cmp(ordering_key(b.0))
            .then_with(|| a.0.cmp(b.0))
    });
    entries
}

/// 型号级回退的键：VID/PID，外加接口/集合段（如果路径里有）。
///
/// 只用 VID/PID 会把复合设备并成一个：一个无线二合一接收器在 Windows 里是
/// `VID_xxxx&PID_yyyy&MI_00`（键盘）和 `&MI_01`（鼠标）两个设备实例，型号键相同。
/// 给键盘起名"办公键盘"之后，鼠标换个 USB 口（实例路径变了、精确匹配落空）就会
/// 顶着同一个名字。分开之后代价是：同一逻辑接口从"带 MI 段"变成"不带 MI 段"
/// 这种跨形态漂移时，回退不再命中，界面退回自动名 —— 少个别名比张冠李戴好。
fn model_key(device_key: &str) -> Option<String> {
    let (vid, pid) = parse_vid_pid(device_key)?;
    Some(match interface_tag(device_key) {
        Some(tag) => format!("{vid}/{pid}#{tag}"),
        None => format!("{vid}/{pid}"),
    })
}

/// 设备实例路径里的接口段：USB 复合设备是 `&MI_00`，蓝牙 HID 集合是 `&Col03`。
fn interface_tag(device_key: &str) -> Option<String> {
    let upper = device_key.to_ascii_uppercase();
    for marker in ["&MI_", "&COL"] {
        let Some(idx) = upper.find(marker) else {
            continue;
        };
        let tail = &upper[idx + marker.len()..];
        let value: String = tail
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if !value.is_empty() {
            return Some(format!("{}{value}", &marker[1..]));
        }
    }
    None
}

/// 设备**归组键**（B14-2）：实例路径 `#` 分段后的硬件身份段。
///
/// 完整实例路径是 `枚举器#硬件ID#实例号` 三段（如
/// `HID#VID_046D&PID_C52B&MI_00#7&1f126e19&0&0000`），原来整串当 device_key：
/// 第三段的连接拓扑实例号换 USB 口就变 —— 同一台设备被拆成多行，计数从零开始、
/// 别名不跟。真正的硬件身份是中间那段 `VID_xxx&PID_yyy&MI_00`（型号 + 接口；
/// 接口段区分复合设备的键鼠两面，理由同 `model_key`）。
///
/// **硬取舍**（写在这里，别处别再猜）：Raw Input 拿不到 USB 序列号，同型号且
/// 同接口的多台设备（两只一样的鼠标、同一接收器下的多设备）在这个颗粒度
/// 下必然并成一台 —— 这是「最细稳定粒度」，不是「唯一粒度」。反过来，
/// 「只认完整路径」的旧键则是最细的**不稳定**粒度，换一次口就丢一段历史。
///
/// 非 `A#B#C` 三段形态的键原样返回：形状认不准时不并（宁可保持原状，
/// 也不把两台不同的设备错并到一起）。已迁移过的键（本身就是身份段，无 `#`）
/// 原样返回 → 本函数幂等，重复迁移是空操作。
pub fn hardware_identity_key(device_key: &str) -> String {
    let parts: Vec<&str> = device_key.split('#').collect();
    if parts.len() >= 3 && !parts[1].trim().is_empty() {
        parts[1].to_string()
    } else {
        device_key.to_string()
    }
}

/// 一次性迁移：把别名文件里挂在**完整实例路径**上的精确别名改挂到身份键上
/// （B14-2 的配套 —— device_key 换了，别名跟着走）。
///
/// 两个旧路径迁成同一个身份键（同一台设备换过口，或本来就是并组取舍内的
/// 同型号设备）而别名不同时，保留 BTreeMap 序在前的那个（确定性），
/// 被挤掉的记一条 warn —— 型号级回退（`model_key`）对两种键都还能命中，
/// 丢的只是「分口精确别名」这一层。
///
/// 幂等：身份键经 [`hardware_identity_key`] 原样返回，重复跑是空操作。
/// 读不出文件（占用/损坏）时不动：等下次启动再试，别在内容可疑时覆盖。
pub fn migrate_exact_keys_to_identity() {
    // 迁移本身也是「读全表 → 整表写回」，与 set()/clear() 共用同一把串行锁，
    // 否则启动迁移与界面上的一次改名交错，就是一次整表覆盖。
    let _serial = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = alias_path();
    let map = match try_read_map(&path) {
        AliasRead::Good(m) => m,
        // Broken（无论原文是否已成功另存）：迁移不写回、直接返回 ——
        // 没有可信别名可迁；另存失败时改由 set()/clear() 拒绝覆盖原文。
        AliasRead::Broken { .. } => return,
        AliasRead::Unreadable => {
            tracing::warn!("设备别名迁移跳过：别名文件此刻读不出来，下次启动重试");
            return;
        }
    };
    let mut migrated: BTreeMap<String, String> = BTreeMap::new();
    let mut changed = false;
    for (key, alias) in entries_in_order(&map) {
        // 迁移是「原样读 → 原样写回」，不过长度闸就等于把超长别名再落一次盘
        let alias = clamp_alias(alias);
        if alias.is_empty() {
            continue;
        }
        let identity = hardware_identity_key(key);
        if identity == *key {
            // 已是身份键的那条，同样可能撞上前面「完整路径迁过来」的那条：
            // 必须走下面同一套判定。无条件 insert 是**后来者覆盖** —— 完整路径以
            // 枚举器名开头（`HID#`、`USB#`），身份键以中间那段 `VID_` 开头，
            // BTreeMap 序里前者必在前，于是用户的别名会被无声换掉，而函数头
            // 承诺的是「序在前的赢 + 被挤掉的记 warn」。
            match migrated.get(&identity) {
                Some(existing) if *existing != alias => {
                    tracing::warn!(
                        "别名迁移：{key} 与已迁移条目并到同一身份键 {identity}，保留「{existing}」、丢弃「{alias}」"
                    );
                }
                Some(_) => {}
                None => {
                    migrated.insert(identity, alias);
                }
            }
            continue;
        }
        changed = true;
        match migrated.get(&identity) {
            // 身份键已存在且来自别的旧路径：键序在前的赢（BTreeMap 迭代有序）
            Some(existing) if *existing != alias => {
                tracing::warn!(
                    "别名迁移：{key} 与已有条目并到同一身份键 {identity}，保留「{existing}」、丢弃「{alias}」"
                );
            }
            Some(_) => {
                // 同名别名：并入即可，不用记
            }
            None => {
                migrated.insert(identity, alias);
            }
        }
    }
    if !changed {
        return;
    }
    if let Err(e) = write_map(&migrated) {
        tracing::error!("设备别名迁移写回失败（原文件未动）: {e}");
    } else {
        tracing::info!("设备别名迁移：精确键已从完整实例路径改挂到硬件身份键");
    }
}

/// 别名文件路径。
fn alias_path() -> PathBuf {
    paths::data_dir().join("device_aliases.json")
}

/// 别名文件路径（对外只读）。备份模块要拿它做快照 —— 别处不要自己拼这个文件名。
pub fn file_path() -> PathBuf {
    alias_path()
}

/// 别名文件「这一刻的时间戳问不问得出」有三种结局 —— 旧写法用 `Option<SystemTime>`，
/// 两个格子装不下三件事。
///
/// 缓存命中的判据是 `*cached_mtime == mtime`，而 `file_mtime` 把"文件真的还没建出来"
/// 与"文件在、这一刻问不出时间"（移动盘刚休眠、同步盘占位、权限被拒）全折成同一个 `None`
/// ⇒ 两份 `None` 相等 ⇒ **问不出被当成"时间没变"**：第一次问不出时存进缓存的那份表会一直
/// 命中，之后手改别名文件、从备份恢复都不会被重读，直到进程重启或本进程自己写过一次才正过来。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stamp {
    /// 问到了
    Known(SystemTime),
    /// 确认这个文件还不存在（正常首启：没有别名可载入，也不该反复去读盘）
    Absent,
    /// 这一刻问不出 ⇒ 谁都不许拿它声称"没变化"
    Unknown,
}

/// 缓存：`(这一问的结局, 别名表, 文件路径)`；只有问得出的结局才落缓存、才允许命中。
static CACHE: Mutex<Option<(Stamp, AliasTable, PathBuf)>> = Mutex::new(None);

/// 把一次 stat 的结局换算成三态（不经系统调用，才能拿错误码把表钉死 ——
/// 手法同 `db::queries::classify_stat`、`data_location::is_confirmed_absent`）。
fn classify_stamp(stat: std::io::Result<SystemTime>) -> Stamp {
    match stat {
        Ok(t) => Stamp::Known(t),
        Err(e) if crate::data_location::is_confirmed_absent(&e) => Stamp::Absent,
        Err(_) => Stamp::Unknown,
    }
}

/// 这个结局能不能拿来当"没变化"的依据（同时决定它能不能写进缓存）。
/// 问不出时宁可每次都重读：多读一次文件是开销，把旧表锁在缓存里是错数据。
fn stamp_is_comparable(stamp: &Stamp) -> bool {
    !matches!(stamp, Stamp::Unknown)
}

fn stamp_of(path: &std::path::Path) -> Stamp {
    classify_stamp(std::fs::metadata(path).and_then(|m| m.modified()))
}

/// 读取别名表（带 mtime 缓存；文件不存在或损坏时返回空表，不报错）。
pub fn table() -> AliasTable {
    let path = alias_path();
    if let Some(table) = cached_table(&path, stamp_of(&path)) {
        return table;
    }
    // 重载必须与写盘串行。`write_map` 是在 rename **之后**才清缓存；读侧若在
    // "mtime 已取、文件已读"之后、清缓存之前把旧表存回去，而新旧 mtime 又恰好
    // 相同（同一次时钟 tick 里先后写），之后每次都会命中这份旧表，直到文件
    // 再次变化 —— 表现就是改完设备名、面板刷新仍是旧名字。
    let _serial = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 等锁期间可能已经有人写过：mtime 与缓存都要重取，别拿锁外的旧判断继续。
    let stamp = stamp_of(&path);
    if let Some(table) = cached_table(&path, stamp) {
        return table;
    }
    let map = match try_read_map(&path) {
        AliasRead::Good(m) => m,
        // 读不出可信内容时只这一次返回空表，**不写缓存**：否则一次同步盘占用会让
        // "这个用户没有任何别名"这个假象一直挂到文件 mtime 变化为止。
        _ => return AliasTable::from_map(&BTreeMap::new()),
    };
    let table = AliasTable::from_map(&map);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    // 时间问不出的这一拍**不许落缓存**：留着上一份"问得出的时间"，等 stat 恢复了
    // 还能靠它判变化；存进一个 `Unknown` 就等于把上面那个"两份 None 相等"的坑重新挖回来。
    if stamp_is_comparable(&stamp) {
        *cache = Some((stamp, table.clone(), path));
    }
    table
}

fn cached_table(path: &Path, stamp: Stamp) -> Option<AliasTable> {
    if !stamp_is_comparable(&stamp) {
        return None;
    }
    let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let (cached_stamp, table, cached_path) = cache.as_ref()?;
    if *cached_stamp == stamp && *cached_path == path {
        Some(table.clone())
    } else {
        None
    }
}

/// 读别名文件的结果 —— 分三类，因为只有"读不出、但内容可能完好"这一类该拒绝写回。
///
/// `set()` 的做法是"读全表 → 改一行 → 整体写回"，所以旧实现把几种失败全并成
/// "空表"就有问题：一次改名会**静默抹掉其余全部别名**，函数还照旧返回 Ok。
/// 触发路径都不罕见：
/// - `Unreadable`：OneDrive/杀软正占着文件（共享冲突）、权限问题 —— 内容很可能是好的，
///   覆盖就是真丢数据，必须停手；
/// - `Broken`：非法 UTF-8（记事本"另存为 ANSI"）或 JSON 截断 —— 这份内容我们自己已经
///   用不了，另存一份 `.json.bad` 之后可以从空表重新开始（既有测试断言的
///   "坏文件后仍可正常写入"就是这一类，语义保留）；但**另存失败时**原文没有第二份，
///   带 `saved: false` 交给写路拒绝覆盖（原先只记日志，下一次 set 就把原文抹掉）；
/// - `Good`：正常，或文件本来不存在。
enum AliasRead {
    Good(BTreeMap<String, String>),
    /// 解析失败。`saved` = 原文已经确实存进 `.json.bad`（含此前已存过同一份内容）；
    /// `false` = 另存失败，原文只剩原文件这一份，整表写回一律拒绝。
    Broken {
        saved: bool,
    },
    Unreadable,
}

fn try_read_map(path: &std::path::Path) -> AliasRead {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return AliasRead::Good(BTreeMap::new());
        }
        Err(e) => {
            tracing::error!("读取设备别名文件失败（内容可能完好），本次不据此覆盖: {e}");
            return AliasRead::Unreadable;
        }
    };
    // 用户按模块头注释直接手改这份 JSON 时，记事本 / PowerShell 5.1 会写成带 UTF-8 BOM
    // 的文件；BOM 不是 JSON 语法，不剥掉就会把合法别名表当损坏并从空表重写。
    let json = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    match serde_json::from_slice::<BTreeMap<String, String>>(json) {
        Ok(map) => AliasRead::Good(map),
        Err(e) => {
            tracing::error!("设备别名文件解析失败，尝试把原文另存为 .json.bad: {e}");
            // 留一份原文，名字还有机会救回来；只留一个文件，别把目录刷成一堆备份。
            // 判据是"内容是否已相同"而不是"文件是否存在"：第二次弄坏文件时旧的 `.bad`
            // 是上一代内容，跳过写入就等于下一行 set() 整表写回时把这一代原文直接盖掉 ——
            // 日志却还写着"原文另存为 .json.bad"。
            // 另存失败时原文只剩原文件这一份：把 `saved = false` 交出去，让 set()/clear()
            // 拒绝写回；只记一条 error 日志而照旧继续整表覆盖，等于把唯一可修复的原文丢掉。
            let bad = path.with_extension("json.bad");
            let already_saved = std::fs::read(&bad).is_ok_and(|old| old == bytes);
            let saved = if already_saved {
                true
            } else {
                match std::fs::write(&bad, &bytes) {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::error!(
                            "设备别名坏文件另存失败（{}）：原文只剩这一份，下一次写回会覆盖它，\
                             先拒绝改动: {e}",
                            bad.display()
                        );
                        false
                    }
                }
            };
            AliasRead::Broken { saved }
        }
    }
}

/// 读不出可信内容时给调用方（界面）的原因文案。
fn alias_unreadable(path: &std::path::Path) -> anyhow::Error {
    anyhow::anyhow!(
        "设备别名文件此刻读不出来（常被同步盘或杀软短暂占用），已取消本次改动：\
         继续写会把其余别名一起抹掉。稍等几秒再试一次即可；文件位置 {}",
        path.display()
    )
}

/// 坏别名文件解析失败、且原文另存 `.json.bad` 也失败：原文件里的内容没有第二份拷贝，
/// 任何整表写回都会把它永久盖掉，所以这一次改动必须整体取消。
fn alias_broken_unsaved(path: &std::path::Path) -> anyhow::Error {
    anyhow::anyhow!(
        "设备别名文件损坏，且原文另存为 {} 失败：为免覆盖唯一一份可手工修复的原文，\
         已取消本次改动。请先让该目录可写（或手动备份文件）再试；文件位置 {}",
        path.with_extension("json.bad").display(),
        path.display()
    )
}

/// 读-改-写的串行锁（同进程内）。
///
/// `set()`/`clear()` 的形态是「读全表 → 动一行 → 整表写回」，所以两次并发改名
/// 各自读到同一份旧快照时，后写的那一份会把先写的整表**整个盖掉** —— 先改的那个
/// 名字静默消失，两个函数还都照旧返回 Ok。界面上连按两次回车、两条 IPC 并发进来
/// 就是这一种；改名是低频动作，串行化的代价可以忽略。
///
/// 锁只兜得住本进程。与 `focusflow-cli --rename-device` 同时写仍是
/// last-writer-wins：没上锁文件，因为进程被强杀留下的锁会把改名**永久**卡死，
/// 那比现在这个偶发覆盖更糟。读侧不受影响（`table()` 每次按 mtime 现读，
/// 手改文件的内容不会被下一次改名抹掉）。
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 抹掉别名表里挂在**同一台设备其他键形态**上的条目，返回抹掉的条数。
///
/// `set()`/`clear()` 一律按身份键落盘，而文件里可能还留着历史形态的完整实例路径
/// （`migrate_exact_keys_to_identity` 跑之前写的，或某个历史库没迁成时界面写下的）。
/// 不清它们的话有两个后果：改一次名留下两条同身份条目（谁生效取决于这次查的是哪种
/// 形态），以及点「还原」只删得掉当前那一条 —— 另一条继续顶着旧名显示，名字赖着不走。
/// 同一身份按 [`hardware_identity_key`] 的定义就是同一台设备，所以并掉不是张冠李戴。
fn prune_other_forms(map: &mut BTreeMap<String, String>, identity: &str) -> usize {
    let stale: Vec<String> = map
        .keys()
        .filter(|k| k.as_str() != identity && hardware_identity_key(k) == identity)
        .cloned()
        .collect();
    for key in &stale {
        tracing::warn!("别名按身份键收拢：{key} 与 {identity} 是同一台设备，旧形态条目已移除");
        map.remove(key);
    }
    stale.len()
}

/// 写入别名：`alias` 为空白时等同删除。返回写入后的数量。
///
/// 键一律先归一成硬件身份段（见 `prune_other_forms`），所以库里存的是完整实例路径
/// 还是身份段、界面交回来的是哪一种，都不影响最终显示与「还原」。
pub fn set(device_key: &str, alias: &str) -> anyhow::Result<usize> {
    let _serial = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = alias_path();
    let mut map = match try_read_map(&path) {
        AliasRead::Good(m) => m,
        AliasRead::Broken { saved: true } => BTreeMap::new(),
        AliasRead::Broken { saved: false } => return Err(alias_broken_unsaved(&path)),
        AliasRead::Unreadable => return Err(alias_unreadable(&path)),
    };
    let identity = hardware_identity_key(device_key);
    prune_other_forms(&mut map, &identity);
    let trimmed = alias.trim();
    if trimmed.is_empty() {
        map.remove(&identity);
    } else {
        map.insert(identity, clamp_alias(trimmed));
    }
    write_map(&map)?;
    Ok(map.len())
}

/// 删除某设备别名，返回是否确有删除。
pub fn clear(device_key: &str) -> anyhow::Result<bool> {
    let _serial = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = alias_path();
    let mut map = match try_read_map(&path) {
        AliasRead::Good(m) => m,
        AliasRead::Broken { saved: true } => BTreeMap::new(),
        AliasRead::Broken { saved: false } => return Err(alias_broken_unsaved(&path)),
        AliasRead::Unreadable => return Err(alias_unreadable(&path)),
    };
    let identity = hardware_identity_key(device_key);
    let dropped_other_forms = prune_other_forms(&mut map, &identity);
    let removed = map.remove(&identity).is_some() || dropped_other_forms > 0;
    if removed {
        write_map(&map)?;
    }
    Ok(removed)
}

/// 截断到 [`MAX_ALIAS_CHARS`] 个字符（按字符而非字节，避免切坏 UTF-8）。
pub fn clamp_alias(alias: &str) -> String {
    let trimmed = alias.trim();
    if trimmed.chars().count() <= MAX_ALIAS_CHARS {
        return trimmed.to_string();
    }
    trimmed.chars().take(MAX_ALIAS_CHARS).collect()
}

/// 原子写回（同目录临时文件 + fsync + rename），并立即失效缓存。
///
/// 写的是 `device_aliases.json` —— 用户手工录入、库里没有第二份的名字。
/// 原来这里自己写了半套：临时文件名固定（两个并发写会互相把对方的临时文件
/// rename 走，然后一方报"找不到文件"）、且**没有 fsync**（掉电/崩溃留下的
/// 半截 JSON 下一次读会被判成 Broken，从空表重新开始 = 全部别名没了）。
/// 现在与 `config.ini` 共用 [`crate::config::atomic_write`]，同一套纪律一份实现。
fn write_map(map: &BTreeMap<String, String>) -> anyhow::Result<()> {
    let path = alias_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(map)?;
    if let Err(e) = crate::config::atomic_write(&path, &json) {
        // 换一层自己的说法再上抛：共享实现里那句是「配置文件原子替换失败」，
        // 而这条错误文案会一路走到界面上的改名失败提示里，指着 config.ini 说事
        // 会把人引到另一个文件去。
        return Err(e.context("设备别名文件原子替换失败"));
    }
    // mtime 精度可能不足（同秒内多次改），直接清缓存保证下次读到新值
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    Ok(())
}

/// 清空缓存（测试与数据目录切换时用）。
pub fn invalidate_cache() {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod unreadable_file_tests;
