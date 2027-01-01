//! 番茄工作法模块。
//!
//! 镜像 Python 版 `pomodoro.py`：
//! - 工作/休息定时器（后台线程计时）
//! - 每个番茄钟自动记录按键数据（与统计联动）
//! - 历史记录持久化到 `data/focusflow_pomodoro.db`
//! - 暂停/继续/停止/跳过

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Local;

use crate::paths;

pub const STATE_IDLE: &str = "idle";
pub const STATE_WORK: &str = "work";
pub const STATE_BREAK: &str = "break";

/// 番茄钟数据库路径。
pub fn db_path() -> std::path::PathBuf {
    paths::data_dir().join("focusflow_pomodoro.db")
}

/// 打开番茄钟库：同一线程内复用（方案 3.9.1 的 A 档，理由同 `accounting::open`）。
fn open_local() -> rusqlite::Result<crate::db::connection::AuxConn> {
    crate::db::connection::aux_conn(&db_path(), |conn| {
        conn.pragma_update(None, "journal_mode", "WAL").ok();
        conn.pragma_update(None, "synchronous", "NORMAL").ok();
        conn.busy_timeout(std::time::Duration::from_secs(15)).ok();
    })
}

/// 初始化番茄钟数据库。
pub fn init_db() -> anyhow::Result<()> {
    std::fs::create_dir_all(paths::data_dir()).ok();
    let conn = open_local()?;
    conn.pragma_update(None, "journal_mode", "WAL").ok();
    conn.pragma_update(None, "synchronous", "NORMAL").ok();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS pomodoro_sessions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            type TEXT NOT NULL,
            start_time TEXT NOT NULL,
            end_time TEXT NOT NULL,
            planned_seconds INTEGER NOT NULL,
            actual_seconds INTEGER NOT NULL,
            key_count INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_pomo_type ON pomodoro_sessions(type);
        CREATE INDEX IF NOT EXISTS idx_pomo_created ON pomodoro_sessions(created_at);",
    )?;
    Ok(())
}

/// 会话记录。
#[derive(Debug, Clone)]
pub struct Session {
    pub id: i64,
    pub rtype: String,
    pub start_time: String,
    pub end_time: String,
    pub planned_seconds: i64,
    pub actual_seconds: i64,
    pub key_count: i64,
    pub created_at: String,
}

/// 一次「停止（记为完成）」的结局。面板要照它说话，不能替用户猜。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stopped {
    /// 没在计时，或这一段一秒都没计到：什么都没落库
    Nothing,
    /// 落库成功（阶段类型与实际秒数）
    Recorded { rtype: String, seconds: i64 },
    /// 有这一段但写库没成（库被占用 / 打不开）：没落库，也不算完成
    SaveFailed { rtype: String, seconds: i64 },
    /// 当前没有可落库的段，但这次停止顺手重试了此前写库失败的会话：
    /// `saved` 段补存进库（其中 `saved_work` 段算今日完成），`failed` 段仍没写进库。
    Retried {
        saved: usize,
        saved_work: usize,
        saved_seconds: i64,
        failed: usize,
    },
}

/// 保存一条会话记录。
pub fn save_session(s: &Session) -> anyhow::Result<()> {
    let conn = open_local()?;
    conn.execute(
        "INSERT INTO pomodoro_sessions
         (type, start_time, end_time, planned_seconds, actual_seconds, key_count, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            s.rtype,
            s.start_time,
            s.end_time,
            s.planned_seconds,
            s.actual_seconds,
            s.key_count,
            s.created_at
        ],
    )?;
    Ok(())
}

/// 读会话时那一条列表里必须**按名字**问的列，顺序就是 `row.get(0..7)` 的顺序。
///
/// 原来两条查询都写 `SELECT *` 再按下标取：列的先后由**建表时的顺序**决定，
/// 而这个库可能是 Python 时代留下的那张（列名与顺序我们无法保证）。少一列或多一列时
/// 下标会整体错位 —— 最省事的观察是"把 key_count 放到最后一列"，于是 planned 与 actual
/// 被读成别的数字，面板上的时长/键数安静地变成别的字段；那一列类型对不上时更干脆：
/// 每一行都转换失败，`flatten()` 把它们全丢掉 ⇒ "今天没做过番茄"。
const SESSION_COLS: &str =
    "id, type, start_time, end_time, planned_seconds, actual_seconds, key_count, created_at";

/// 把一批行读成会话；单行读不出来时丢掉**那一行**并数下来，不牵连别的行。
///
/// 交回 `(sessions, 被丢掉几行, 第一个失败原因)`：调用方负责把后两样说出来 ——
/// 原先这里是一条 `rows.flatten().collect()`，一行读不动就少一行，而今日汇总与列表
/// 都看不出差别。
fn collect_sessions<R>(rows: R) -> (Vec<Session>, usize, Option<String>)
where
    R: Iterator<Item = rusqlite::Result<Session>>,
{
    let mut sessions = Vec::new();
    let mut dropped = 0usize;
    let mut first_err: Option<String> = None;
    for row in rows {
        match row {
            Ok(s) => sessions.push(s),
            Err(e) => {
                dropped += 1;
                if first_err.is_none() {
                    first_err = Some(e.to_string());
                }
            }
        }
    }
    (sessions, dropped, first_err)
}

/// 按日期查询会话，**另交回"这一问到底哪儿没答上来"**（空串 = 答上了）。
///
/// 与 `accounting::subcategories_readout` 同一个口径。从前这里失败一律回 `Vec::new()`，
/// 于是面板拿它念「今日完成 0 个」和一张空的「历史记录（最近 20 条）」——库被别的进程握着、
/// 表读不出来、某几行读不动，这三件事在屏上都长成"你今天没做过番茄"，而用户会照这个读数
/// 决定要不要重来一段。`collect_sessions` 早就把"丢掉几行 + 第一个原因"交回上层了
/// （注释写着"调用方负责把后两样说出来"），只差最后那一步：它过去只进日志，
/// 而日志默认不开（`[gui] trace_log`）。
pub fn get_sessions_by_date(date_str: &str, limit: i64) -> (Vec<Session>, String) {
    let conn = match open_local() {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("番茄钟查询（{date_str}）失败：库打不开: {e}");
            return (
                Vec::new(),
                format!("番茄钟库打不开（{e}）：这一天做过几个没读到"),
            );
        }
    };
    let mut stmt = match conn.prepare(&format!(
        "SELECT {SESSION_COLS} FROM pomodoro_sessions WHERE start_time >= ?1 AND start_time < ?2 ORDER BY id DESC LIMIT ?3",
    )) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("番茄钟查询（{date_str}）失败：语句准备不了: {e}");
            return (Vec::new(), format!("番茄钟的历史表读不出来（{e}）"));
        }
    };
    // 上界取「次日 00:00:00」的开区间。原先写成 `start_time < '<date> 23:59:59'`，
    // 把一天最后那一秒（23:59:59 整）开始的会话整个排除在外。
    let end_bound = chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.checked_add_days(chrono::Days::new(1)))
        .map(|d| format!("{} 00:00:00", d.format("%Y-%m-%d")))
        .unwrap_or_else(|| format!("{date_str} 23:59:59"));
    let result = stmt.query_map(
        rusqlite::params![format!("{date_str} 00:00:00"), end_bound, limit],
        row_to_session,
    );
    match result {
        Ok(rows) => {
            let (sessions, dropped, why) = collect_sessions(rows);
            report_dropped(date_str, dropped, why.as_deref());
            let gap = dropped_reason(dropped, why.as_deref()).unwrap_or_default();
            (sessions, gap)
        }
        Err(e) => {
            tracing::error!("番茄钟查询（{date_str}）失败：这一天的行一条都没读出来: {e}");
            (Vec::new(), format!("这一天的记录一条都没读出来（{e}）"))
        }
    }
}

/// "有 N 行读不出来"那句要点明的原因（`None` = 一行没丢）。
///
/// 与 `report_dropped` 同一串文字，区别只是这一个交回调用方去说、那个进日志：
/// 少几行不是"那一天就这么些"，而是"有几行我们没读动"。
fn dropped_reason(dropped: usize, first_err: Option<&str>) -> Option<String> {
    (dropped > 0).then(|| {
        format!(
            "有 {dropped} 行读不出来（第一个原因：{}），它们没算进来",
            first_err.unwrap_or("没带上原因")
        )
    })
}

/// 把一行（按下标，顺序即 [`SESSION_COLS`]）读成会话。
///
/// 这个表没有非负 CHECK 约束，手改、坏导入或旧备份可能留下负的 `actual_seconds` /
/// `key_count`：读出来直接显示就是「-5s / -7 键鼠」，进今日汇总还会把同一天的有效
/// 番茄抵小。与各聚合读数同一口径：读的时候逐行钳到 0，负数行只当 0 看。
fn row_to_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    let actual_seconds: i64 = r.get(5)?;
    let key_count: i64 = r.get(6)?;
    Ok(Session {
        id: r.get(0)?,
        rtype: r.get(1)?,
        start_time: r.get(2)?,
        end_time: r.get(3)?,
        planned_seconds: r.get(4)?,
        actual_seconds: actual_seconds.max(0),
        key_count: key_count.max(0),
        created_at: r.get(7)?,
    })
}

/// 有几行没读出来时要点名说：不说就等于"那一天少几行"是正常结果。
fn report_dropped(date_str: &str, dropped: usize, first_err: Option<&str>) {
    if dropped > 0 {
        tracing::warn!(
            "番茄钟查询（{date_str}）有 {dropped} 行读不出来（第一个原因：{}），\
             它们不会出现在今日汇总与列表里",
            first_err.unwrap_or("(没带上原因)")
        );
    }
}

/// 查询最近会话，另交回"这一问没答上来的原因"（空串 = 答上了）。理由同 `get_sessions_by_date`。
pub fn get_recent_sessions(limit: i64) -> (Vec<Session>, String) {
    let conn = match open_local() {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("番茄钟最近会话查询失败：库打不开: {e}");
            return (
                Vec::new(),
                format!("番茄钟库打不开（{e}）：历史记录这一轮没读到"),
            );
        }
    };
    let mut stmt = match conn.prepare(&format!(
        "SELECT {SESSION_COLS} FROM pomodoro_sessions ORDER BY id DESC LIMIT ?1",
    )) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("番茄钟最近会话查询失败：语句准备不了: {e}");
            return (Vec::new(), format!("番茄钟的历史表读不出来（{e}）"));
        }
    };
    let result = stmt.query_map([limit], row_to_session);
    match result {
        Ok(rows) => {
            let (sessions, dropped, why) = collect_sessions(rows);
            report_dropped("最近", dropped, why.as_deref());
            let gap = dropped_reason(dropped, why.as_deref()).unwrap_or_default();
            (sessions, gap)
        }
        Err(e) => {
            tracing::error!("番茄钟最近会话查询失败：一条都没读出来: {e}");
            (Vec::new(), format!("历史记录一条都没读出来（{e}）"))
        }
    }
}

/// 今日番茄钟汇总（**按开始时间归日**：23:50 开始、00:15 结束的番茄整段算昨天，
/// 与按键活跃量按零点切分不是一套边界；面板标签已写明「按开始日」）。
/// 第四个返回值是"这一轮到底哪儿没答上来"（空串 = 答上了）。
///
/// 前三个数在库读不动时全是 0，而面板把它们念成「今日完成 0 个 / 今日键鼠 0」——
/// 与真的一天没做过长得一样。原因从今天起有地方交出去：`host.rs` 的 `pomodoro_summary`
/// 把它作为第四个返回值给 Lua，面板照 `accounting_plugin` 那句「这次没读全」的写法念出来。
pub fn today_summary() -> (i64, i64, i64, String) {
    let today = Local::now().format("%Y-%m-%d").to_string();
    // 汇总要的是当天**全部**会话的合计，不是列表页那一屏：`get_sessions_by_date` 的
    // `limit` 原本按「最近 1000 条」传，结果一天超过 1000 段（工作+休息都算行）后，较早的
    // 当天记录被 `LIMIT` 截掉，完成数/键鼠/时长静默偏小，而第四个返回值只报「行读不出来」。
    // 走同一条读路、只是不设上限（SQLite 的 LIMIT 收 64 位整数），行坏掉与读不动的缺读
    // 原因照旧原样带回来。
    let (sessions, gap) = get_sessions_by_date(&today, i64::MAX);
    let work: Vec<&Session> = sessions.iter().filter(|s| s.rtype == "work").collect();
    // 完成数只认实际时长 > 0 的工作段：零秒行按 `take_current` 的设计「不入库也不计数」，
    // 但旧版或坏导入留下的零秒行仍可能在库里，直接按行数数就会把它算成一个完成的番茄。
    // 两个合计逐行钳零并饱和相加：负行不许抵小同一天的有效读数，极大值也不许溢出。
    let count = work.iter().filter(|s| s.actual_seconds > 0).count() as i64;
    let total_keys = work
        .iter()
        .fold(0i64, |acc, s| acc.saturating_add(s.key_count.max(0)));
    let total_secs = work
        .iter()
        .fold(0i64, |acc, s| acc.saturating_add(s.actual_seconds.max(0)));
    (count, total_keys, total_secs, gap)
}

/// 番茄钟定时器（后台线程驱动）。
pub struct PomodoroTimer {
    /// 内部状态（Mutex 保护）
    state: Arc<Mutex<TimerState>>,
    /// 停止事件
    stop: Arc<AtomicBool>,
    /// 计时线程是否在跑。spawn 失败时保持 false —— 没有这条线程，倒计时永远不会动，
    /// 所以 `start_work`/`start_break` 必须拒绝，而不是让界面显示"计时中"、数字却冻住。
    tick_alive: Arc<AtomicBool>,
    /// 串行化 spawn，防两个并发调用各起一条计时线程。
    spawn_lock: Mutex<()>,
}

/// 计时线程退出时清存活标志（正常退出或 panic 都要清），下次取用时才会重试 spawn。
struct TickAliveGuard(Arc<AtomicBool>);

impl Drop for TickAliveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

struct TimerState {
    state: String,
    paused: bool,
    remaining: i64,
    planned: i64,
    elapsed: i64,
    key_count: i64,
    work_minutes: i64,
    break_minutes: i64,
    auto_break: bool,
    work_finished: i64,
    /// 当前阶段开始时间（保存记录用）
    start_time: String,
    /// 本段真正开始/继续的墙钟时刻（空闲或暂停时为 None）。
    /// 计时线程用它扣掉开始前的空闲、暂停或停止空白段。
    running_since: Option<chrono::DateTime<Local>>,
    /// 最近一次落库失败的原因（`None` = 没有未说的失败）。
    ///
    /// 阶段是计时线程**自动**走完的：那一刻没人点按钮，写库失败原先只留一句默认不落盘的
    /// `tracing::error!`，面板上的「今日完成」与历史表就安静地少一段。存下来交给面板说。
    save_error: Option<String>,
    /// 落库失败、等待下次重试的完整会话。
    pending_sessions: Vec<Session>,
}

impl Default for TimerState {
    fn default() -> Self {
        Self {
            state: STATE_IDLE.to_string(),
            paused: false,
            remaining: 0,
            planned: 0,
            elapsed: 0,
            key_count: 0,
            work_minutes: 25,
            break_minutes: 5,
            auto_break: true,
            work_finished: 0,
            start_time: String::new(),
            running_since: None,
            save_error: None,
            pending_sessions: Vec::new(),
        }
    }
}

impl PomodoroTimer {
    pub fn new() -> Arc<Self> {
        let timer = Arc::new(Self {
            state: Arc::new(Mutex::new(TimerState::default())),
            stop: Arc::new(AtomicBool::new(false)),
            tick_alive: Arc::new(AtomicBool::new(false)),
            spawn_lock: Mutex::new(()),
        });
        if let Err(e) = timer.ensure_tick_thread() {
            // 不把实例作废：每次取用（`pomodoro_timer`）和每次点开始都会重试 spawn。
            // 但开始阶段必须能失败，不能再出现"界面说已经开始、倒计时却冻住"。
            tracing::error!("启动番茄钟线程失败，开始/休息会被拒绝；下次调用会再试: {e}");
        }
        timer
    }

    /// 起后台计时线程（幂等）；失败往上传。
    pub(crate) fn ensure_tick_thread(&self) -> Result<(), String> {
        let _spawn = self.spawn_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.stop.load(Ordering::SeqCst) {
            return Err("番茄钟计时线程已关闭".to_string());
        }
        if self.tick_alive.load(Ordering::SeqCst) {
            return Ok(());
        }
        let stop = Arc::clone(&self.stop);
        let state = Arc::clone(&self.state);
        let alive = Arc::clone(&self.tick_alive);
        // 先置位再 spawn：新线程若立刻 panic，守卫会把标志清回去；spawn 失败则在这里清。
        self.tick_alive.store(true, Ordering::SeqCst);
        let spawned = std::thread::Builder::new()
            .name("pomodoro".into())
            .spawn(move || {
                let _alive = TickAliveGuard(alive);
                tick_loop(state, stop);
            });
        match spawned {
            Ok(_) => Ok(()),
            Err(e) => {
                self.tick_alive.store(false, Ordering::SeqCst);
                Err(format!("启动番茄钟线程失败: {e}"))
            }
        }
    }

    /// 开始工作/休息前的同一道闸：计时线程不在跑就拒绝，绝不把状态改成"计时中"。
    fn require_tick_thread(&self) -> Result<(), String> {
        if self.stop.load(Ordering::SeqCst) {
            return Err("番茄钟计时线程已关闭".to_string());
        }
        if !self.tick_alive.load(Ordering::SeqCst) {
            return Err("番茄钟计时线程没有在运行，倒计时无法开始；请重启程序后再试".to_string());
        }
        Ok(())
    }

    /// 测试用：复现 spawn 失败后的状态（实例在、计时线程不在）。
    #[cfg(test)]
    fn without_tick_thread() -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(TimerState::default())),
            stop: Arc::new(AtomicBool::new(false)),
            tick_alive: Arc::new(AtomicBool::new(false)),
            spawn_lock: Mutex::new(()),
        })
    }

    pub fn get_state_info(&self) -> std::collections::HashMap<String, i64> {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut m = std::collections::HashMap::new();
        m.insert("state".into(), state_code(&s.state));
        m.insert("paused".into(), s.paused as i64);
        m.insert("remaining".into(), s.remaining);
        m.insert("planned".into(), s.planned);
        m.insert("key_count".into(), s.key_count);
        m.insert("work_finished".into(), s.work_finished);
        m.insert("work_minutes".into(), s.work_minutes);
        m.insert("break_minutes".into(), s.break_minutes);
        m.insert("auto_break".into(), s.auto_break as i64);
        m
    }

    /// 最近一次落库失败的原因（空串 = 没有未说的失败）。
    ///
    /// 计时线程自动走完一段时，没人站在按钮前面；`tracing::error!` 默认不落盘，
    /// 面板若不念这句，"这一段没进历史、也没计入今日完成"就无声无息。
    pub fn last_save_error(&self) -> String {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .save_error
            .clone()
            .unwrap_or_default()
    }

    pub fn get_state(&self) -> String {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state
            .clone()
    }

    /// 用 `[pomodoro]` 三键覆盖时长与自动休息。
    ///
    /// 这三个键以前是**摆设**：`config.rs` 把它们写进每个人的 config.ini（镜像 Python 版），
    /// 而计时器只用 `TimerState::default()` 的 25/5/true。表现：他把 `work_minutes` 改成 45，
    /// 倒计时照旧 25:00，自动休息也关不掉。
    ///
    /// 现在这两个数的口径已经不一样了，别说成一回事：
    /// `set_durations` 有调用方了（内置插件面板上的「应用时长」按钮，
    /// `plugins/pomodoro_plugin.lua` 走宿主的 `pomodoro_set_durations`）；
    /// `set_auto_break` 到写下这一行时仍然**零调用方**，宿主也没给它注册对应 API
    /// ⇒ 自动休息只能靠 `[pomodoro] auto_break` 这一条道，面板上换不掉它。
    ///
    /// 只在计时器创建时读一次：改完配置要停用/再启用番茄钟插件（或重启）才生效。
    pub fn apply_config(&self, config: &crate::config::FocusFlowConfig) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.work_minutes = config
            .get_int("pomodoro", "work_minutes", s.work_minutes)
            .clamp(1, 180);
        s.break_minutes = config
            .get_int("pomodoro", "break_minutes", s.break_minutes)
            .clamp(1, 180);
        s.auto_break = config.get_bool("pomodoro", "auto_break", s.auto_break);
    }

    /// 供宿主 API `pomodoro_set_durations` 调用：与 [`PomodoroTimer::apply_config`] 必须是同一套约束。
    ///
    /// 夹取范围与配置那条路一致（1..=180）。以前这里只有 `.max(1)`，
    /// 于是"config.ini 多写一位数不该变成 1666 小时的倒计时"那条理由
    /// 只对配置文件成立，从程序这条路照样能进去：release 不开 overflow-checks，
    /// `work_minutes * 60` 会绕成负的或荒唐的 `planned`，倒计时显示成
    /// "26358279…"或者一秒"完成"且什么都不落库，而 stop 之后每次 start_work 都重演。
    pub fn set_durations(&self, work_minutes: i64, break_minutes: i64) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.work_minutes = work_minutes.clamp(1, 180);
        s.break_minutes = break_minutes.clamp(1, 180);
    }

    pub fn set_auto_break(&self, enabled: bool) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .auto_break = enabled;
    }

    pub fn start_work(&self) -> Result<(), String> {
        self.require_tick_thread()?;
        let (pending, started) = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.state == STATE_WORK {
                (None, false)
            } else {
                let now = Local::now();
                let p = take_current(&mut s);
                s.state = STATE_WORK.to_string();
                s.paused = false;
                s.planned = s.work_minutes * 60;
                s.remaining = s.planned;
                s.elapsed = 0;
                s.key_count = 0;
                s.start_time = now.format("%Y-%m-%d %H:%M:%S").to_string();
                s.running_since = Some(now);
                (p, true)
            }
        };
        if !started {
            return Ok(());
        }
        if let Some(session) = pending {
            persist_session(&self.state, &session);
        } else {
            retry_pending_sessions(&self.state);
        }
        tracing::info!("番茄钟开始工作");
        Ok(())
    }

    pub fn start_break(&self) -> Result<(), String> {
        self.require_tick_thread()?;
        let (pending, started) = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.state == STATE_BREAK {
                (None, false)
            } else {
                let now = Local::now();
                let p = take_current(&mut s);
                s.state = STATE_BREAK.to_string();
                s.paused = false;
                s.planned = s.break_minutes * 60;
                s.remaining = s.planned;
                s.elapsed = 0;
                s.key_count = 0;
                s.start_time = now.format("%Y-%m-%d %H:%M:%S").to_string();
                s.running_since = Some(now);
                (p, true)
            }
        };
        if !started {
            return Ok(());
        }
        if let Some(session) = pending {
            persist_session(&self.state, &session);
        } else {
            retry_pending_sessions(&self.state);
        }
        tracing::info!("番茄钟开始休息");
        Ok(())
    }

    pub fn toggle_pause(&self) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.state == STATE_IDLE {
            return false;
        }
        s.paused = !s.paused;
        s.running_since = if s.paused { None } else { Some(Local::now()) };
        s.paused
    }

    /// 跳过当前阶段：**这段作废**，与 [`PomodoroTimer::stop`] 唯一的差别就是不落库。
    ///
    /// 工作到一半按下来，已过的时间和本阶段键鼠数都不写进会话表，因此既不占
    /// 今日番茄数也不进键鼠统计。刻意保留这个语义（而不是让「跳过」记成一个
    /// 完成）：没做完的一段被数成"做完了 1 个"，比丢掉一段更难事后分辨。
    /// 会打一条日志，免得在日志里也是无声消失。
    pub fn skip(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.state != STATE_IDLE && s.elapsed > 0 {
            tracing::info!(
                "跳过 {} 阶段：已计时 {} 秒、键鼠 {} 次，按作废处理（未落库）",
                s.state,
                s.elapsed,
                s.key_count
            );
        }
        s.state = STATE_IDLE.to_string();
        s.paused = false;
        s.remaining = 0;
        s.elapsed = 0;
        s.key_count = 0;
        s.running_since = None;
    }

    /// 停止当前阶段：已经计到的时间照常落库，但**只有真的落成了才算这一段**。
    ///
    /// 返回的结局是替面板说的那句话：「这一段按完成落库，会算进今日完成」原先是无条件
    /// 讲的，而它在三种情况下不成立 —— 没在计时、这一段一秒都没计到（`take_current`
    /// 直接丢掉）、写库没成。休息那半段还会落库但不计入「今日完成」（`today_summary`
    /// 只数 work 行），所以类型也要一起交出去。
    pub fn stop(&self) -> Stopped {
        let pending = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let p = take_current(&mut s);
            s.state = STATE_IDLE.to_string();
            s.paused = false;
            s.remaining = 0;
            s.elapsed = 0;
            s.key_count = 0;
            s.running_since = None;
            p
        };
        match pending {
            None => {
                let retried = retry_pending_sessions(&self.state);
                if retried.saved > 0 || retried.failed > 0 {
                    tracing::info!(
                        "番茄钟停止时重试了此前落库失败的会话：补存 {} 段，仍失败 {} 段",
                        retried.saved,
                        retried.failed
                    );
                    return Stopped::Retried {
                        saved: retried.saved,
                        saved_work: retried.saved_work,
                        saved_seconds: retried.saved_seconds,
                        failed: retried.failed,
                    };
                }
                tracing::info!("番茄钟已停止（这一段没有可落库的内容）");
                Stopped::Nothing
            }
            Some(session) => {
                let rtype = session.rtype.clone();
                let seconds = session.actual_seconds;
                let saved = persist_session(&self.state, &session);
                tracing::info!("番茄钟已停止");
                if saved {
                    Stopped::Recorded { rtype, seconds }
                } else {
                    Stopped::SaveFailed { rtype, seconds }
                }
            }
        }
    }

    /// 按键回调：仅在工作中计数。
    ///
    /// `count` 是**这一批**的增量 —— 宿主按批投（见 `plugins::manager::plugin_key_event`），
    /// 不逐键投，所以这里加的是增量而不是一。
    pub fn record_key(&self, _key_name: &str, count: i64) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.state == STATE_WORK && !s.paused {
            // `count` 是插件经 Lua 递进来的 i64，可以是 `i64::MAX`；release 配置不做
            // 溢出检查，`+=` 会绕成负数，而这个数会落进 `pomodoro_sessions` 并加进
            // 「今日键鼠」。饱和相加至少不会把计数翻到负轴。
            s.key_count = s.key_count.saturating_add(count.max(1));
        }
    }

    pub fn shutdown(&self) {
        let pending = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let p = take_current(&mut s);
            s.state = STATE_IDLE.to_string();
            s.running_since = None;
            p
        };
        self.stop.store(true, Ordering::SeqCst);
        if let Some(session) = pending {
            persist_session(&self.state, &session);
        } else {
            retry_pending_sessions(&self.state);
        }
    }
}

fn state_code(s: &str) -> i64 {
    match s {
        STATE_WORK => 1,
        STATE_BREAK => 2,
        _ => 0,
    }
}

/// 由当前状态构造待落盘的阶段记录：纯内存、不做 I/O。
/// `None` 表示该状态无需保存（空闲或尚未计时）。
///
/// 不变量：`end_time == start_time + actual_seconds`。休眠/NTP 向前跳时
/// `advance_stage_seconds` 会把超出本段剩余的墙钟整段截掉，若 `end_time` 仍取
/// 真实 “now”，同一行就会写成“时长 1500 秒、却跨了 2 小时”（文件头 789 行那段
/// 注释说的正是这个病，旧实现只在 delta 不超过剩余值时成立）。
fn build_session(s: &TimerState) -> Option<Session> {
    if s.state == STATE_IDLE || s.planned <= 0 {
        return None;
    }
    let now = Local::now();
    let actual = if s.elapsed > 0 {
        s.elapsed
    } else {
        // 刻意不 .max(1)：一秒都还没走过就是 0 秒。垫成 1 会让下面的
        // `actual_seconds >= 1` 判定通过，于是"点了开始立刻点停止"也算完成一个番茄。
        (s.planned - s.remaining).max(0)
    };
    let start_time = if s.start_time.is_empty() {
        now.format("%Y-%m-%d %H:%M:%S").to_string()
    } else {
        s.start_time.clone()
    };
    // end 与 actual 同源；start_time 被历史状态改坏（解析失败）时才退回真实 now。
    let end_time = chrono::NaiveDateTime::parse_from_str(&start_time, "%Y-%m-%d %H:%M:%S")
        .ok()
        .and_then(|start| start.checked_add_signed(chrono::Duration::seconds(actual)))
        .map(|end| end.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| now.format("%Y-%m-%d %H:%M:%S").to_string());
    Some(Session {
        id: 0,
        rtype: s.state.clone(),
        start_time,
        end_time,
        planned_seconds: s.planned,
        actual_seconds: actual,
        key_count: s.key_count,
        created_at: now.format("%Y-%m-%d %H:%M:%S").to_string(),
    })
}

/// 在锁内取出待落盘的那一段并复位计数；**I/O 留给调用方在出锁之后做**。
/// `None` = 无需落库（空闲、还没计时、或计划时长无效）。
///
/// 为什么不在这里写库：`save_session` 走 `open_local()`，那是 `busy_timeout=15s` 的
/// SQLite 写操作。而 `record_key()` 每个按键都要抢同一把 `state` 锁 —— 它的调用方是插件的
/// Lua 桥（`focusflow.pomodoro_record_key`），那条桥今天在生产端还没人派发（见
/// `plugins::manager::plugin_key_event` 的文档），但接上之后落点
/// 多半还是按键链路，所以锁里等库这条红线不动：锁里等库 = 整个界面跟着卡住，Windows 还会
/// 在 LowLevelHooksTimeout 之后干脆不再回调钩子 —— 表现是"统计悄悄不涨了"。计时线程的阶段
/// 完成早就是这么改的（见 `tick_loop`），这四条路径当时漏下了。
fn take_current(s: &mut TimerState) -> Option<Session> {
    let session = build_session(s)?;
    // 零秒会话不入库也不计数：`today_summary` 是按 work 行数算番茄数的，
    // 留下一行 actual_seconds=0 的记录同样会被数成一个番茄。
    if session.actual_seconds <= 0 {
        return None;
    }
    Some(session)
}

/// 出锁后落盘 `take_current` 交出来的那一段，**真的落进库才计一个番茄**，
/// 并把结局交给调用方（面板要照它说话，见 [`PomodoroTimer::stop`]）。
///
/// 原来 `take_current` 在锁内就先 `work_finished += 1`，写库失败只留一句
/// `tracing::error!`：内存里的计数与库里的行数从此永久分叉 —— 卡片上"今日完成 4 个"
/// 而库里只有 3 行，重启后按库行数读数就无声缩水。改成两边同轨：库里有这一行才算数。
/// 一批落库尝试的结果：当前段是否落成 + 整批里补存/仍失败的计数（停止重试要说真话）。
#[derive(Debug, Clone, Copy, Default)]
struct BatchOutcome {
    current_saved: bool,
    saved: usize,
    saved_work: usize,
    saved_seconds: i64,
    failed: usize,
}

fn persist_batch(state: &Mutex<TimerState>, current: Option<&Session>) -> Option<BatchOutcome> {
    let mut batch = {
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut s.pending_sessions)
    };
    if let Some(session) = current {
        batch.push(session.clone());
    }
    if batch.is_empty() {
        return None;
    }
    let current_index = current.map(|_| batch.len() - 1);
    let mut failed_sessions = Vec::new();
    let mut current_saved = false;
    let mut saved = 0usize;
    let mut saved_work = 0usize;
    let mut saved_seconds = 0i64;
    let mut failed = 0usize;
    let mut work_saved = 0i64;
    let mut last_error = None;
    for (index, session) in batch.into_iter().enumerate() {
        match save_session(&session) {
            Ok(()) => {
                if Some(index) == current_index {
                    current_saved = true;
                }
                saved += 1;
                saved_seconds = saved_seconds.saturating_add(session.actual_seconds);
                if session.rtype == STATE_WORK && session.actual_seconds >= 1 {
                    work_saved += 1;
                    saved_work += 1;
                }
            }
            Err(e) => {
                tracing::error!("保存番茄钟记录失败: {e}（保留到下次重试）");
                last_error = Some(e.to_string());
                failed += 1;
                failed_sessions.push(session);
            }
        }
    }
    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
    s.work_finished = s.work_finished.saturating_add(work_saved);
    s.pending_sessions.extend(failed_sessions);
    if s.pending_sessions.is_empty() {
        s.save_error = None;
    } else {
        let fallback = s
            .save_error
            .clone()
            .unwrap_or_else(|| "番茄钟会话仍待重试".to_string());
        s.save_error = Some(last_error.unwrap_or(fallback));
    }
    Some(BatchOutcome {
        current_saved,
        saved,
        saved_work,
        saved_seconds,
        failed,
    })
}

fn persist_session(state: &Mutex<TimerState>, session: &Session) -> bool {
    persist_batch(state, Some(session)).is_some_and(|o| o.current_saved)
}

/// 重试此前落库失败的会话；返回本次尝试的计数（没有待重试时全为 0）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct RetryOutcome {
    saved: usize,
    saved_work: usize,
    saved_seconds: i64,
    failed: usize,
}

fn retry_pending_sessions(state: &Mutex<TimerState>) -> RetryOutcome {
    let had_pending = !state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_sessions
        .is_empty();
    if !had_pending {
        return RetryOutcome::default();
    }
    match persist_batch(state, None) {
        Some(o) => RetryOutcome {
            saved: o.saved,
            saved_work: o.saved_work,
            saved_seconds: o.saved_seconds,
            failed: o.failed,
        },
        None => RetryOutcome::default(),
    }
}

/// 一次 tick 之间过了多少**墙钟秒**。
///
/// 计时原来是每轮 `remaining -= 1`：一台笔记本合上盖睡 30 分钟，循环根本不跑，
/// 醒来后还要从"还剩 20 分钟"继续倒数 20 分钟 —— 休息晚半小时才开始；
/// 而落库那行的 `end_time` 用的是 `Local::now()`，于是同一条记录自相矛盾
/// （"时长 1500 秒"却跨了 45 分钟墙钟），今日活跃时长也少算同一截。
/// 改成按墙钟推进：睡眠期间真实过去的时间一次补齐。
/// 时钟被往回拨时取 0（不能把已经走过的进度吐回去）。
fn tick_delta_seconds(prev: &chrono::DateTime<Local>, now: &chrono::DateTime<Local>) -> i64 {
    now.signed_duration_since(*prev).num_seconds().max(0)
}

/// 按墙钟推进本段计时，返回 `(新的 remaining, 新的 elapsed)`。
///
/// 负方向由 `tick_delta_seconds` 夹过（回拨不把进度吐回去），这里夹**正方向**：
/// 墙钟也会凭空向前跳（NTP 校正、手工改时间、休眠后 RTC 与系统时钟对齐）。
/// 不夹回本段的剩余值，一次 +1 小时的跳变就把 25 分钟的番茄记成 4800 秒 ——
/// `build_session` 无条件取 `elapsed`，于是 `work_finished` 加一、今日专注时长
/// 跟着虚高，而这一行已经落库，事后没法修正。合盖睡过整段的补齐语义保持不变：
/// 最多推进到本段结束，多出来的那截丢掉。
fn advance_stage_seconds(remaining: i64, elapsed: i64, delta: i64) -> (i64, i64) {
    let step = delta.clamp(0, remaining.max(0));
    (remaining - step, elapsed + step)
}

/// 推进一轮计时：锁内只做纯内存的计时与状态推进，返回**出锁后**要落盘的那一段。
///
/// `delta` 与 `now_wall` 由调用方传进来而不是在这里读时钟：想钉"墙钟跳变""锁中毒后
/// 还在不在走"这类场景，靠线程里真 sleep 是钉不出来的。
///
/// 一轮最多跨过**一个**阶段：`delta` 超出本段剩余值的部分整段丢弃（见
/// [`advance_stage_seconds`]）。合盖睡两小时醒来只补一次切换，中间那几段既不计完成
/// 也不落记录 —— 这是刻意保留的：继续往下跨就会把睡着的时间逐段结算成番茄与专注时长。
fn tick_once(
    state: &Mutex<TimerState>,
    delta: i64,
    now_wall: chrono::DateTime<Local>,
) -> Option<Session> {
    // 取锁一律 `unwrap_or_else(into_inner)`。这里原先是全文件唯一的例外
    // （`match state.lock() { Err(_) => continue }`）：std 的中毒是**永久**的，
    // 一旦有人在持锁时 panic，计时线程就从此每轮 continue —— 倒计时卡住、永不落库、
    // 零日志，而其余取锁处照常工作，界面上只剩"番茄钟不动了"这一个现象。
    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
    if s.state == STATE_IDLE || s.paused {
        return None;
    }
    let (remaining, elapsed) = advance_stage_seconds(s.remaining, s.elapsed, delta);
    s.remaining = remaining;
    s.elapsed = elapsed;
    if s.remaining > 0 {
        return None;
    }
    // 阶段完成。番茄计数不在这里加：落库成功才加（见 `persist_session`）。
    let session = build_session(&s);
    if s.state == STATE_WORK && s.auto_break {
        s.state = STATE_BREAK.to_string();
        s.planned = s.break_minutes * 60;
        s.remaining = s.planned;
        s.elapsed = 0;
        s.key_count = 0;
        s.start_time = now_wall.format("%Y-%m-%d %H:%M:%S").to_string();
    } else {
        s.state = STATE_IDLE.to_string();
        s.paused = false;
        s.remaining = 0;
        s.elapsed = 0;
        s.key_count = 0;
        s.running_since = None;
    }
    session
}

/// 下一轮用来算 `delta` 的锚点。
///
/// 计时中只把**已计入的整秒**加到锚点上，余下的零头留到下一轮：`sleep(1000ms)` 在
/// Windows 上通常多睡几毫秒，若每轮都把锚点拽到 `now`，这点零头就被永久丢掉 ——
/// 25 分钟的番茄会走成 25 分十几秒，而落库的 `actual_seconds` 又按整秒写着 1500。
/// 空闲/暂停的轮次反过来必须跟到当下：否则 resume 后第一轮会把暂停期间整个补计进去。
///
/// 墙钟被往回拨时锚点不能留在未来：`delta` 夹成 0 只保证"不把进度吐回去"，
/// 但锚点若停在回拨前的时刻，之后每一轮都是 `now < last_tick` ⇒ 永远 0 秒，
/// 倒计时要冻到墙钟重新追回那个时刻才恢复（NTP 校时/手工改表/休眠后 RTC 对齐）。
/// 这时直接从当下的墙钟重新起算，负的那一段不补也不退。
fn next_tick_anchor(
    last_tick: chrono::DateTime<Local>,
    now_wall: chrono::DateTime<Local>,
    delta: i64,
    running: bool,
) -> chrono::DateTime<Local> {
    if running {
        if now_wall < last_tick {
            return now_wall;
        }
        last_tick + chrono::Duration::seconds(delta.max(0))
    } else {
        now_wall
    }
}

/// 一轮计时线程的推进结果：`(这拍计入的整秒, 下一拍的锚点)`。
///
/// `running_since` 是本段真正开始/继续的时刻（空闲或暂停时为 `None`）。
/// `last_tick` 是上一拍留下的锚点（运行中保留未满一秒的零头）。
fn tick_step(
    last_tick: chrono::DateTime<Local>,
    running_since: Option<chrono::DateTime<Local>>,
    now_wall: chrono::DateTime<Local>,
) -> (i64, chrono::DateTime<Local>) {
    // 空闲/暂停：这一拍不计时，锚点跟到当下。
    let Some(since) = running_since else {
        return (0, now_wall);
    };
    // 计时段只能从“本段真正开始/继续”之后算起：开始前的空闲、暂停，
    // 或同拍内停止再开始之间的空白段都不属于这段计时。运行中若零头
    // 使锚点晚于起点，仍以锚点为准（保留未满一秒的零头，交给下一拍）。
    //
    // 时钟被往回拨时，`running_since` 会留在未来：不能拿它一直压着锚点，
    // 否则每拍 base 都是那个未来时刻、delta 恒为 0，倒计时要冻结到墙钟追回去。
    // 这一拍只按上一拍锚点算（此刻 last_tick 若也在未来，next_tick_anchor 会把
    // 锚点重设到当下），下一拍起便以回拨后的新锚点正常计时。
    let base = if since > now_wall {
        last_tick
    } else {
        since.max(last_tick)
    };
    let delta = tick_delta_seconds(&base, &now_wall);
    let anchor = next_tick_anchor(base, now_wall, delta, true);
    (delta, anchor)
}

/// 后台计时循环（每秒 tick）。
fn tick_loop(state: Arc<Mutex<TimerState>>, stop: Arc<AtomicBool>) {
    let mut last_tick = Local::now();
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(1000));
        let now_wall = Local::now();
        let running_since = {
            let s = state.lock().unwrap_or_else(|e| e.into_inner());
            if s.state != STATE_IDLE && !s.paused {
                // 生产路径上每个起点都会写 running_since；极少数直接构造/旧状态
                // 没有这一格时退回上一拍锚点，保持原先的连续计时行为。
                Some(s.running_since.unwrap_or(last_tick))
            } else {
                None
            }
        };
        let (delta, anchor) = tick_step(last_tick, running_since, now_wall);
        last_tick = anchor;
        // 落盘排在出锁之后：原先是持锁 INSERT，而 SQLite 的 busy_timeout 是 15 秒，
        // 一旦库被占住，主线程每次按键的 record_key（抢同一把锁）都会跟着卡住整个界面。
        if let Some(session) = tick_once(&state, delta, now_wall) {
            persist_session(&state, &session);
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod busy_lock_tests;

pub mod runtime;
