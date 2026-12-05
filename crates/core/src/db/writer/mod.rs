//! 数据库写入器：内存聚合 + 周期落库。
//!
//! 按键事件不再逐条落库，而是在内存中按 (天, 小时) / (天, 按键) 聚合，
//! 每 10 秒（或 flush 信号）把增量 UPSERT 到聚合表。相比逐事件写入：
//! - 数据库体积约为原来的 1/170（主统计聚合表一年约 1MB 而非 180MB；
//!   设备维度表另计：那里每行是「天 × 设备 × 键名」，路径已字典化成整数 id）
//! - 写入频率固定，不受按键速度影响
//! - flush 信号：立即落库 + 等待完成（退出/备份用）

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Datelike;
use rusqlite::Connection;

use crate::db::connection;
use crate::db::queries;
use crate::paths;

/// 当前日期键（YYYYMMDD），用于跨天判断。
///
/// 公开给显示侧：统计线程要判断"写线程的今日缓存还是不是今天的"。两处各 format
/// 一份就是两把尺子（一个用本地日期、一个用 CE 天数，跨天时刻也会差一拍）。
pub fn current_day_key() -> u64 {
    let now = chrono::Local::now();
    now.year() as u64 * 10000 + now.month() as u64 * 100 + now.day() as u64
}

/// 显示用的「今日」口径：缓存日期 != 今天 ⇒ (0, 0)。
///
/// 纯函数只为能钉住跨界那两晚（午夜后还没输入 / 时钟往回跳）：
/// 见 `DbWriter::today_count_for_display` 的注释。
fn today_cache_for_display(stored: u64, now: u64, count: u64, active: u64) -> (u64, u64) {
    if stored == now {
        (count, active)
    } else {
        (0, 0)
    }
}

/// 对写线程的控制信号
enum Signal {
    /// 立即 flush；`done` 为 Some 时等这一批有最终结论后回话。
    ///
    /// 回话带的是**「这批全部落成了没有」**，不是"我处理过了"：调用方等这句是为了
    /// 在读库之前确认盘上已经含这批增量（备份、重锚今日），"处理过但没写进去"对它是
    /// 同一个结论 —— 那份备份不含这批统计。旧形状里这个 `Sender<()>` 谁都回 true，
    /// 逐年失败只在写线程里 `tracing::error!`，界面拿到的是一句绿色"备份完成"。
    Flush { done: Option<mpsc::Sender<bool>> },
    /// 停止线程（退出前 flush 残留）
    Stop,
}

/// 连续活跃判定窗口（秒）：事件间隔 ≤ 该值视为同一段连续活跃。
///
/// 活跃时长（active）与前台应用时长（apps）**共用这一个门限**：
/// 两者都在 `record` 里按同一份事件间隔累加，因此天然可比，
/// 不会出现「同一个下午，一张卡说 3 小时、另一张卡说 1 小时」的口径分裂。
pub(crate) const ACTIVE_GAP_SECS: i64 = 60;

/// 设备登记信息（内存会话态：首个事件时登记，之后只读缓存）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DeviceMeta {
    /// 显示名（如 "HID-compliant mouse · 046D/C52B"）
    pub name: String,
    /// 设备类型：mouse / keyboard / hybrid（同一实例产生两类事件时）
    pub kind: String,
}

/// 内存中的聚合增量（未落库部分）。
/// Clone 用于恢复文件快照；恢复文件的序列化格式见 `AggDeltasFile`。
#[derive(Default, Clone)]
struct AggDeltas {
    /// (date_key) -> count
    daily: HashMap<i64, i64>,
    /// (date_key, hour) -> count
    hourly: HashMap<(i64, i64), i64>,
    /// (date_key) -> (key_name -> count)。
    /// 按天嵌套而非 (date_key, String) 元素键：record 热路径可用 &str
    /// 查内层 map（String: Borrow<str>），避免每按键分配 String。
    keys: HashMap<i64, HashMap<String, i64>>,
    /// (date_key) -> 当日累计活跃秒数
    active: HashMap<i64, i64>,
    /// ((date_key, 应用名)) -> 当日累计使用秒数（前台应用统计）
    apps: HashMap<(i64, String), i64>,
    /// ((date_key, 设备实例路径)) -> 当日累计输入次数（设备维度统计）。
    /// 独立口径（键盘按下 + 鼠标按键按下 + 滚轮），不进 daily/hourly/keys。
    /// 内存里按路径聚合（热路径只做字符串查表），落库时才换成 devices.id。
    devices: HashMap<(i64, String), i64>,
    /// ((date_key, 设备实例路径, 键名)) -> 当日累计次数（设备 × 键名明细）。
    /// 用于「设备详情」里的键名排行；同为独立口径，不参与主统计的 key_counts。
    device_keys: HashMap<(i64, String, String), i64>,
    /// 设备登记（device_key -> 名称/类型）。会话态，flush 不取走
    /// （名称缓存由采集线程在设备首个事件时写入一次，此后只读）。
    device_meta: HashMap<String, DeviceMeta>,
    /// 上一个事件的时间戳（连续活跃判定用；flush 取走增量时保留）
    last_ts: i64,
    /// 当前前台应用名（归属用；flush 取走增量时保留）。
    /// 采集线程写入，`record` 热路径读取 —— 事件发生时把「距上一事件的间隔」
    /// 记到当时的前台应用头上。None = 无可归属应用（启动初期 / exclude 命中 / 采集失败）。
    current_app: Option<String>,
}

impl AggDeltas {
    fn is_empty(&self) -> bool {
        self.daily.is_empty()
            && self.hourly.is_empty()
            && self.keys.is_empty()
            && self.active.is_empty()
            && self.apps.is_empty()
            && self.devices.is_empty()
            && self.device_keys.is_empty()
    }

    /// 把另一份增量并进这一份（恢复快照算 `agg ∪ 在途批次` 用）。
    ///
    /// 只并在七项计数，`device_meta` / `current_app` 不参与：它们是会话态，
    /// 恢复文件的格式里根本没有这两栏（见 `AggDeltasFile`）。
    fn merge_in(&mut self, other: &AggDeltas) {
        for (dk, n) in &other.daily {
            *self.daily.entry(*dk).or_insert(0) += n;
        }
        for (k, n) in &other.hourly {
            *self.hourly.entry(*k).or_insert(0) += n;
        }
        for (dk, map) in &other.keys {
            let day = self.keys.entry(*dk).or_default();
            for (key, n) in map {
                *day.entry(key.clone()).or_insert(0) += n;
            }
        }
        for (dk, n) in &other.active {
            *self.active.entry(*dk).or_insert(0) += n;
        }
        for (k, n) in &other.apps {
            *self.apps.entry(k.clone()).or_insert(0) += n;
        }
        for (k, n) in &other.devices {
            *self.devices.entry(k.clone()).or_insert(0) += n;
        }
        for (k, n) in &other.device_keys {
            *self.device_keys.entry(k.clone()).or_insert(0) += n;
        }
        self.last_ts = self.last_ts.max(other.last_ts);
    }

    /// 取走待落库增量。`last_ts` / `current_app` / `device_meta` 保留在内存聚合中：
    /// 前者否则每次 flush 都会打断连续活跃判定（每 10 秒白丢一段时长），
    /// 后两者是会话态（当前前台应用、设备名称缓存），不属于待落库数据。
    /// `devices`（计数）会被取走落库。
    fn take_for_flush(&mut self) -> AggDeltas {
        AggDeltas {
            daily: std::mem::take(&mut self.daily),
            hourly: std::mem::take(&mut self.hourly),
            keys: std::mem::take(&mut self.keys),
            active: std::mem::take(&mut self.active),
            apps: std::mem::take(&mut self.apps),
            devices: std::mem::take(&mut self.devices),
            device_keys: std::mem::take(&mut self.device_keys),
            // 登记表快照随增量走（落库时写 devices 表），本体保留在内存
            device_meta: self.device_meta.clone(),
            last_ts: self.last_ts,
            current_app: None,
        }
    }

    /// 把这一批按键增量按键名合并（跨年库/跨天的同一键并成一个数）。
    ///
    /// 这一格是"分发次数"与"按键次数"脱钩的地方：交出去的是 `(键名, 增量)`，所以插件钩子
    /// 每批每个键只被叫一次。写成方法是为了能单测 —— 不碰 SQL、不起线程。
    fn merged_key_deltas(&self) -> Vec<(String, i64)> {
        let mut merged: HashMap<String, i64> = HashMap::new();
        for key_map in self.keys.values() {
            for (name, n) in key_map {
                *merged.entry(name.clone()).or_insert(0) += *n;
            }
        }
        // 排序只为可测：件口的内容进断言时不该依赖 HashMap 的随机序
        let mut out: Vec<(String, i64)> = merged.into_iter().collect();
        out.sort();
        out
    }

    /// 按年份库切分增量。
    ///
    /// 年度库是 `focusflow_<年>.db`，而增量里的 date_key 来自事件发生时刻。
    /// 跨年时（23:59 的事件在 00:00 后才 flush）如果统一写进「当前年份」的库，
    /// 旧年份的数据会落进新年度文件：按日期查询会漏读，
    /// 而年度归档会因目标库已存在同 date_key 主键冲突而整体回滚，导致归档永久失败。
    fn split_by_year(&self, year_of: impl Fn(i64) -> i32) -> HashMap<i32, AggDeltas> {
        let mut parts: HashMap<i32, AggDeltas> = HashMap::new();
        for (dk, n) in &self.daily {
            parts.entry(year_of(*dk)).or_default().daily.insert(*dk, *n);
        }
        for ((dk, h), n) in &self.hourly {
            parts
                .entry(year_of(*dk))
                .or_default()
                .hourly
                .insert((*dk, *h), *n);
        }
        for (dk, key_map) in &self.keys {
            parts
                .entry(year_of(*dk))
                .or_default()
                .keys
                .insert(*dk, key_map.clone());
        }
        for (dk, n) in &self.active {
            parts
                .entry(year_of(*dk))
                .or_default()
                .active
                .insert(*dk, *n);
        }
        for ((dk, app), n) in &self.apps {
            parts
                .entry(year_of(*dk))
                .or_default()
                .apps
                .insert((*dk, app.clone()), *n);
        }
        for ((dk, dev), n) in &self.devices {
            parts
                .entry(year_of(*dk))
                .or_default()
                .devices
                .insert((*dk, dev.clone()), *n);
        }
        for ((dk, dev, key), n) in &self.device_keys {
            parts
                .entry(year_of(*dk))
                .or_default()
                .device_keys
                .insert((*dk, dev.clone(), key.clone()), *n);
        }
        // 设备登记表随各分区带上（落库时写 devices 表）。
        // 必须显式拷贝：partition 由 or_default() 新建，device_meta 默认为空，
        // 漏掉这一步会出现「device_counts 写成功但 devices 表为空」的隐性数据缺失。
        for part in parts.values_mut() {
            part.device_meta = self.device_meta.clone();
        }
        parts
    }
}

struct WriterState {
    /// 未落库的聚合增量（record 累加，flush 时取走）
    agg: Mutex<AggDeltas>,
    /// 信号发送端
    sig_tx: mpsc::Sender<Signal>,
    /// 今日计数（内存缓存）
    today_count: AtomicU64,
    /// 今日活跃秒数（内存缓存）
    today_active: AtomicU64,
    /// 今日日期键（YYYYMMDD），用于跨天重置
    today_key: AtomicU64,
    /// 时钟**往回**跨过本地午夜 ⇒ 上面那两个"今日"缓存被清零过、需要按库里真值重锚一次。
    ///
    /// 为什么是一个标志而不是一次直接重锚：置位的地方是 `record()`，它在键鼠热路径上
    /// （那条的注释写着"不等待 SQLite IO"），而重锚要读库。写线程每个 tick
    /// （≤100 ms）看一眼这个标志，就把"少报到下次重启"缩成"少报一个 tick"。
    ///
    /// 为什么这种跳变要单独处理：往前跨天是真的新的一天，库里那一天的行还不存在，
    /// 清零就是对的；往回跨天（向西越过时区界、CMOS 掉电后 NTP 把表拨回去，
    /// 且正好落在午夜附近）落到的是一个**已经有数据**的日子 —— 清零就把那一天此前
    /// 的按键与活跃秒数从"今日"里抹掉了，而 `today_count` 之后只往上加，
    /// 一整天都补不回来。事件本身按时间戳入库是对的，坏的只有这三个缓存。
    today_reanchor: AtomicBool,
    /// 线程是否存活
    alive: AtomicBool,
    /// 成功落库次数（有实际写入才递增）：图表缓存用 "序号未变" 判定库内容没变，跳过重聚合
    flush_seq: AtomicU64,
    /// 启动回放后留下的兜底副本路径，等**首批增量真的落库**才删（见 `take_recovery`）。
    /// `None` = 这次启动没有回放任何东西。
    recovery_leftover: Mutex<Option<std::path::PathBuf>>,
    /// 已经被 `flush_pending` 从 `agg` 取走、SQLite 落库结果还没出来的那一批。
    ///
    /// 存在的理由只有一个：恢复快照必须看得见它。`flush_pending` 在 agg 锁内取走
    /// 批次、在锁外做 IO，而 `stop()` 只等 3 秒、panic hook 更是随时插进来 ——
    /// 只按 `agg` 写文件的话，**正好在写的那一批**既不在库里、也不在文件里，
    /// 而它要等到进程早就退出之后才轮到回填，等于退出即丢。
    /// 锁序一律 agg → in_flight（两边都按这个顺序拿，别处不得反过来）。
    in_flight: Mutex<AggDeltas>,
    /// 在途批次已有年份落成、其余失败回填时为真；此后快照只算 agg，不再并入旧在途副本。
    in_flight_settled: AtomicBool,
    /// `stop()` 超时或 panic 真的写出过恢复文件：在途批次出结果后要由写线程把
    /// 文件收敛成"此刻真正未落库的集合"（见 [`settle_after_stop_snapshot`]）。
    stop_snapshot_taken: AtomicBool,
    /// `snapshot_recovery(take=true)` 从 `agg` 里取走、但**从没进过落库管道**的那一批。
    ///
    /// 与 `in_flight` 的区别就在"有没有人打算去落它"：在途那批由写线程负责到底，
    /// 而这一批此刻**只存在于恢复文件里**（内存里已经没有、落库管道里也没有）。
    /// settle 必须先把它并回 `agg` 再判空 —— 否则"agg 空了"会被当成"全部落库了"，
    /// 连它一起把文件删掉，那批键鼠既不在库里也不在文件里，且没有任何重试途径。
    /// 锁序与 `in_flight` 同侧：一律 agg → snapshot_taken，别处不得反过来。
    snapshot_taken: Mutex<AggDeltas>,
}

/// 写入器句柄（Send + Sync，可跨线程持有）。
pub struct DbWriter {
    state: Arc<WriterState>,
}

impl DbWriter {
    /// 创建并启动写入线程。
    ///
    /// spawn 失败必须往上传（`Err` → `Database::init` → 启动失败）：这个线程是
    /// 数据持久化的**唯一出口**，它没起来时 `record()` 只在内存累加，一条都进不了
    /// 库、退出即丢 —— 与其让程序"看起来在跑其实什么都不存"，不如起不来就说清楚
    /// （原来 `.map_err(日志).ok()` 吞掉后连启动日志都照常打"已启动"）。
    pub fn start(flush_interval: Duration) -> anyhow::Result<Arc<Self>> {
        let (sig_tx, sig_rx) = mpsc::channel();
        // 今日那两个数「已经在库里」的部分：一次只读连接、同一个 date_key 取两列。
        // 这里原先自己抄了两遍 SQL、开两次连接 —— 正是下面 `today_landed_totals`
        // 那条「这条 SQL 只许有一份」禁止的形状，而且两半各自 `unwrap_or(0)`：
        // 第二次 open 失败（库被别的连接锁住、同步盘占位）时「今日按键」锚住了、
        // 「今日活跃时长」却是 0，而这两个缓存之后只往上加，一整天补不回来；
        // 两次 `Local::now()` 要是正好跨午夜，两半读的根本不是同一天。
        let (today_base_count, today_base_active) = {
            let dk = queries::day_key_of_date(chrono::Local::now().date_naive());
            let (count, seconds) = match today_landed_totals(dk) {
                Some(v) => v,
                // 启动这一刻没有别的已知量可用，只能从 0 起 —— 但这句必须说清它代价是什么：
                // 今日会从这一刻的按键开始计，要等下次重锚（导入/重新统计/跨午夜）才补回整天。
                None => {
                    tracing::error!(
                        "启动时的今日基准读不出来：今日会从这一刻的按键开始计，\
                         直到下一次重锚才补回整天的量"
                    );
                    (0, 0)
                }
            };
            (count.max(0) as u64, seconds.max(0) as u64)
        };
        // 启动回放：上次进程异常终止时写入的未落库增量（若存在）并入内存聚合，
        // 随首次周期 flush 正常落库。读到就改名留一份副本，等首批增量真落库再删
        // （见 `take_recovery`）—— 原来是读到即删，等于把兜底证据只留到首次 flush。
        let (recovered, recovered_copy) = take_recovery();
        if let Some(ref r) = recovered {
            tracing::warn!(
                "发现未落库增量恢复文件，已回放: daily={} hourly={} keys={} apps={}",
                r.daily.len(),
                r.hourly.len(),
                r.keys.len(),
                r.apps.len()
            );
        }
        // 回放增量若属于今天，计入今日缓存基准，保证缓存 = 库 + 内存待落库
        let today_dk = queries::day_key_of_date(chrono::Local::now().date_naive());
        let recovered_today_count = recovered
            .as_ref()
            .and_then(|r| r.daily.get(&today_dk))
            .copied()
            .unwrap_or(0)
            .max(0) as u64;
        let recovered_today_active = recovered
            .as_ref()
            .and_then(|r| r.active.get(&today_dk))
            .copied()
            .unwrap_or(0)
            .max(0) as u64;
        let today_base_count = today_base_count + recovered_today_count;
        let today_base_active = today_base_active + recovered_today_active;
        // 设备登记预热：恢复文件不带 device_meta（会话态不透传），先从 devices 表把
        // 名字补回来，避免回放后首次 flush 只能拿 device_key 占位补登。
        let mut initial = recovered.unwrap_or_default();
        // B14-2：升级前崩溃留下的恢复批次里可能还挂着旧版完整实例路径键 ——
        // 先归一到硬件身份段（同一硬件的新旧计数在内存里就合并），后面的
        // preload_device_meta 与首次落库才同轨；正常运行这里没有旧键，零成本。
        initial = normalize_device_keys(&initial);
        preload_device_meta(&mut initial);
        let state = Arc::new(WriterState {
            agg: Mutex::new(initial),
            in_flight: Mutex::new(AggDeltas::default()),
            in_flight_settled: AtomicBool::new(false),
            snapshot_taken: Mutex::new(AggDeltas::default()),
            stop_snapshot_taken: AtomicBool::new(false),
            sig_tx,
            today_count: AtomicU64::new(today_base_count),
            today_active: AtomicU64::new(today_base_active),
            today_key: AtomicU64::new(current_day_key()),
            today_reanchor: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            flush_seq: AtomicU64::new(0),
            recovery_leftover: Mutex::new(recovered_copy),
        });

        let writer = Arc::new(Self {
            state: Arc::clone(&state),
        });

        let state2 = Arc::clone(&state);
        thread::Builder::new()
            .name("db-writer".into())
            .spawn(move || writer_loop(state2, sig_rx, flush_interval))
            .map_err(|e| anyhow::anyhow!("启动 DB 写入线程失败: {e}"))?;

        tracing::info!(
            "DB 写入线程已启动 (聚合写入, interval={:?})",
            flush_interval
        );
        Ok(writer)
    }

    /// 记录一次按键：累加到内存聚合（不等待 SQLite IO）。
    pub fn record(&self, key_name: &str, timestamp: i64) {
        let state = &*self.state;
        // 跨天检查：日期变化则重置今日计数/活跃时长（避免次日显示累计值）
        let mut agg = state.agg.lock().unwrap_or_else(|e| e.into_inner());
        let day = current_day_key();
        let stored = state.today_key.load(Ordering::Relaxed);
        if stored != day {
            state.today_key.store(day, Ordering::Relaxed);
            state.today_count.store(0, Ordering::Relaxed);
            state.today_active.store(0, Ordering::Relaxed);
            // 往前跨天是真的新的一天，库里还没有那一天的行，清零就是对的。
            // **往后退**的那一次落到的是一个已经有数据的日子（向西越过时区界、
            // CMOS 掉电后 NTP 把表拨回来，且正好在午夜附近）：清零会把那一天此前的
            // 按键与活跃秒数从"今日"里抹掉，而这两个缓存之后只往上加，一整天补不回来。
            // 这里不能就地重锚 —— 那是把一次 SQLite 读压进键鼠热路径（本函数开头的
            // "不等待 SQLite IO"），所以留个标志交给写线程，见字段注释。
            if day < stored {
                state.today_reanchor.store(true, Ordering::Relaxed);
            }
        }
        state.today_count.fetch_add(1, Ordering::Relaxed);

        let day_key = queries::day_key_of_ts(timestamp);
        let hour = queries::hour_of_ts(timestamp);
        *agg.daily.entry(day_key).or_insert(0) += 1;
        *agg.hourly.entry((day_key, hour)).or_insert(0) += 1;
        // 不用 entry()：那会为每次按键分配一个立刻丢弃的 String；
        // 内层 map 用 &str 查（绝大多数命中）零分配，仅首次出现某键时才分配。
        let day_map = agg.keys.entry(day_key).or_default();
        if let Some(c) = day_map.get_mut(key_name) {
            *c += 1;
        } else {
            day_map.insert(key_name.to_string(), 1);
        }
        // 活跃时长：与上一事件间隔 ≤ ACTIVE_GAP_SECS 视为连续活跃
        let contrib = if agg.last_ts > 0
            && timestamp >= agg.last_ts
            && timestamp - agg.last_ts <= ACTIVE_GAP_SECS
        {
            timestamp - agg.last_ts
        } else {
            0
        };
        agg.last_ts = timestamp;
        if contrib > 0 {
            // 一段活跃时间跨过午夜时按午夜切成两段：前一段属于前一天，后一段才是今天的。
            // 从前整段（≤ ACTIVE_GAP_SECS）都记在"事件发生那天"头上 —— 跨零点那一下
            // 会把昨天最后几十秒搬进今天（daily_counts.seconds、应用时长、今日缓存一起偏）。
            let prev_day = queries::day_key_of_ts(timestamp - contrib);
            let (before, after) = if prev_day != day_key {
                let midnight = day_key
                    .saturating_mul(86_400)
                    .saturating_sub(queries::local_utc_offset_seconds());
                let before = (midnight - (timestamp - contrib)).clamp(0, contrib);
                (before, contrib - before)
            } else {
                (0, contrib)
            };
            if before > 0 {
                *agg.active.entry(prev_day).or_insert(0) += before;
                if let Some(app) = agg.current_app.clone() {
                    *agg.apps.entry((prev_day, app)).or_insert(0) += before;
                }
            }
            if after > 0 {
                *agg.active.entry(day_key).or_insert(0) += after;
                state
                    .today_active
                    .fetch_add(after as u64, Ordering::Relaxed);
                // 同一段秒数同时归给「事件发生时所在的前台应用」：
                // 与 active 同源、同门限（ACTIVE_GAP_SECS），所以应用总时长恒 ≤ 今日活跃时长，
                // 差额只剩「当时没有已知前台应用」的时段（启动初期 / exclude 命中）。
                // 归给「本次事件时」的应用是安全的：切窗动作（Alt+Tab、点任务栏）本身
                // 也是一次键鼠事件，会把上一段静默期封口在前一个应用上，
                // 不会出现「在 A 看了半小时却记到 B 头上」。
                if let Some(app) = agg.current_app.clone() {
                    *agg.apps.entry((day_key, app)).or_insert(0) += after;
                }
            }
        }
        drop(agg);
        crate::plugins::host::record_pomodoro_key(key_name);
    }

    /// 今日计数（内存缓存值）。
    pub fn today_count(&self) -> u64 {
        self.state.today_count.load(Ordering::Relaxed)
    }

    /// 今日缓存对应的日期键（YYYYMMDD）。显示侧拿它跟 [`current_day_key`] 比：
    /// 不相等就说明**今天还没有任何输入**，缓存里是昨天的数（清零发生在下一条事件上）。
    pub fn today_day_key(&self) -> u64 {
        self.state.today_key.load(Ordering::Relaxed)
    }

    /// **显示用**的今日计数：缓存日期不是今天 ⇒ 0。
    ///
    /// 写线程只在 `record`（下一条事件）上做跨天清零，而读侧（统计线程 500ms 一拍、
    /// 插件 `today_count`）随时可能在午夜之后先被问到。少了这一步，程序挂过午夜、
    /// 今天还没输入之前，卡片与悬浮窗会把**昨天一整天的数**当成"今日"显示。
    pub fn today_count_for_display(&self) -> u64 {
        today_cache_for_display(
            self.today_day_key(),
            current_day_key(),
            self.today_count(),
            0,
        )
        .0
    }

    /// 见 [`Self::today_count_for_display`]：同一把尺子，活跃秒数也按日对一次。
    ///
    /// ⚠ 今天**没有生产调用方**（2026-10-30 按现量收口：全仓零引用，界面上那个「今日活跃时长」
    /// 走的是查库那条路 `data.rs` 的 `today_app_seconds`，天然按日；插件侧只暴露 `today_count`）。
    /// 留着是因为它是那把尺子的另一半：**谁哪天改成显示内存缓存里的活跃秒数**（为了少一次查库），
    /// 就必须走这里而不是 `today_active_seconds()` —— 后者跨午夜、今天还没输入时会交回昨天的整段。
    /// 与 `manager.rs` 里"原生端到今天还没接这条线"同一族：写清楚没接线，别让人以为保护已经生效。
    pub fn today_active_for_display(&self) -> u64 {
        today_cache_for_display(
            self.today_day_key(),
            current_day_key(),
            0,
            self.today_active_seconds(),
        )
        .1
    }

    /// 今日活跃秒数（内存缓存值）。
    pub fn today_active_seconds(&self) -> u64 {
        self.state.today_active.load(Ordering::Relaxed)
    }

    /// 清掉「上一次事件时刻」这把锚：暂停开始时调用。
    ///
    /// `record` 用 `timestamp - last_ts`（≤ ACTIVE_GAP_SECS）算活跃时长；暂停期间
    /// 不记录事件，锚停在暂停前那一刻 —— 恢复后的第一条事件会把**整段暂停**算成
    /// 活跃（只要 ≤60 秒），并同时记到暂停前那个应用头上。暂停的语义是"这段时间
    /// 不统计"，所以进入暂停时把这把锚清零。
    pub fn reset_active_anchor(&self) {
        let mut agg = self.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        agg.last_ts = 0;
    }

    /// 采集线程调用：更新「当前前台应用」（None = 无可归属应用）。
    ///
    /// 这里**不累计秒数** —— 秒数由 `record` 在键鼠事件发生时按事件间隔写入，
    /// 与应用活跃时长共用同一个门限，因此两个指标天然可比。
    pub(crate) fn set_current_app(&self, name: Option<&str>) {
        let mut agg = self.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        match name {
            // 名字没变就不重建 String：每秒采样一次，避免无谓分配
            Some(n) if agg.current_app.as_deref() != Some(n) => {
                agg.current_app = Some(n.to_string());
            }
            Some(_) => {}
            None => agg.current_app = None,
        }
    }

    /// 设备维度统计：记录一次某设备的输入（独立口径，不进主统计）。
    ///
    /// 只累加 `devices` 聚合 —— **不碰 daily/hourly/keys/active**：
    /// 主统计由 rdev 低级钩子负责，本方法来自 Raw Input 侧信道，
    /// 两条链路的过滤规则不同（Raw Input 只收真实硬件输入、
    /// 不做长按去重/修饰键过滤），数字不追求与键鼠统计相等。
    ///
    /// 设备登记（名称/类型）在首个事件时写入 `device_meta` 一次，
    /// 之后同名调用零开销（名称未变不重建 String）。
    pub fn record_device(&self, device_key: &str, name: &str, kind: &str, timestamp: i64) {
        let mut agg = self.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        match agg.device_meta.get_mut(device_key) {
            Some(meta) => {
                // 类型冲突（同一实例产生了鼠标+键盘两类事件）→ hybrid
                if meta.kind != kind && meta.kind != "hybrid" {
                    meta.kind = "hybrid".to_string();
                }
                if meta.name != name {
                    meta.name = name.to_string();
                }
            }
            None => {
                agg.device_meta.insert(
                    device_key.to_string(),
                    DeviceMeta {
                        name: name.to_string(),
                        kind: kind.to_string(),
                    },
                );
            }
        }
        let day_key = queries::day_key_of_ts(timestamp);
        *agg.devices
            .entry((day_key, device_key.to_string()))
            .or_insert(0) += 1;
    }

    /// 设备 × 键名明细：记录某设备的某个按键/滚轮一次（供设备详情排行）。
    ///
    /// 与 [`Self::record_device`] 同源同口径，只是多带一个键名维度；
    /// 调用方一次输入同时调用两者（次数 + 键名），键名明细不单独进 devices 计数。
    pub fn record_device_key(&self, device_key: &str, key_name: &str, timestamp: i64) {
        let mut agg = self.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        let day_key = queries::day_key_of_ts(timestamp);
        *agg.device_keys
            .entry((day_key, device_key.to_string(), key_name.to_string()))
            .or_insert(0) += 1;
    }

    /// 是否有未落库的增量（重聚合前判断是否需要先 flush）。
    pub fn has_pending(&self) -> bool {
        !self
            .state
            .agg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// 今日**尚未落库**的按键增量（内存聚合里今日那一份）。
    ///
    /// 统计线程用它把「近 n 天」那张卡片补成逐键动的：库里那份窗口和只到上次
    /// flush（默认 10 秒）为止，不加这个量，卡片就只能每 10 秒跳一次。
    /// 落库之后今日那项会被清空、库里同时长出同一批 → 加上它不会重复计数。
    pub fn today_pending_count(&self) -> i64 {
        let dk = queries::day_key_of_date(chrono::Local::now().date_naive());
        // 锁序与写线程一致：agg → in_flight。
        let agg = self.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        let mut pending = agg.daily.get(&dk).copied().unwrap_or(0);
        // 落库管道里的那一批已经从 `agg` 取走、结果还没出来（SQLite IO 在锁外跑，
        // 库忙时最长要等 busy_timeout 那一截）。只读 `agg` 的话，每次 flush 期间
        // 这个数都会掉成 0 而库里还没长出同一批 —— 统计线程拿它补「近 N 天」，
        // 屏上那几张卡片就会在每 10 秒一次的落库窗口里少一截再弹回。
        pending += self
            .state
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .daily
            .get(&dk)
            .copied()
            .unwrap_or(0);
        drop(agg);
        pending.max(0)
    }

    /// 重新统计「今日按键数 + 今日活跃时长」这两个内存缓存。
    ///
    /// ⚠ 这一句**曾经**是许愿（2026-10-29 上午现量：全仓只有本文件里三条用例在调它，
    /// 文档却写着"导入或外部写库之后调用"）。当天补上了第一个真调用方：原生端设置页那颗
    /// 「导入旧版库」在 `data-op` 后台线程上走 `collect::reanchor_today_after_external_write()`
    /// 转进来。理由就在这条链上：显示侧读的是那两个内存缓存（`today_count_for_display`
    /// **只认缓存、不把库值加回来**），而缓存只在 `start()` 建一次基准、`record()` 往上加、
    /// 写线程自己那一次跨午夜重锚（本文件下面的 `reanchor_today`）时动 —— 而导入是往库里写行、
    /// 一条事件都不产生，所以不重锚的症状是"回执说导入 N 条、屏上那个今日还是导入前的数"，
    /// 一直到下次重启才对上。
    ///
    /// ⚠ 别把上面读成"所有外部写入口都会重锚"：**按日期删除、`--reset`、归档今天仍然没有**
    /// 调它（前两者是另一条命令的进程，进程一退缓存就无所谓；跨午夜那一次由 `reanchor_today` 管）。
    /// 要不要给原生端的删除/清空按钮也接上，仍是一句口径题，等点。
    ///
    /// 两个都得刷：落库是 `seconds = seconds + excluded.seconds` 的增量式，所以
    /// 导入进来的时长不会丢，但内存里那个基准还是旧的 —— 界面上的「今日活跃时长」
    /// 会一直少着一截，直到下次重启才补回来。以前这里只刷了次数。
    /// 先 flush 再读聚合表，两个数取的是同一份已落库的状态。
    ///
    /// flush 只等 3 秒，超时是常态而非例外（写线程正在重试退避、库被别的连接占着），
    /// 而那批增量随后才落库 —— 所以锚定值不能只取库值：`库里的今日聚合 + 内存里
    /// 尚未落库的今日增量` 才是今日真值。原来超时后照用库值，等于把那批增量从
    /// 「今日」里抹掉，而 `today_count` 之后只会往上加，一整天都补不回来
    /// （「总计」卡片和悬浮窗跟着偏小）。
    pub fn recompute_today_totals(&self) -> bool {
        let flushed = self.flush_confirmed(true);
        let agg = self.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        self.state
            .today_key
            .store(current_day_key(), Ordering::Relaxed);
        let today_dk = queries::day_key_of_date(chrono::Local::now().date_naive());
        let pending_count = agg.daily.get(&today_dk).copied().unwrap_or(0).max(0) as u64;
        let pending_active = agg.active.get(&today_dk).copied().unwrap_or(0).max(0) as u64;
        let landed = today_landed_totals(today_dk);
        let base_count = self.state.today_count.load(Ordering::Relaxed);
        let base_active = self.state.today_active.load(Ordering::Relaxed);
        if !flushed {
            tracing::warn!("recompute_today_totals: flush 未确认完成，今日基准只追平不回退");
        }
        // flush 确认完成 → 库值 + 内存增量就是今日真值，照它重锚（含"库变小"的场景，
        // 例如 --reset 之后）。超时 → 那批增量可能已被写线程从 agg 里取走、正卡在重试
        // （既不在库里也不在 agg 里），而内存基准**是含它的** → 只能取 max，
        // 让今日只会追平、不会倒退。
        // 库值压根没答上来（`None`）时走同一保守分支的另一头：连 max 的左边都没有，
        // 就保持基准不动 —— 把"读不出来"当 0 落进 store 就是今天偏一整天的开始。
        let (new_count, new_active) = match landed {
            Some((count, seconds)) => {
                let landed_count = count.max(0) as u64 + pending_count;
                let landed_active = seconds.max(0) as u64 + pending_active;
                if flushed {
                    (landed_count, landed_active)
                } else {
                    (landed_count.max(base_count), landed_active.max(base_active))
                }
            }
            None => {
                tracing::warn!(
                    "recompute_today_totals: 今日库值读不出来，这次不重锚（今日保持 {base_count} 次 / \
                     {base_active} 秒）—— 上面的错误日志写了为什么；等库能读了再点一次即可补全"
                );
                (base_count, base_active)
            }
        };
        self.state.today_count.store(new_count, Ordering::Relaxed);
        self.state.today_active.store(new_active, Ordering::Relaxed);
        let complete = flushed && landed.is_some();
        self.state
            .today_reanchor
            .store(!complete, Ordering::Release);
        drop(agg);
        complete
    }

    /// 立即 flush：发信号让写线程落库。`wait=true` 时阻塞等待完成。
    pub fn flush(&self, wait: bool) {
        let _ = self.flush_confirmed(wait);
    }

    /// 同 [`Self::flush`]，但把"这批增量是否已确认落库"告诉调用方。
    /// `wait=false` 恒返回 false：没等过就不能声称落完了。
    ///
    /// **备份前的调用方必须看这个返回值**：`flush(true)` 最多等 3 秒，写线程正卡在
    /// SQLite 的 busy_timeout（15 秒）里时会超时，而备份照样能读出库来 —— 那份备份
    /// 就少了最后一批还在内存里的统计，界面上却是一句"备份完成"。退出备份那条路
    /// 早就为同一件事把备份挪到了 `stop()` 之后（见 `db/mod.rs::shutdown`）。
    pub fn flush_confirmed(&self, wait: bool) -> bool {
        if !wait {
            let _ = self.state.sig_tx.send(Signal::Flush { done: None });
            return false;
        }
        let (tx, rx) = mpsc::channel();
        if self
            .state
            .sig_tx
            .send(Signal::Flush { done: Some(tx) })
            .is_err()
        {
            return false;
        }
        match rx.recv_timeout(Duration::from_secs(3)) {
            // 回了话，但那批里有年度库没写进去（失败的部分已回填内存，下次 flush 重试）。
            // 对"我要在读库前确认盘上含这批增量"的调用方来说，这和没回音是同一个结论，
            // 但原因不一样，日志得按原因说：否则排查时会去查一个并不忙的写线程。
            Ok(true) => true,
            Ok(false) => {
                tracing::warn!(
                    "flush 已回话，但这批增量有年度库没写进去（失败部分已回填内存，下次再试）"
                );
                false
            }
            Err(e) => {
                tracing::warn!("flush 等待超时（3 秒），写线程可能繁忙，增量仍在内存中: {e}");
                false
            }
        }
    }

    /// 停止写线程（退出前 flush 残留）。
    ///
    /// **两支都要兜底**，理由不同：
    ///  - 线程 3 秒内没停（磁盘忙/库被锁）：那批正在 SQLite IO 里，进程先走就得靠恢复文件；
    ///  - 线程干净退出了，但末次落库失败、批次被 `flush_pending` 回填进 `agg`：这一支原先
    ///    **什么都不写**，于是"年度库整天写不进去 + 用户正常点退出"= 全天增量随进程消失、
    ///    盘上零痕迹，而退出日志照打"数据库已关闭"。
    ///
    /// 数据从内存取走（`take=true`），下次启动回放后写线程即使随后恢复也不会再写一份（防重复计数）。
    /// 无条件调用是安全的：`snapshot_recovery` 自己判空（`agg ∪ 在途` 为空就直接返回），
    /// 正常退出不该凭空留下恢复文件。
    pub fn stop(&self) {
        let _ = self.state.sig_tx.send(Signal::Stop);
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.state.alive.load(Ordering::Relaxed) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        snapshot_recovery(&self.state, true);
    }

    /// 线程是否存活。
    pub fn is_alive(&self) -> bool {
        self.state.alive.load(Ordering::Relaxed)
    }

    /// `stop()` 之后继续等到线程真的退出（最多 10 秒）。
    ///
    /// `stop()` 只等 3 秒，超时就先写恢复文件再返回 —— 那时线程可能还在做
    /// 最后一次 flush，而它会照着自己记下的 `app_dir` 去 `open_rw`。生产里
    /// 目录不会被删，无所谓；测试里紧跟着就是 `TestAppDir` 的 Drop 删目录，
    /// 于是那个目录连带 `data/focusflow_YYYY.db` 被重新建出来
    /// （实测每个全量跑多 1~2 个 `%TEMP%` 目录）。
    ///
    /// 等的是 `alive`，而它只在末次 flush **之后**才置 false，所以等到就等于
    /// "再没有人会往这个目录写"。
    pub fn stop_and_wait(&self) {
        self.stop();
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.state.alive.load(Ordering::Relaxed) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        if self.state.alive.load(Ordering::Relaxed) {
            tracing::warn!("DB 写入线程 10 秒内没退出，后续落盘可能写到别的目录");
        }
    }

    /// 成功落库序号（有实际写入才递增）。
    pub fn flush_seq(&self) -> u64 {
        self.state.flush_seq.load(Ordering::Relaxed)
    }
}

/// 未落库增量恢复文件路径。
fn recovery_path() -> std::path::PathBuf {
    paths::data_dir().join("agg_recovery.json")
}

/// 回放之后给恢复文件留的副本名：等首批增量真的落库才删。
fn recovery_kept_path() -> std::path::PathBuf {
    paths::data_dir().join("agg_recovery.replayed.json")
}

/// 恢复文件的序列化格式：JSON 对象键必须是字符串，故整数键的 map 一律转成
/// 元组数组（AggDeltas 本身保持 HashMap 以保证热路径效率）。
#[derive(serde::Serialize, serde::Deserialize)]
struct AggDeltasFile {
    daily: Vec<(i64, i64)>,
    hourly: Vec<((i64, i64), i64)>,
    keys: Vec<(i64, Vec<(String, i64)>)>,
    active: Vec<(i64, i64)>,
    apps: Vec<((i64, String), i64)>,
    devices: Vec<((i64, String), i64)>,
    /// 设备 × 键名明细。旧版恢复文件没有该字段 → 用 default 兼容
    #[serde(default)]
    device_keys: Vec<((i64, String, String), i64)>,
    last_ts: i64,
}

impl From<&AggDeltas> for AggDeltasFile {
    fn from(a: &AggDeltas) -> Self {
        Self {
            daily: a.daily.iter().map(|(k, v)| (*k, *v)).collect(),
            hourly: a.hourly.iter().map(|(k, v)| (*k, *v)).collect(),
            keys: a
                .keys
                .iter()
                .map(|(dk, m)| (*dk, m.iter().map(|(k, v)| (k.clone(), *v)).collect()))
                .collect(),
            active: a.active.iter().map(|(k, v)| (*k, *v)).collect(),
            apps: a.apps.iter().map(|(k, v)| (k.clone(), *v)).collect(),
            devices: a.devices.iter().map(|(k, v)| (k.clone(), *v)).collect(),
            device_keys: a.device_keys.iter().map(|(k, v)| (k.clone(), *v)).collect(),
            last_ts: a.last_ts,
        }
    }
}

impl From<AggDeltasFile> for AggDeltas {
    fn from(f: AggDeltasFile) -> Self {
        Self {
            daily: f.daily.into_iter().collect(),
            hourly: f.hourly.into_iter().collect(),
            keys: f
                .keys
                .into_iter()
                .map(|(dk, m)| (dk, m.into_iter().collect()))
                .collect(),
            active: f.active.into_iter().collect(),
            apps: f.apps.into_iter().collect(),
            devices: f.devices.into_iter().collect(),
            device_keys: f.device_keys.into_iter().collect(),
            // 会话态不透传恢复文件：回放后由采集线程重新填充
            // （设备名称在下一个输入事件时重新登记）
            device_meta: HashMap::new(),
            last_ts: f.last_ts,
            current_app: None,
        }
    }
}

/// 把未落库增量快照写到恢复文件。
/// `take=true` 时同时从内存聚合移除：用于 stop 超时 / panic（进程即将终止），
/// 数据此后只存在于文件中，避免写线程随后恢复后再次落库造成重复计数。
/// 在途批次只在「结果还没出来」时属于快照；已经有一部分年份落成的，只快照失败部分。
///
/// 全程持有 agg 锁，且**先写盘成功、后从内存取走**：原先是"先取走再写盘"，
/// 写失败只留一行 `tracing::error!` 就 return —— 那批增量既不在库里、也不在
/// 文件里，等于在最需要兜底的时刻（线程已经不收增量了）把数据凭空抹掉。
/// 持锁跨写盘还顺带堵掉了取走与落库之间的竞态：写线程的 `flush_pending`
/// 同样要拿这把锁（它的 SQLite IO 在锁外做），所以在它看来这批增量从未消失过。
fn snapshot_recovery(state: &WriterState, take: bool) {
    // try_lock：panic 可能发生在持有 agg 锁的线程，此时放弃快照（进程即将终止）
    let Ok(mut agg) = state.agg.try_lock() else {
        // 这是**唯一的**兜底机制，静默失效等于让人以为有文件在兜着。这里没什么可救的
        // （锁在谁手里都写不了盘），但至少要留下一行能在日志里查到的话。
        tracing::error!(
            "兜底快照拿不到 agg 锁，本次没有写出恢复文件：未落库增量只存在于内存，进程一退就没有了"
        );
        return;
    };
    // 快照范围是 agg ∪ 在途批次：只按 agg 写文件的话，正在落库的那一批
    // （`flush_pending` 已在 agg 锁内取走、SQLite IO 还在锁外跑）会同时不在库里、
    // 不在内存里、也不在兜底文件里 —— 而这恰恰是 stop 超时/panic 最常见的形态。
    let mut merged = agg.clone();
    if !state.in_flight_settled.load(Ordering::Acquire) {
        merged.merge_in(&state.in_flight.lock().unwrap_or_else(|e| e.into_inner()));
    }
    // 第三次：上一份兜底文件"取走"的那一批。`take=true` 会把批次从 agg 挪进
    // `snapshot_taken`，此后它**只剩两处副本**：内存里那一份和盘上那一份。
    // 只按 agg ∪ 在途重写文件的话（panic 钩子在 stop 之后再插一次就是这条，
    // 见 `logger.rs` 的 hook → `panic_recovery_snapshot`），tmp+rename 正好把带着
    // 它的那份文件盖掉 —— 于是那批既不在库里（正因为写不进去才要兜底）、
    // 不在 agg（已被取走）、也不在文件里，进程一退就真的没有了。
    // `settle_after_stop_snapshot` 并回之后这把是空的，所以不会重复计数。
    merged.merge_in(
        &state
            .snapshot_taken
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    );
    if merged.is_empty() {
        return;
    }
    let json = match serde_json::to_string(&AggDeltasFile::from(&merged)) {
        Ok(j) => j,
        Err(e) => {
            tracing::error!("恢复文件序列化失败: {e}");
            return;
        }
    };
    // 临时文件 + rename，避免写一半崩溃留下残缺 JSON
    let path = recovery_path();
    std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new("."))).ok();
    let tmp = path.with_extension("json.tmp");
    let result = std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, &path));
    match result {
        Ok(()) => {
            tracing::warn!(
                "未落库增量已写入恢复文件 {}（下次启动回放）",
                path.display()
            );
            if take {
                let taken = agg.take_for_flush();
                // 留一份：这批既不在库里也没在落库管道里，此刻唯一的副本是那个文件。
                // settle 时要么并回内存（由随后的 flush 或重做的快照接手），要么…
                // 没有要么 —— 不并回来就是"退出即丢"。
                state
                    .snapshot_taken
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .merge_in(&taken);
            }
            // 让写线程知道"文件里此刻有一批结果未定的在途数据"，出结论后必须收敛
            //（见 [`settle_after_stop_snapshot`]），否则成功落库的那批会被重放第二次。
            state.stop_snapshot_taken.store(true, Ordering::Relaxed);
        }
        // 写失败就**不**取走：增量仍在内存里，至少不比修前更糟
        Err(e) => tracing::error!("恢复文件写入失败 {}: {e}", path.display()),
    }
}

/// 在途批次出结论之后，把 [`snapshot_recovery`] 留下的恢复文件收敛成"此刻真正未落库的集合"。
///
/// 快照写的是 `agg ∪ 在途`，而那一批随后可能**成功落库** —— 文件继续留在盘上，
/// 下次启动就会把同一批数据再回放一遍（落库是 `count = count + excluded` 的累加式，
/// 没有去重键）。所以只能由"拿到结果的那个人"来收尾：
/// - 落成了 → 内存里也没有未落库的增量了 → 把文件**中和成空增量再删**
///   （只删不行：删不掉是常态，见 [`neutralize_recovery_file`]）；
/// - 最终失败并已回填 → 那批仍在 agg 里 → 按当前内容重做快照（take 语义同 stop）。
///
/// 没做过快照时（正常周期 flush）第一步就返回，不碰盘。
fn settle_after_stop_snapshot(state: &WriterState) {
    if !state.stop_snapshot_taken.swap(false, Ordering::Relaxed) {
        return;
    }
    // 先把"只存在于文件里、从没进过落库管道"的那一批并回内存（锁序 agg → snapshot_taken，
    // 与 snapshot_recovery 那一侧同序）。不并的话下面看到的"agg 已空"并不代表"全部落库了"，
    // 删文件就会把还没落库的这批一起抹掉 —— 退出即永久丢，且日志会写成"已确认落库"。
    {
        let mut agg = state.agg.lock().unwrap_or_else(|e| e.into_inner());
        let taken = std::mem::take(
            &mut *state
                .snapshot_taken
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        if !taken.is_empty() {
            agg.merge_in(&taken);
        }
    }
    let agg = state.agg.lock().unwrap_or_else(|e| e.into_inner());
    if agg.is_empty() {
        drop(agg);
        neutralize_recovery_file();
        return;
    }
    drop(agg);
    tracing::warn!("在途批次最终没落库，按当前未落库增量重写恢复文件");
    snapshot_recovery(state, true);
}

/// 这批已经确认落库 ⇒ 让恢复文件再也回放不出东西，然后顺手删掉它。
///
/// **顺序刻成"先把内容中和成空增量，再删"，而不是只 `remove_file`。**
/// 这台机器上"删不掉"是常态而不是意外：`maintenance.rs` 有一条按实测钉住的用例
/// `a_readonly_handle_blocks_rename_and_delete_but_not_copy_or_overwrite`（`c0b7a44`）
/// —— 别的进程握着句柄时 `rename` 与 `remove_file` 返回 os error 32，而**就地覆盖写
/// 仍然成功**。原先那一支只删、失败就打一行 error 就返回，于是"这一次没删掉"直接
/// 升级成"每次开机把同一批再加一遍"：落库是 `count = count + excluded` 的纯累加、
/// 没有幂等键，多出来的量永久留在统计里，而且除了那行日志之外再没有任何痕迹。
/// 上层 [`take_recovery`] 改不动这个结局 —— 它在"文件里的数据可能还没落库"那一侧
/// 必须保住副本，能判断"已经落库了"的只有这里。
fn neutralize_recovery_file() {
    let path = recovery_path();
    // 先问一次"这个名字上是什么"，三种结局分开。旧写法 `!path.is_file()` 把"属性问不出"
    // 和"同名被非文件占着"都折成"没有要中和的东西"，一句不说就走 —— 而漏做这一次中和的
    // 代价是下次开机把同一批**再加一遍**（落库是 `count = count + excluded` 的纯累加，
    // 没有幂等键）。
    match std::fs::metadata(&path) {
        // 确认没有（快照根本没写出来：写失败时不取走，数据一直在内存里）——这里也不许
        // 顺手建出一个空壳，`neutralizing_leaves_no_file_when_there_was_none_to_begin_with` 钉着。
        Err(e) if crate::data_location::is_confirmed_absent(&e) => return,
        // 问不出：按「可能在」处理，宁可多写一个空壳，不能沉默。
        Err(e) => tracing::warn!(
            "恢复文件（{}）的属性问不出（{e}）：按「可能在」处理，照常中和",
            path.display()
        ),
        Ok(m) if !m.is_file() => {
            tracing::warn!(
                "恢复文件（{}）的名字被非文件占着：这一次中和没做成，若那个位置里还有未落库的\
                 增量，下次启动可能把同一批再加一遍",
                path.display()
            );
            return;
        }
        Ok(_) => {}
    }
    let json = match serde_json::to_string(&AggDeltasFile::from(&AggDeltas::default())) {
        Ok(j) => j,
        Err(e) => {
            tracing::error!("恢复文件的空内容序列化失败: {e} —— 下次启动可能把这批再加一遍");
            return;
        }
    };
    if let Err(e) = std::fs::write(&path, json) {
        tracing::error!(
            "恢复文件中和失败 {}: {e} —— 这批已经落过库了，下次启动会把同一批再加一遍。\
             请关掉握着这个文件的程序（杀软实时扫描、同步盘）之后删掉它。",
            path.display()
        );
        return;
    }
    // 删不掉已经不影响正确性了，只是目录里多一个空壳
    match std::fs::remove_file(&path) {
        Ok(()) => tracing::info!("在途批次已确认落库，删除恢复文件 {}", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(
            "恢复文件已中和成空增量但删不掉 {}: {e}（不影响统计，回放它等于什么都不加）",
            path.display()
        ),
    }
}

/// 今日那两个数**已经在库里的**部分：`Some((活跃次数, 活跃秒数))`。
///
/// `None` 表示"这一问没答上来"（库打不开、聚合表读不出来），它和"库里今天就是 0"
/// 是两件相反的事：拿着 `None` 当 0 重锚，会把内存里本来**正确**的今日基准压成 0，
/// 而那两个缓存之后只往上加 —— 今日整天偏小，「总计」卡片与悬浮窗跟着偏，
/// 且没有任何一行日志说它少算了。调用方拿到 `None` 时必须"保持原样"，不是"按 0 重锚"。
///
/// 这条 SQL 只许有一份：`start()`（启动时的今日基准）、`recompute_today_totals`
/// （先 flush 再读；调用方目前只有原生端「导入旧版库」那一条，见它自己的文档）与
/// [`reanchor_today`]（写线程自己调，不等 flush）算的是同一个量，
/// 两处各写一遍就是本仓那个"一把尺子抄多处、改一漏一"的老形状 —— 而抄的那两份还各自
/// 开一次连接、各折一次 0，于是"一半读不到"会锚出半对半错的今日。
fn today_landed_totals(today_dk: i64) -> Option<(i64, i64)> {
    let path = paths::current_year_db_path();
    let conn = match connection::open_ro(&path) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("今日库值读不出来：{} 开不起来: {e}", path.display());
            return None;
        }
    };
    match conn.query_row(
        "SELECT COALESCE(SUM(count), 0), COALESCE(SUM(seconds), 0) \
         FROM daily_counts WHERE date_key = ?1",
        [today_dk],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    ) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::error!("今日库值读不出来（date_key={today_dk}）: {e}");
            None
        }
    }
}

/// 写线程自己用的"今日"重锚：把三个缓存按 **库里的今日聚合 + 内存里未落库的今日增量**
/// 重算一遍。唯一的触发原因是时钟往回跨过午夜，见 `WriterState::today_reanchor`。
///
/// 与 `DbWriter::recompute_today_totals` 的差别只有一处，但那一处是要命的：
/// **它不发 `Signal::Flush`、也不等回音。** 那个函数开头要 `flush_confirmed(true)`，
/// 而那是"把消息投给写线程、然后阻塞等它回话"的形状（见其实现）—— 由写线程自己调就是
/// 等一个永远不会被处理的请求，白卡满 3 秒还把 flush 判成超时。走到本函数这条路上时
/// 那一步也没有意义：调用点正是写线程本身，且它每 tick 都在同步地跑 `flush_pending`，
/// 没有别人的 flush 在飞，所以"库值 + 内存增量"本来就是一致的瞬间。
///
/// 交出**这一拍做成了没有**（`#[must_use]`）：调用方把 false 排回去重试。原先回 `()`，
/// 而唯一的置位者 `record()` 只在往回跨过午夜那一次点一下旗标 —— 旗标被摘掉又没人补，
/// 日志里那句"下一次能读到时会重新对齐"就成了一句谁也承诺不了的许诺。
#[must_use = "重锚有没有做成要交给调用方排队重试，不许丢弃"]
fn reanchor_today(state: &WriterState) -> bool {
    // 日期键必须先立，与 `recompute_today_totals` 同一顺序：`record()` 跑在隔壁线程，
    // 它看见 `today_key` 不是今天就 `store(0)` 那两个基准，而基准之后只往上加。
    // 先算基准、后立键 ⇒ 中间隔着一次 SQLite 读的那几毫秒里只要有一次按键落下，
    // 刚算好的整天基准就被清零后再加 1，「今日」剩 1 次且一整天补不回来。
    // record 热路径也走这把锁：基准与并发新增量必须一笔提交，不能在读库后
    // 用旧快照 store 覆盖已经 fetch_add 的新数。
    let agg = state.agg.lock().unwrap_or_else(|e| e.into_inner());
    state.today_key.store(current_day_key(), Ordering::Relaxed);
    let today_dk = queries::day_key_of_date(chrono::Local::now().date_naive());
    let pending_count = agg.daily.get(&today_dk).copied().unwrap_or(0).max(0) as u64;
    let pending_active = agg.active.get(&today_dk).copied().unwrap_or(0).max(0) as u64;
    let landed = today_landed_totals(today_dk);
    // 读不出来时**什么都不写**：把 `None` 当 0 用，等于把整天已经落库的活跃数从今日里
    // 抹掉，而这两个缓存之后只往上加 —— 一次瞬时读不动就让今日整天偏小，且没人知道。
    // 保持原样最多让今日多带着上一天的数（日期键已经先立好了，见上面那段），
    // 等下一拍能读时重锚就正过来（排队见 `reanchor_retry_due`）。
    let (count, seconds) = match landed {
        Some(v) => v,
        None => {
            tracing::warn!(
                "跨午夜重锚这一拍没做成：今日库值读不出来，内存基准保持原样（{pending_count} 次增量已含）；\
                 每秒再试一次，读到为止"
            );
            return false;
        }
    };
    state
        .today_count
        .store(count.max(0) as u64 + pending_count, Ordering::Relaxed);
    state
        .today_active
        .store(seconds.max(0) as u64 + pending_active, Ordering::Relaxed);
    drop(agg);
    true
}

/// 没做成的那一拍多久再试一次（见 `reanchor_retry_due`）。
const REANCHOR_RETRY_GAP: Duration = Duration::from_secs(1);

/// 没做成的那一拍该怎么排队：`None` = 没有在等的重锚；`Some(t)` = 上一次试的时刻。
///
/// 为什么不每个 tick（≤100 毫秒）都试：那一问是开库 + 查询，读不动的时候 10 次/秒
/// 既打不动源头、又把日志刷成一堵墙（`today_landed_totals` 每次失败都 `error!` 一行）。
/// 为什么不能不试：置位只有一次，跳过的这一拍就是"少报到下次重启"。
fn reanchor_retry_due(last_try: Option<Instant>, now: Instant, gap: Duration) -> bool {
    match last_try {
        None => false,
        Some(t) => now.duration_since(t) >= gap,
    }
}

/// 读取恢复文件（启动回放）。
///
/// 返回 `(回放进内存的增量, 要留到首批落库之后再删的副本路径)`。
/// 原来读到就 `remove_file`，而回放的数据要等**首次周期 flush**（默认 10 秒）才进库
/// —— 这 10 秒里再崩一次/断电，那批增量就二次丢失，而且盘上连痕迹都没有。
/// 现在改成改名留一份：改名成功就等于"不会被第二次回放"（下次启动只看
/// `agg_recovery.json`），删除则推迟到写线程确认首批增量真的落库之后。
/// 解析失败同样改名（不再重读重败），但不必等落库 —— 没有数据要保护。
///
/// 三个结局要分开：改名走 ⇒ 第二个字段是副本路径；改不动但删掉了原文件 ⇒ 第二个字段是
/// `None`（根本没有副本可"等资源落库后再删"）；两样都失败 ⇒ **不回放**、文件留在原地。
///
/// 开头那一问也分两支：确认没有这个文件 ⇒ 安静（首次启动本来就没东西要回放）；
/// 文件在而这一刻读不动 ⇒ 同样不回放，但**要出一行**，否则"这批还没拿到"与
/// "本来就没有这批"在日志里长成同一个样子。
fn take_recovery() -> (Option<AggDeltas>, Option<std::path::PathBuf>) {
    let path = recovery_path();
    // 「还没这个文件」与「这一刻读不动」是两件事。原先一句
    // `let Ok(text) = read_to_string(&path) else { return (None, None) }` 把它们折成
    // 同一个安静早退：上一轮崩之前攒下的增量其实还躺在盘上（被杀软实时扫描握着、
    // 同步盘占位、移动盘刚唤醒），日志里却一个字没有，与"干净退出、本来就没东西要回放"
    // 一模一样 —— 而用户能做的（关掉握着文件的程序）恰好只能对着前一种形状说。
    // 结论仍然是保守的"不回放"，只是把问不出的那一支说出声。
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if crate::data_location::is_confirmed_absent(&e) => return (None, None),
        Err(e) => {
            tracing::error!(
                "启动回放读不出恢复文件（{}）: {e} —— 这一批不回放，文件留在原地，下次启动会再试。\
                 每次都出这一行，请查握着这个文件的程序（杀软实时扫描、同步盘占位）。",
                path.display()
            );
            return (None, None);
        }
    };
    let kept = recovery_kept_path();
    // Windows 上目标已存在时 rename 会失败（上次崩留下的副本还没到删除时机）→ 先清掉它。
    // 这里覆盖是安全的：那份副本的内容已经在这次的 agg_recovery.json 里被重新算过了
    // —— 上一轮回放进内存的增量如果没落库，进程就不会活着写新的恢复文件；落了库就已在库里。
    let mut kept_exists = std::fs::rename(&path, &kept).is_ok();
    if !kept_exists {
        let _ = std::fs::remove_file(&kept);
        kept_exists = std::fs::rename(&path, &kept).is_ok();
    }
    if !kept_exists {
        // 改名两度失败就退回旧行为：删掉原文件 —— 不能让同一份文件每次启动都重放一遍。
        // 但**连删也删不动**时必须停手：落库是 `count = count + excluded` 的纯累加、没有幂等键，
        // 原文件留在原地还照回放 = 每次开机把同一批再加一遍，多出来的量永久留在统计里，
        // 而这条分支原先一行日志都没有。口径：宁可少这一次历史，也不要无上限的虚高 ——
        // 文件留在原地才有人查得动。
        if let Err(e) = std::fs::remove_file(&path) {
            tracing::error!(
                "恢复文件既改不了名也删不掉（{}）: {e} —— 这批不回放，否则每次启动都把它再加一遍。\
                 请关掉握着这个文件的程序（杀软实时扫描、同步盘）之后再处理它。",
                path.display()
            );
            return (None, None);
        }
    }
    match serde_json::from_str::<AggDeltasFile>(&text) {
        Ok(v) => (Some(v.into()), kept_exists.then_some(kept)),
        Err(e) => {
            // 残片在哪要照着真的结局说：删掉原文件那一支没有残片可留。
            let where_ = if kept_exists {
                format!("残片在 {}", kept.display())
            } else {
                "原文件已清除".to_string()
            };
            tracing::error!("恢复文件解析失败（已丢弃，{where_}）: {e}");
            (None, None)
        }
    }
}

/// 首批增量已落库 → 可以扔掉回放副本了。幂等：没有副本时为空操作。
fn drop_recovery_leftover(state: &WriterState) {
    let Ok(mut slot) = state.recovery_leftover.lock() else {
        return;
    };
    let Some(path) = slot.take() else { return };
    match std::fs::remove_file(&path) {
        Ok(()) => tracing::debug!("回放副本已删除 {}", path.display()),
        // 删不掉不影响正确性：下次启动只读 agg_recovery.json，不会重放这个副本
        Err(e) => tracing::warn!("回放副本删除失败 {}: {e}", path.display()),
    }
}

// panic 兜底：panic hook（logger）在进程终止前调用 snapshot，
// 把未落库增量从内存移出并落盘，配合启动回放把异常终止的丢失窗口收到接近零。
static PANIC_WRITER: std::sync::Mutex<Option<std::sync::Arc<DbWriter>>> =
    std::sync::Mutex::new(None);

/// 注册全局 writer 引用（Database 创建后调用一次）。
pub fn register_panic_recovery(writer: std::sync::Arc<DbWriter>) {
    if let Ok(mut slot) = PANIC_WRITER.lock() {
        *slot = Some(writer);
    }
}

/// panic hook 调用：对未落库增量做兜底快照。幂等，未注册或无增量时为空操作。
pub fn panic_recovery_snapshot() {
    if let Ok(slot) = PANIC_WRITER.try_lock() {
        if let Some(w) = slot.as_ref() {
            snapshot_recovery(&w.state, true);
        }
    }
}

/// 备份开始前，对"内存里那一批增量"的三态读数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchFlush {
    /// 没有活的写线程（只读那一头、或线程已经停了）：本来就没有内存增量要等
    NoWriter,
    /// 这批确认落完了 ⇒ 这一份拷贝含到目前为止的每一次按键
    Landed,
    /// 等了 3 秒没等到（或那批里有年度库没写进去）⇒ **这一份拷贝少最后一批**
    Missed,
}

/// 备份前把内存里的增量逼出去，交回三态（见 [`BatchFlush`]）。
///
/// 为什么这件事住在 core、而不是"调用方自己记得先 flush"：`flush_confirmed` 的注释写着
/// 「备份前的调用方必须看这个返回值」，可备份走的是 core 的自由函数 `backup_database`，
/// 而 writer 握在调用方手里的那份 `Database` 里 —— 设置页那颗「执行」（在后台线程里，
/// 只拿到 config）、CLI 的 `--backup`（起的是只读库）、定时备份线程、破坏性操作前的
/// 兜底快照，四个调用方**一个都没有** writer，于是谁都没看，而它们都说"备份完成"。
/// 屏上那句「备份完成：5 份」底下可能正是一份少了最近几秒按键的账本。
pub fn flush_for_backup() -> BatchFlush {
    let writer = PANIC_WRITER
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().cloned());
    let Some(w) = writer else {
        return BatchFlush::NoWriter;
    };
    // 线程已经停了（退出收尾、或采集刚关掉）：再发一次 flush 只会白等 3 秒，
    // 而那批增量在 `stop()` 里已经做过兜底 —— 这一档不算"少了最后一批"。
    if !w.is_alive() {
        return BatchFlush::NoWriter;
    }
    if w.flush_confirmed(true) {
        BatchFlush::Landed
    } else {
        BatchFlush::Missed
    }
}

fn writer_loop(state: Arc<WriterState>, sig_rx: mpsc::Receiver<Signal>, flush_interval: Duration) {
    let mut last_flush = Instant::now();
    // 排着却没做成的那次重锚（`Some(上一次尝试的时刻)`）—— 见 `reanchor_retry_due`
    let mut reanchor_at: Option<Instant> = None;
    // 持久连接：跨年时重建，避免每批重开
    let mut conn: Option<Connection> = None;
    let mut conn_year: i32 = 0;

    loop {
        // 处理信号（100ms 超时，保证周期 flush 检查）
        let mut stop = false;
        loop {
            match sig_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Signal::Flush { done }) => {
                    let landed = flush_pending(&mut conn, &mut conn_year, &state);
                    if let Some(d) = done {
                        let _ = d.send(landed);
                    }
                    last_flush = Instant::now();
                }
                Ok(Signal::Stop) => {
                    stop = true;
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    stop = true;
                    break;
                }
            }
        }
        if stop {
            flush_pending(&mut conn, &mut conn_year, &state);
            state.alive.store(false, Ordering::Relaxed);
            tracing::info!("DB 写入线程已停止");
            return;
        }

        // 周期落库
        if last_flush.elapsed() >= flush_interval {
            flush_pending(&mut conn, &mut conn_year, &state);
            last_flush = Instant::now();
        }

        // 时钟往回跨过午夜那一次，`record()` 只敢置位（它在键鼠热路径上，读库会把
        // SQLite IO 压进每一次按键），重锚在这里做。摆在周期落库之后：这样读到的库值
        // 已经含刚落下去的那一批，未落库的部分由 `reanchor_today` 从 agg 里补。
        // 每个 tick（≤100 ms）看一眼标志；这一拍读不动时**不能把这拍丢掉** ——
        // 置位只有跨回午夜那一次，摘了旗标不补做，「今日」就停在跳表后的那个值一整天，
        // 而日志里只留下一句没人兑现的"下一次能读到时会重新对齐"。
        if state.today_reanchor.swap(false, Ordering::Relaxed) {
            tracing::warn!(
                "检测到本地日期往回跳（改时钟、NTP 回拨或向西跨时区）：按库里的真值重锚今日\
                 计数 —— 不重锚的话今天此前记下的量会被清零后一整天补不回来"
            );
            reanchor_at = Some(Instant::now());
            if reanchor_today(&state) {
                reanchor_at = None;
            }
        } else if reanchor_retry_due(reanchor_at, Instant::now(), REANCHOR_RETRY_GAP) {
            reanchor_at = Some(Instant::now());
            if reanchor_today(&state) {
                reanchor_at = None;
                tracing::info!("补做的跨午夜重锚已经对上（此前今日库值读不出来）");
            }
        }
    }
}

/// 确保连接指向 `year` 年份库（换年时重建）。
///
/// 两个失败点都必须把**原因**带出去：打不开库 = 用户的按键一直留在内存里，
/// 而原先的 `if let Ok(..)` / `.is_ok()` 把 `open_rw` 与 `ensure_schema` 的错误整个丢掉，
/// 日志里只剩一句"无可用连接"—— 是路径不存在、目录只读、被同步盘换成占位文件，
/// 还是库结构建不起来，运维侧完全看不出来（与 B14-1 已修的"吞掉线程失败"同族）。
/// 这里不打日志：一次落库要重试 3 次，最终错误由调用方写一条。
fn ensure_connection(
    conn: &mut Option<Connection>,
    conn_year: &mut i32,
    year: i32,
) -> Result<(), String> {
    if *conn_year == year && conn.is_some() {
        return Ok(());
    }
    // 换年或首次：重建连接
    *conn = None;
    let new_conn = open_year_db(year)?;
    ensure_year_schema(&new_conn, year)?;
    *conn = Some(new_conn);
    *conn_year = year;
    Ok(())
}

/// 打开某年的年度库（只开库，不建表）。
///
/// 拆成两步、各自带**属于自己那一步**的措辞：开库失败（路径是目录、文件不是 SQLite、
/// 目录只读）与建表失败（能打开却写不进去）在日志里必须是两种说法，否则排查时
/// 分不清是路径问题还是库被占住。
fn open_year_db(year: i32) -> Result<Connection, String> {
    let path = paths::year_db_path(year);
    connection::open_rw(&path)
        .map_err(|e| format!("打开 {year} 年库 {} 失败: {e:#}", path.display()))
}

/// 在已经打开的年度库上补齐表结构。
fn ensure_year_schema(conn: &Connection, year: i32) -> Result<(), String> {
    connection::ensure_schema(conn, year).map_err(|e| format!("初始化 {year} 年库结构失败: {e:#}"))
}

/// date_key（本地天数序号）落在哪一年。
fn year_of_day_key(dk: i64) -> i32 {
    queries::day_key_to_date(dk)
        .map(|d| d.year())
        .unwrap_or_else(paths::current_year)
}

/// 把内存增量落库（按年份库分批、每批单事务 UPSERT，失败重试，最终失败回填内存避免丢数据）。
///
/// 返回值是**「这批全部落成了没有」**：`false` 时失败的那半已回填 `agg`（下次重试，数据不丢），
/// 但此刻盘上的库里不含它 —— 要读库的人（备份、重锚今日）必须知道这件事。
/// 没有返回值的那几年，写线程对谁都回"处理过了"，缺哪一年的库只有日志知道。
/// 内存里本来就没有增量时也是 `true`：没有要落的东西 ≠ 没落成。
fn flush_pending(conn: &mut Option<Connection>, conn_year: &mut i32, state: &WriterState) -> bool {
    let pending = {
        let mut agg = state.agg.lock().unwrap_or_else(|e| e.into_inner());
        if agg.is_empty() {
            return true;
        }
        let taken = agg.take_for_flush();
        // 同一把锁内登记"这批已离开内存、结果还没出来"，恢复快照才看得见它。
        // clone 的代价是每 10 秒一次、量级是一天的增量，换的是退出时不丢数据。
        *state.in_flight.lock().unwrap_or_else(|e| e.into_inner()) = taken.clone();
        state.in_flight_settled.store(false, Ordering::Release);
        taken
    };

    // 增量按年份库切分后分别写入：跨年那一刻的按键必须落进它所属年份的库，
    // 否则归档会主键冲突、按日期查询会漏读（见 AggDeltas::split_by_year）。
    let mut parts = pending.split_by_year(year_of_day_key);
    // 只回填写失败的那一份，其他年份已成功落库的不重写
    let mut failed: Vec<AggDeltas> = Vec::new();
    let mut wrote_any = false;
    for (year, part) in parts.drain() {
        match flush_partition(conn, conn_year, year, &part) {
            Ok(()) => {
                wrote_any = true;
                state.flush_seq.fetch_add(1, Ordering::Relaxed);
                // 这一份落成了，才把按键增量交给插件的取件口。放在这里有两个理由：
                // 一是此刻 `agg` 锁早就放了（上面那个块结束就放），二是写失败的年份会重试，
                // 提前交就等于让同一个键的增量被插件数两遍。
                // 写线程不进 Lua —— `Lua` 不是 Send，VM 只能在 GUI 线程碰（plugins/manager.rs 顶部）。
                let merged = part.merged_key_deltas();
                if !merged.is_empty() {
                    crate::plugins::manager::queue_key_batch(merged);
                }
            }
            Err(e) => {
                tracing::error!("聚合落库最终失败（{year} 年）: {e}");
                failed.push(part);
            }
        }
    }
    if failed.is_empty() {
        // 这一批**全部**落成，启动回放留的副本到这里才完成使命（见 take_recovery）。
        // 原先判的是 `wrote_any`（有任何一半落成就扔）：元旦当晚一份增量常跨两个年份库，
        // 新年库写成、旧年库失败并回填内存，副本却在那一行被删掉 —— 旧年那半只剩内存里
        // 那一份，进程一退（或当场崩）就两头落空、盘上连痕迹都没有。
        if wrote_any {
            drop_recovery_leftover(state);
            // 这一批可能刚把某个年度库建出来（首次安装后的第一次写入、元旦跨年）。
            // 读侧的 `available_years()` 有 30 秒缓存，不失效的话这段窗口里新库
            // 被当成不存在：「全部 / 近 370 天」静默少一年，而「今日」卡片仍是真数。
            crate::db::queries::invalidate_years_cache();
        }
        // 全部落库：在途记录作废，并把 stop 超时可能留下的恢复文件收敛掉
        *state.in_flight.lock().unwrap_or_else(|e| e.into_inner()) = AggDeltas::default();
        settle_after_stop_snapshot(state);
        return true;
    }
    // 回填内存，避免数据丢失（下次周期 flush 再试）
    let mut agg = state.agg.lock().unwrap_or_else(|e| e.into_inner());
    for part in failed {
        for (dk, n) in part.daily {
            *agg.daily.entry(dk).or_insert(0) += n;
        }
        for ((dk, h), n) in part.hourly {
            *agg.hourly.entry((dk, h)).or_insert(0) += n;
        }
        for (dk, key_map) in part.keys {
            let day_map = agg.keys.entry(dk).or_default();
            for (key, n) in key_map {
                *day_map.entry(key).or_insert(0) += n;
            }
        }
        for (dk, n) in part.active {
            *agg.active.entry(dk).or_insert(0) += n;
        }
        for ((dk, app), n) in part.apps {
            *agg.apps.entry((dk, app)).or_insert(0) += n;
        }
        for ((dk, dev), n) in part.devices {
            *agg.devices.entry((dk, dev)).or_insert(0) += n;
        }
        for ((dk, dev, key), n) in part.device_keys {
            *agg.device_keys.entry((dk, dev, key)).or_insert(0) += n;
        }
    }
    drop(agg);
    // 成功年份已经落库，失败部分已回填；此后的快照只能并入 agg，不能把旧在途副本再算一次。
    state.in_flight_settled.store(true, Ordering::Release);
    *state.in_flight.lock().unwrap_or_else(|e| e.into_inner()) = AggDeltas::default();
    settle_after_stop_snapshot(state);
    false
}

/// 启动时把库里已登记的设备名/类型灌进内存会话态。
///
/// `device_meta` 原本只在设备产生首个输入事件时才建立，因此有两个空窗：
///  1. 恢复文件回放 —— `AggDeltasFile` 压根没有这个字段，回放后必然为空；
///  2. 程序刚启动到用户第一次动键鼠之间。
///
/// 空窗内若发生落库，补登只能拿 device_key 占位，界面会露出机器串。
///
/// 名字早就躺在 `devices` 表里，这里读回来当基线即可：
/// 采集线程随后解析出的真名仍会经 `record_device` 覆盖它（注册表是权威来源，
/// 设备换了型号或被改名时能自愈），所以预热只影响「还没等到事件」的那段时间。
///
/// 只读**当前年库**：写入侧面对的是正在输入的设备，它们的登记每次 flush 都会
/// UPSERT 到对应年库，当年库覆盖全部活跃设备，读历史年库没有额外收益。
fn preload_device_meta(agg: &mut AggDeltas) {
    let path = paths::current_year_db_path();
    // 「在不在」问成三态（`queries::year_db_presence` 那把尺子）：确认没有 = 今年还没建库，
    // 正常首启，不必出声。但 `Path::exists()` 只答得了三件事里的两件 —— 真没有／读得动／
    // **这一次 stat 自己失败了**，第三种被它读成"没有库"⇒ 那次启动所有还没产生输入事件的
    // 设备全退成占位名，而日志一个字没有。下面三处早退各自都要说出原因（`warn_preload_skipped`），
    // 漏的正是这第一问。
    match queries::year_db_presence(&path) {
        Ok(true) => {}
        Ok(false) => return,
        Err(e) => {
            warn_preload_skipped(&path, &format!("说不出这个库在不在: {e}"));
            return;
        }
    }
    // 不能用 `table_exists_readonly`：它把"打不开"折成"没有这张表"，而这两件事里
    // 只有后者是正常的。打不开的那次启动里，所有还没产生输入事件的设备都会退成
    // 占位名，而日志一个字都不留（旧形态；见 `meta_less_round_keeps_an_existing_registration`）。
    let conn = match connection::open_ro(&path) {
        Ok(c) => c,
        Err(e) => {
            warn_preload_skipped(&path, &format!("库打不开: {e}"));
            return;
        }
    };
    match connection::table_presence(&conn, "devices") {
        connection::Presence::Yes => {}
        connection::Presence::No => {
            tracing::debug!(
                "设备登记预热跳过：{} 还没有 devices 表，没有名字可载入",
                path.display()
            );
            return;
        }
        connection::Presence::Unreadable(why) => {
            warn_preload_skipped(&path, &why);
            return;
        }
    }
    let mut stmt = match conn.prepare("SELECT device_key, name, kind FROM devices") {
        Ok(s) => s,
        Err(e) => {
            warn_preload_skipped(&path, &format!("语句准备不了: {e}"));
            return;
        }
    };
    let rows = match stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    }) {
        Ok(rows) => rows,
        Err(e) => {
            warn_preload_skipped(&path, &format!("查询走不起来: {e}"));
            return;
        }
    };
    let mut loaded = 0usize;
    let mut dropped = 0usize;
    let mut first_err: Option<String> = None;
    for row in rows {
        let (key, name, kind) = match row {
            Ok(v) => v,
            Err(e) => {
                dropped += 1;
                if first_err.is_none() {
                    first_err = Some(e.to_string());
                }
                continue;
            }
        };
        // 占位登记不算名字：空名、或之前被补登成了 device_key 本身（写入/迁移/
        // 归档三条路径都会这么写）。把它们读回来等于把脏名字固化成「真名」。
        if name.trim().is_empty() || name == key {
            continue;
        }
        agg.device_meta
            .entry(key)
            .or_insert(DeviceMeta { name, kind });
        loaded += 1;
    }
    if dropped > 0 {
        tracing::warn!(
            "设备登记预热：{dropped} 行读不出来，已跳过（第一条原因：{}）—— \
             这些设备会先显示占位名，直到它们产生第一次输入事件",
            first_err.as_deref().unwrap_or("(没带上原因)")
        );
    }
    if loaded > 0 {
        tracing::debug!("设备登记预热：已从 devices 表载入 {loaded} 项");
    }
}

/// 预热没做成时的那一句：必须点名哪个库、为什么，以及用户会看到什么。
fn warn_preload_skipped(path: &std::path::Path, why: &str) {
    tracing::warn!(
        "设备登记预热跳过：{}（{why}）—— 在设备产生第一次输入事件之前，界面会先显示占位名",
        path.display()
    );
}

/// 把批次里的设备键统一归一到硬件身份段（B14-2）。
///
/// 只在启动回放时调用：升级前崩溃留下的恢复批次里可能还挂着旧版完整实例
/// 路径键，不归一的话 meta/补登按 A 键查、统计行按 B 键落，设备名会退化成
/// 回退命名、同一硬件的新旧计数也会分家。身份键原样返回 —— 没有旧键时
/// 每个映射只多做一次字符串判断。
fn normalize_device_keys(pending: &AggDeltas) -> AggDeltas {
    let stale = |k: &str| crate::device_alias::hardware_identity_key(k) != k;
    let needs = pending.device_meta.keys().any(|k| stale(k))
        || pending.devices.keys().any(|(_, d)| stale(d))
        || pending.device_keys.keys().any(|(_, d, _)| stale(d));
    if !needs {
        return pending.clone();
    }
    tracing::info!("恢复批次含旧版完整路径设备键，归一到硬件身份段");
    let ident = |k: &String| crate::device_alias::hardware_identity_key(k);
    let mut out = AggDeltas {
        daily: pending.daily.clone(),
        hourly: pending.hourly.clone(),
        keys: pending.keys.clone(),
        active: pending.active.clone(),
        apps: pending.apps.clone(),
        devices: HashMap::new(),
        device_keys: HashMap::new(),
        device_meta: pending
            .device_meta
            .iter()
            .map(|(k, v)| (ident(k), v.clone()))
            .collect(),
        // 会话态原样带过去（归一只动设备键）
        last_ts: pending.last_ts,
        current_app: pending.current_app.clone(),
    };
    for ((dk, dev), n) in &pending.devices {
        *out.devices.entry((*dk, ident(dev))).or_insert(0) += *n;
    }
    for ((dk, dev, key), n) in &pending.device_keys {
        *out.device_keys
            .entry((*dk, ident(dev), key.clone()))
            .or_insert(0) += *n;
    }
    out
}

/// 取设备在本库的整数 id：登记行不存在时补登一行（名称走回退命名、kind 记 unknown）。
/// 统计表字典化后只存 id，漏登记会让查询侧 JOIN 静默丢行、凭空少掉设备数据，
/// 所以这里宁可补一条占位登记，也不放弃计数。
fn device_id_in_db(
    conn: &Connection,
    upsert: &mut rusqlite::Statement<'_>,
    dev: &str,
    meta: Option<&DeviceMeta>,
) -> rusqlite::Result<i64> {
    // 没有登记信息时不能把裸设备路径写进 devices.name：查询侧只把「空名字」和
    // 「name == device_key」当作缺登记（`merge_device_rows`），其余原样展示，
    // 于是会把 `\\?\HID#VID_046D&PID_C52B&MI_00#8&...` 直接顶到设备排行上。
    // 正常路径还有 `preload_device_meta`（启动时读登记表）+ 设备首个事件的双重保障，
    // 走到这里的多半是恢复回放后仍未取到真名的时段。
    // B14-2：落库前先把键归一到身份段 —— 升级前崩溃留下的恢复文件里可能还是旧版
    // 完整实例路径（身份键经身份函数原样返回，正常路径无副作用）。
    let dev = crate::device_alias::hardware_identity_key(dev);
    if meta.is_none() {
        // 这一轮拿不到登记信息，而库里**已经有**这一行：只取 id，不动 name/kind。
        // UPSERT 是 `name = excluded.name` 的无条件覆盖，照写就会把上一轮存下的真名
        // 换成回退名、kind 换成 unknown —— 而 `preload_device_meta` 打不开当年库时
        // 是整条链路静默早退（表不存在 / open_ro 失败 / prepare 失败都直接 return），
        // 一次瞬时占用就能让全部设备的名字当场退化，日志一个字没有。
        // 占位登记只在行还不存在时才补（统计表只存 id，漏登记会让查询侧 JOIN 丢行）。
        use rusqlite::OptionalExtension;
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM devices WHERE device_key = ?1",
                [&dev],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            return Ok(id);
        }
    }
    let fallback_name;
    let (name, kind) = match meta {
        Some(m) => (m.name.as_str(), m.kind.as_str()),
        None => {
            fallback_name = queries::fallback_device_name(&dev);
            (fallback_name.as_str(), "unknown")
        }
    };
    upsert.query_row(rusqlite::params![dev, name, kind], |r| r.get(0))
}

/// 单个年份库的落库：单事务 UPSERT + 最多 3 次重试。失败时返回错误（调用方回填）。
fn flush_partition(
    conn: &mut Option<Connection>,
    conn_year: &mut i32,
    year: i32,
    pending: &AggDeltas,
) -> anyhow::Result<()> {
    let max_retries = 3;
    let mut last_err: Option<anyhow::Error> = None;

    for attempt in 0..max_retries {
        let conn_fail = ensure_connection(conn, conn_year, year).err();

        let result = (|| -> anyhow::Result<()> {
            // 拿不到连接时把原因一起报出去：`flush_pending` 只记这一条最终错误，
            // "无可用连接"后面不接东西就等于把 open/建表 的失败又吞回黑箱。
            let c = conn.as_mut().ok_or_else(|| match &conn_fail {
                Some(why) => anyhow::anyhow!("无可用连接: {why}"),
                None => anyhow::anyhow!("无可用连接"),
            })?;
            c.execute("BEGIN IMMEDIATE;", [])?;
            let apply = || -> anyhow::Result<()> {
                // 设备字典：先落登记并取回本库的整数 id（统计表只存 id）。
                // id 是库内自增、各年度库互不相干，所以每次落库都要按 device_key 取一次。
                let mut dev_ids: HashMap<&str, i64> = HashMap::new();
                {
                    let mut upsert = c.prepare(
                        "INSERT INTO devices (device_key, name, kind) VALUES (?1, ?2, ?3)
                         ON CONFLICT(device_key) DO UPDATE SET name = excluded.name, kind = excluded.kind
                         RETURNING id",
                    )?;
                    for dev in pending.device_meta.keys() {
                        let meta = pending.device_meta.get(dev);
                        let id = device_id_in_db(&*c, &mut upsert, dev, meta)?;
                        dev_ids.insert(dev.as_str(), id);
                    }
                    // 统计行出现、登记缺失的设备（历史库/恢复文件）兜底补登，
                    // 否则写入侧拿不到 id、查询侧 JOIN 也会丢行。
                    for dev in pending
                        .devices
                        .keys()
                        .map(|(_, d)| d)
                        .chain(pending.device_keys.keys().map(|(_, d, _)| d))
                    {
                        if dev_ids.contains_key(dev.as_str()) {
                            continue;
                        }
                        let id =
                            device_id_in_db(&*c, &mut upsert, dev, pending.device_meta.get(dev))?;
                        dev_ids.insert(dev.as_str(), id);
                    }
                }
                let id_of = |dev: &String| -> anyhow::Result<i64> {
                    dev_ids
                        .get(dev.as_str())
                        .copied()
                        .ok_or_else(|| anyhow::anyhow!("设备 id 解析失败: {dev}"))
                };
                {
                    // 活跃时长已并入 daily_counts.seconds：一次 UPSERT 同时累加两列。
                    // 两个 map 的天集合未必一致（活跃统计上线晚于按键统计，
                    // 早期日期只有按键数没有时长），缺失的一侧写 0，
                    // `+ excluded.x` 的语义下不会影响另一侧。
                    let mut stmt = c.prepare(
                        "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, ?2, ?3)
                         ON CONFLICT(date_key) DO UPDATE SET
                            count = count + excluded.count,
                            seconds = seconds + excluded.seconds",
                    )?;
                    let days: BTreeSet<i64> = pending
                        .daily
                        .keys()
                        .chain(pending.active.keys())
                        .copied()
                        .collect();
                    for dk in days {
                        let cnt = pending.daily.get(&dk).copied().unwrap_or(0);
                        let sec = pending.active.get(&dk).copied().unwrap_or(0);
                        stmt.execute(rusqlite::params![dk, cnt, sec])?;
                    }
                }
                {
                    let mut stmt = c.prepare(
                        "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, ?2, ?3)
                         ON CONFLICT(date_key, hour) DO UPDATE SET count = count + excluded.count",
                    )?;
                    for ((dk, h), n) in &pending.hourly {
                        stmt.execute(rusqlite::params![dk, h, n])?;
                    }
                }
                {
                    let mut stmt = c.prepare(
                        "INSERT INTO key_counts (date_key, key_name, count) VALUES (?1, ?2, ?3)
                         ON CONFLICT(date_key, key_name) DO UPDATE SET count = count + excluded.count",
                    )?;
                    for (dk, key_map) in &pending.keys {
                        for (key, n) in key_map {
                            stmt.execute(rusqlite::params![dk, key, n])?;
                        }
                    }
                }
                {
                    let mut stmt = c.prepare(
                        "INSERT INTO app_usage (date_key, app_name, seconds) VALUES (?1, ?2, ?3)
                         ON CONFLICT(date_key, app_name) DO UPDATE SET seconds = seconds + excluded.seconds",
                    )?;
                    for ((dk, app), n) in &pending.apps {
                        stmt.execute(rusqlite::params![dk, app, n])?;
                    }
                }
                {
                    let mut stmt = c.prepare(
                        "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, ?3)
                         ON CONFLICT(date_key, device_id) DO UPDATE SET count = count + excluded.count",
                    )?;
                    for ((dk, dev), n) in &pending.devices {
                        stmt.execute(rusqlite::params![dk, id_of(dev)?, n])?;
                    }
                }
                {
                    let mut stmt = c.prepare(
                        "INSERT INTO device_key_counts (date_key, device_id, key_name, count) VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(date_key, device_id, key_name) DO UPDATE SET count = count + excluded.count",
                    )?;
                    for ((dk, dev, key), n) in &pending.device_keys {
                        stmt.execute(rusqlite::params![dk, id_of(dev)?, key, n])?;
                    }
                }
                Ok(())
            };
            match apply() {
                Ok(()) => {
                    c.execute("COMMIT;", [])?;
                    Ok(())
                }
                Err(e) => {
                    let _ = c.execute("ROLLBACK;", []);
                    Err(e)
                }
            }
        })();

        match result {
            Ok(()) => {
                tracing::debug!(
                    "聚合落库成功（{year} 年）: daily={} hourly={} keys={}",
                    pending.daily.len(),
                    pending.hourly.len(),
                    pending.keys.len()
                );
                return Ok(());
            }
            Err(e) => {
                last_err = Some(e);
                // 连接可能损坏，重置以强制重建
                *conn = None;
                if attempt < max_retries - 1 {
                    tracing::warn!(
                        "聚合落库失败（{year} 年，第{}次）, 重试: {}",
                        attempt + 1,
                        last_err.as_ref().unwrap()
                    );
                    thread::sleep(Duration::from_millis(500 * (attempt as u64 + 1)));
                }
            }
        }
    }

    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("未知错误")))
}

#[cfg(test)]
mod tests;
