//! 托盘 / 热键 / 单实例（从 `main.rs` 抽出，逻辑未改）。
//!
//! 热键组合的解析与注册、托盘图标与状态行、单实例互斥与唤醒、启动进托盘的口径，
//! 以及托盘/状态栏那几句要量宽再截断的文字助手。
use crate::*;

// ===== 托盘 / 热键 / 单实例 =====

pub(crate) fn make_tray(
    snap: &Arc<Mutex<Arc<Snapshot>>>,
) -> (
    Option<TrayIcon>,
    Option<CheckMenuItem>,
    Option<CheckMenuItem>,
) {
    let today = snap.lock().map(|s| s.today).unwrap_or(0);
    let menu = Menu::new();
    let show = MenuItem::with_id("show", "显示主窗口", true, None);
    let snip = MenuItem::with_id("snip", "截图（选区）", true, None);
    // 旧 Webview 版在设置页上有两颗：立即截图 / 立即标注截图。换原生时只留了标注那颗，
    // "松手即存"这条就只剩热键一个入口了——他日志里用得最多的偏偏是这一条。
    let snip_quick = MenuItem::with_id("snip_quick", "截图（松手即存）", true, None);
    // 并贴图：框选松手直接钉到桌面，跳过标注工具条（用户要的"一步贴图"）。
    let snip_pin = MenuItem::with_id("snip_pin", "截图并贴图", true, None);
    // 直达最近那张：截图之后不用专门去文件夹里挑（旧 Webview 版有这一项，换原生时丢了）。
    let snip_folder = MenuItem::with_id("snip_folder", "打开截图文件夹", true, None);
    let floating_item = MenuItem::with_id("floating", "悬浮窗", true, None);
    let clipboard_history = MenuItem::with_id("clipboard_history", "剪贴板历史", true, None);
    let clipboard_pause_15 =
        MenuItem::with_id("clipboard_pause_15", "暂停记录 15 分钟", true, None);
    let clipboard_pause_60 =
        MenuItem::with_id("clipboard_pause_60", "暂停记录 60 分钟", true, None);
    // 暂停只有两档入口时，点错一次只能等满或重启；这一项是它的反向出口。
    let clipboard_resume = MenuItem::with_id("clipboard_resume", "恢复剪贴板记录", true, None);
    let clipboard_item = CheckMenuItem::with_id(
        "clipboard_pause",
        "记录剪贴板",
        true,
        focusflow_core::config::instance().get_bool("clipboard", "enabled", true),
        None,
    );
    // 暂停是运行时开关（不写配置）：它只停"计数"，不改变"是否启用采集"这件事。
    let pause = CheckMenuItem::with_id("pause", "暂停采集", true, collect::is_paused(), None);
    let quit = MenuItem::with_id("quit", "退出", true, None);
    let sep = PredefinedMenuItem::separator();
    if let Err(e) = menu.append_items(&[
        &show,
        &snip,
        &snip_quick,
        &snip_pin,
        &snip_folder,
        &floating_item,
        &clipboard_history,
        &clipboard_pause_15,
        &clipboard_pause_60,
        &clipboard_resume,
        &clipboard_item,
        &pause,
        &sep,
        &quit,
    ]) {
        tracing_note(&format!("托盘菜单构建失败：{e}"));
        return (None, None, None);
    }

    // 以前这里直接用的是代码画的那颗蓝色圆点（函数上还挂着"真实版本换"），于是托盘那颗
    // 和我们自己的标题栏/任务栏图标都不是一件事。现在两处同一份文件，读不到才退回圆点。
    let icon = match tray_icon_image() {
        Ok(i) => i,
        Err(why) => {
            tracing_note(&format!("托盘图标没读成（{why}）：这一格退回画的那颗圆点"));
            match Icon::from_rgba(tray_icon_rgba(32), 32, 32) {
                Ok(i) => i,
                Err(e) => {
                    tracing_note(&format!("托盘图标构建失败：{e}"));
                    return (None, None, None);
                }
            }
        }
    };
    match TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        // 左键是"显示主窗口"的手势（见 TrayIconEvent::Click 那一支），不是开菜单。
        // crate 的默认值是左键也弹菜单，于是点一下托盘会盖出一整张十二项菜单。
        .with_menu_on_left_click(false)
        .with_icon(icon)
        .with_tooltip(tray_tooltip(today))
        .build()
    {
        Ok(t) => {
            tracing_note("托盘已创建");
            (Some(t), Some(pause), Some(clipboard_item))
        }
        Err(e) => {
            tracing_note(&format!("托盘创建失败：{e}"));
            (None, None, None)
        }
    }
}

/// 托盘 tooltip：今日次数 + 采集状态（采集开着时才有后半截）+ 剪贴板暂停截止时刻。
pub(crate) fn tray_tooltip(today: i64) -> String {
    tray_tooltip_with(
        today,
        collect::is_listening(),
        collect::is_paused(),
        collect::legacy_running(),
        focusflow_core::clipboard::pause_until_ms(),
    )
}

/// `tray_tooltip` 的纯核：五个读数各自从哪来由调用方给，排版本身可以被单测。
pub(crate) fn tray_tooltip_with(
    today: i64,
    listening: bool,
    paused: bool,
    legacy: bool,
    clip_pause_until: i64,
) -> String {
    // 次数是 `u64` 的写法：坏数据/外部导入留下的负数若直接 `as u64`，托盘上会念出
    // 一个二十位数。真数不会为负，夹到 0 与其余几处读数同一个口径。
    let mut tip = format!("FocusFlow · 今日 {}", thousands(today.max(0) as u64));
    if listening {
        tip.push_str(if paused {
            " · 已暂停"
        } else {
            " · 采集中"
        });
        if legacy {
            tip.push_str(" · 旧版在跑");
        }
    }
    if let Some(at) = clipboard_pause_label(clip_pause_until) {
        tip.push_str(&format!(" · 剪贴板暂停至 {at}"));
    }
    tip
}

/// 暂停截止时刻的 `HH:MM`（本地时区）。0 = 没暂停；时间戳读不出来也按"没暂停"处理。
/// 同一段剪贴板内容 1 秒内算同一次复制。
///
/// 剪贴板服务/历史面板会把一次复制重复发布成好几次变化，监听那一头只能照收（库里靠
/// dedupe 折成一行）；插件事件这边要的是"一次手势一次回调"，所以按内容哈希压一个短窗。
pub(crate) fn clip_event_is_duplicate(
    last: Option<&(String, std::time::Instant)>,
    hash: &str,
    now: std::time::Instant,
) -> bool {
    last.is_some_and(|(h, at)| {
        h == hash && now.duration_since(*at) < std::time::Duration::from_secs(1)
    })
}

/// 入库去重键：文本/图片按内容哈希，文件清单按路径序列哈希。
pub(crate) fn capture_republish_key(c: &focusflow_core::clipboard::Captured) -> Option<String> {
    use focusflow_core::clipboard::Captured;
    match c {
        Captured::Text { text, .. } => Some(focusflow_core::clipboard::sha256_hex(text.as_bytes())),
        Captured::Image { stored, .. } => Some(stored.hash.clone()),
        Captured::Files { paths, .. } => Some(focusflow_core::clipboard::sha256_hex(
            paths.join("\u{1f}").as_bytes(),
        )),
    }
}

pub(crate) fn clipboard_pause_label(until_ms: i64) -> Option<String> {
    if until_ms <= 0 {
        return None;
    }
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(until_ms)
        .single()
        .map(|dt| dt.format("%H:%M").to_string())
}

/// 托盘两档「暂停记录」共用的动作：写运行时暂停位、更新状态行与托盘提示。
pub(crate) fn pause_clipboard(hwnd: HWND, minutes: i64) {
    focusflow_core::clipboard::pause_for(minutes.saturating_mul(60));
    let at = clipboard_pause_label(focusflow_core::clipboard::pause_until_ms())
        .unwrap_or_else(|| "稍后".to_string());
    let msg = format!("剪贴板记录已暂停 {minutes} 分钟（至 {at}）");
    tracing_note(&msg);
    if let Some(app) = unsafe { app_ptr(hwnd) } {
        app.status = Some(msg);
        if let Some(t) = &app.tray {
            let today = app.snap.lock().map(|s| s.today).unwrap_or(0);
            let _ = t.set_tooltip(Some(tray_tooltip(today)));
        }
    }
    clipboard_popup::notify_changed();
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// 与 `pause_clipboard` 成对：点「恢复剪贴板记录」立刻回到记录状态。
pub(crate) fn resume_clipboard(hwnd: HWND) {
    let was_paused = focusflow_core::clipboard::is_paused();
    focusflow_core::clipboard::resume_now();
    let msg = if was_paused {
        "剪贴板记录已恢复"
    } else {
        "剪贴板记录本来就没暂停"
    };
    tracing_note(msg);
    if let Some(app) = unsafe { app_ptr(hwnd) } {
        app.status = Some(msg.to_string());
        if let Some(t) = &app.tray {
            let today = app.snap.lock().map(|s| s.today).unwrap_or(0);
            let _ = t.set_tooltip(Some(tray_tooltip(today)));
        }
    }
    clipboard_popup::notify_changed();
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// 一条组合字符串解析成 `HotKey`；坏值/空值/没有修饰键的裸键返回 `None`。
/// 设置页写入前与注册时都用它，两边同源才不会"显示的是一个键、注册的是另一个"。
pub(crate) fn parse_combo(raw: &str) -> Option<HotKey> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let hk = trimmed.parse::<HotKey>().ok()?;
    // 裸键（`f1` 这种）解析得过，但注册上去等于把这个键在整个系统里吞掉，
    // 别的应用再也按不到它 —— 全局热键必须带至少一个修饰键。
    if hk.mods.is_empty() {
        return None;
    }
    Some(hk)
}

/// 这一条组合能不能用。`None` = 能用；`Some(原因)` = 拒写并解释。
/// `others` 是同段里**其余**每条热键的 `(中文名, 当前值)`：两条撞在一起时后注册的那条
/// 必然失败，那会让界面显示"已经设上了"、实际却按不出来，所以在这里就拒掉。
/// 判据与注册同源（都走 `parse_combo`），所以"设置页显示的组合"就是"注册的那把"。
pub(crate) fn combo_check(raw: &str, others: &[(&str, &str)]) -> Option<String> {
    let value = raw.trim();
    let Some(hk) = parse_combo(value) else {
        return Some(format!(
            "{value:?} 不成一个组合；要写成一个修饰键加一个主键，如 ctrl+shift+f"
        ));
    };
    for (label, other_raw) in others {
        if parse_combo(other_raw) == Some(hk) {
            return Some(format!("{value} 已经被「{label}」占用，两条热键要分开"));
        }
    }
    None
}

/// 这一行是不是热键绑定之一；是的话返回它在 `COMBO_KEYS` 里的下标
/// （0＝唤出、1＝松手即存、2＝并贴图、3＝进标注、4＝剪贴板）。画、命中、读数三处都问这一个函数，
/// 免得"哪几行有小钮"这件事在三个地方各写一遍名单。
pub(crate) fn hotkey_slot(section: &str, key: &str) -> Option<usize> {
    if section != "hotkey" {
        return None;
    }
    COMBO_KEYS.iter().position(|k| *k == key)
}

/// 值框右沿那颗小钮的位置。**画与命中共用这一份**：两处各算一遍迟早漂开，
/// 而漂开的症状是"看得见却点不到"或"点 A 改的是 B"。
pub(crate) fn hotkey_btn_rect(vb: D2D_RECT_F) -> D2D_RECT_F {
    rect(vb.right - 40.0, vb.top + 1.0, 34.0, 24.0)
}

/// `[hotkey]` 某个键的中文名（与设置页那一行的标签同一份）——撞车时要点名是哪一条。
pub(crate) fn hotkey_label(key: &str) -> &'static str {
    match key {
        "toggle_window" => "唤出窗口热键",
        "snip" => "区域截图热键",
        "snip_pin" => "并贴图截图热键",
        "snip_annotate" => "标注截图热键",
        "clipboard" => "剪贴板历史热键",
        _ => "未命名热键",
    }
}

/// `[hotkey]` 里这一条组合当前配置的原串（文件里没有或写着空 → 核心默认值）。
/// 设置页显示的就是它，注册的键是它解析出来的，所以两边不会分叉。
/// 清空过的那一条返回**空串**而不是默认值：否则"它现在不绑定"这件事在重复检查里
/// 会被算成"它绑着默认那一串"，另一条想用默认组合就会被无故拒掉。
pub(crate) fn hotkey_config_raw(key: &str) -> String {
    if hotkey_is_off(key) {
        return String::new();
    }
    let defaults = focusflow_core::config::default_config();
    let def = defaults
        .get("hotkey")
        .and_then(|s| s.get(key))
        .cloned()
        .unwrap_or_default();
    focusflow_core::config::instance().get_or("hotkey", key, &def)
}

/// 这一条热键是不是被**清空了**（设置页那颗叉）。
///
/// 与"文件里没这一行"不是一回事：没这一行 ⇒ 按默认组合注册（全新安装就是这一态）；
/// 有这一行但值是空 ⇒ 他刚说"这条我不想用"，那就**不注册**，绝不能悄悄退回默认值。
/// 空值能不能跨重启留住，由 core 的 `an_emptied_key_stays_present_and_empty_through_a_save_and_reload`
/// 钉着（`get_or` 本来会把这两种捏成一个）。
pub(crate) fn hotkey_is_off(key: &str) -> bool {
    let cfg = focusflow_core::config::instance();
    hotkey_off_of(cfg.has_key("hotkey", key), &cfg.get("hotkey", key))
}

/// 「这一条算不算被他停用了」的唯一判据：**文件里有这一行**，且**值是空**。
/// 少了前半个条件，"没配过"（该按默认组合注册）就会被念成"不注册"——
/// 那是全新安装的症状，不是他点过叉。
pub(crate) fn hotkey_off_of(present: bool, raw: &str) -> bool {
    present && raw.trim().is_empty()
}

/// 拿配置里其余几条热键做重复检查（还是 `combo_check` 那一份判据）。
pub(crate) fn combo_reject_reason(key: &str, raw: &str) -> Option<String> {
    let others: Vec<(&'static str, String)> = HOTKEY_KEYS
        .iter()
        .filter(|k| **k != key)
        .map(|k| (hotkey_label(k), hotkey_config_raw(k)))
        .collect();
    let refs: Vec<(&str, &str)> = others.iter().map(|(l, v)| (*l, v.as_str())).collect();
    combo_check(raw, &refs)
}

/// 一条热键绑定的注册结局。
pub(crate) struct Combo {
    /// 注册上的组合（没注册上是 None）——注销时要按它原样撤回
    pub(crate) hk: Option<HotKey>,
    /// 配置里的原串：状态栏要念给用户看他配的到底是哪一串
    pub(crate) raw: String,
    /// 失败原因；成功时是 None
    pub(crate) why: Option<String>,
}

impl Combo {
    /// 转成 `hotkey_status_line` 用的三元组（中文标签在调用处按 `hotkey_label` 给）。
    pub(crate) fn part<'a>(&self, label: &'a str) -> (&'a str, String, Option<String>) {
        (label, self.raw.clone(), self.why.clone())
    }
}

/// 一个虚拟键码在配置里该写成什么名字（`parse_combo` 那一侧认得的写法）。
///
/// 只覆盖"能当主键"的那些键；修饰键本身走 `combo_from_key` 的四个布尔位。
/// 认不得的键返回 `None` ⇒ 录入侧原样回一句"这一键还不支持"，而不是写进去一个
/// 注册不上的串（那正是"界面显示的和注册的各说各话"那一族）。
pub(crate) fn key_name(vk: u32) -> Option<&'static str> {
    let name = match vk {
        0x08 => "backspace",
        0x09 => "tab",
        0x0D => "enter",
        0x10 => "shift",
        0x11 => "ctrl",
        0x12 => "alt",
        0x13 => "pause",
        0x14 => "capslock",
        0x1B => "esc",
        0x20 => "space",
        0x21 => "pageup",
        0x22 => "pagedown",
        0x23 => "end",
        0x24 => "home",
        0x25 => "left",
        0x26 => "up",
        0x27 => "right",
        0x28 => "down",
        0x2A => "printscreen",
        0x2C => "printscreen",
        0x2D => "insert",
        0x2E => "delete",
        // 0x2F VK_HELP 不在表里：解析器不认 "help" 这个名字（枚举用例逮到的），
        // 而这个键在现成键盘上基本不存在 ⇒ 宁可不录，也不写一个注册不上的串。
        0x44 => "numlock",
        0x45 => "scrolllock",
        0x60..=0x69 => {
            return Some(
                [
                    "numpad0", "numpad1", "numpad2", "numpad3", "numpad4", "numpad5", "numpad6",
                    "numpad7", "numpad8", "numpad9",
                ][(vk - 0x60) as usize],
            );
        }
        // 小键盘的运算符（* + - . /）不在表里：解析器不认 "numpad*" 这一类写法（枚举用例
        // 一次把它们全念出来了），而拿不准它到底要什么名字就不该写进配置——
        // "存进去一个注册不上的串"正是这套录入要防的那件事。数字键 0-9 是认的。
        0x70..=0x79 => {
            // F1..F10：`vk - 0x6F` 是 1..10，拼进这张表而不是算字符串——算出来的
            // "f{}" 与 `parse_combo` 认的名字大小写无关，但字面量表一眼能核对。
            return Some(
                ["f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10"][(vk - 0x70) as usize],
            );
        }
        0x7A..=0x7B => {
            return Some(["f11", "f12"][(vk - 0x7A) as usize]);
        }
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        0xE4..=0xE8 => return None, // 未分配/ OEM 具体键：不猜
        // 字母与主键盘数字：VK_A..VK_Z / VK_0..VK_9 就是它们自己。
        _ if (0x41..=0x5A).contains(&vk) => {
            return Some(
                [
                    "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p",
                    "q", "r", "s", "t", "u", "v", "w", "x", "y", "z",
                ][(vk - 0x41) as usize],
            );
        }
        _ if (0x30..=0x39).contains(&vk) => {
            return Some(["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"][(vk - 0x30) as usize]);
        }
        _ => return None,
    };
    Some(name)
}

/// 按下录入的那一击 → 配置里的那一串。`None` = 这一键不能当主键（含只按修饰键）。
///
/// 顺序照 `parse_combo` 认的样子：`ctrl+alt+shift+win+主键`。为什么固定这个次序而不是
/// 按按下先后——先后次序会因手而生出 `shift+ctrl+f` 与 `ctrl+shift+f` 两种写法，
/// 屏上、文件里、日志里就得跟着多出一把对不齐的账。
///
/// `esc` 一律不当主键：它是"取消录入"那个手势（也是截图覆盖层的退出键），
/// 让它能被绑上就等于让取消动作自己变成一个可绑项。
pub(crate) fn combo_from_key(
    vk: u32,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
) -> Option<String> {
    if vk == 0x1B {
        return None;
    }
    // 修饰键自己不算主键：只按 Ctrl 时屏上该继续等，而不是写一个注册不上的 "ctrl"。
    if matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C) {
        return None;
    }
    let key = key_name(vk)?;
    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if ctrl {
        parts.push("ctrl");
    }
    if alt {
        parts.push("alt");
    }
    if shift {
        parts.push("shift");
    }
    if win {
        // 解析器认的是 `super`/`cmd`/`command`，**不认** `win` —— 写成 "win+f" 会存进一个
        // 注册不上的串（这条是枚举用例逮到的：`生成的串解析不回来：win+backspace`）。
        parts.push("super");
    }
    // 与 `parse_combo` 同一条闸：裸键当全局热键等于把这个键在整个系统里吞掉。
    if parts.is_empty() {
        return None;
    }
    parts.push(key);
    Some(parts.join("+"))
}

/// 录入那一拍现在屏上该说什么。`None` = 这一击可以走正常流程（不吞键）。
/// 抽出来是因为"为什么没录上"这句话必须和判据同源，不然它又是一句许愿。
pub(crate) fn capture_refusal(vk: u32) -> Option<&'static str> {
    match vk {
        0x10 | 0x11 | 0x12 | 0x5B | 0x5C => Some("只按修饰键不算一个组合"),
        0x1B => None, // Esc 是取消，不算拒绝
        _ if key_name(vk).is_none() => Some("这一键还不支持，改用手输或换一键"),
        _ => None,
    }
}

/// 读 `[hotkey] <key>` 并注册它。成功返回组合，失败返回原因（这一条不占用全局键）。
/// 日志里带 `key = 原串` 这段 ASCII，验收脚本据此核对"配置写的"和"注册的"是不是同一个。
/// 设置页那颗「立即备份」交回状态行的那一句话。**纯函数**：屏上这句由两份独立的事实拼成
/// （哪些库没兜住 / 拷贝前那批增量落没落成），两半各有一条腿盯着，写在 match 分支里就测不到。
pub(crate) fn backup_status_line(
    count: usize,
    failed: &[String],
    listing_gaps: &[String],
    missed_batch: bool,
) -> String {
    // 条目列不出来时连名字都没有，进不了 `failed` —— 只报库名会让「目录没看全」
    // 在屏上整条消失，而回执照样念「备份完成」。
    let mut holes: Vec<String> = failed.to_vec();
    holes.extend(listing_gaps.iter().cloned());
    let head = if holes.is_empty() {
        format!("备份完成：{count} 份")
    } else {
        format!("备份部分失败：{count} 份，没兜住 {}", holes.join("、"))
    };
    if missed_batch {
        format!(
            "{head}，{}",
            focusflow_core::db::maintenance::batch_missed_note()
        )
    } else {
        head
    }
}

/// 配置写不进持久化队列时要补的那半句（空串 = 写进去了，什么都别说）。
///
/// 喂进来的必须是 `config::set_now` 的结局：它当场走完 `save()`，那个 `Err` 就是"这一笔
/// 没落盘"。`config::set` 只把改动投给去抖线程、**恒回 `Ok(()))`**，拿它的结局来拼这句话
/// 永远拼不出东西 —— 屏上那一格读运行时、`config.ini` 读的是老一档，两边分家到下次开机才露出来。
pub(crate) fn config_write_note(what: &str, r: std::result::Result<(), String>) -> String {
    match r {
        Ok(()) => String::new(),
        Err(e) => format!(
            "（{what}没写进 config.ini：{e}。这一次改动只到本次运行，重启会回到文件里那一档）"
        ),
    }
}

pub(crate) fn register_combo(manager: Option<&GlobalHotKeyManager>, key: &str) -> Combo {
    let manager = match manager {
        Some(m) => m,
        None => {
            return Combo {
                hk: None,
                raw: hotkey_config_raw(key),
                why: Some("拿不到热键管理器".to_string()),
            }
        }
    };
    let raw = hotkey_config_raw(key);
    let hk = match parse_combo(&raw) {
        Some(hk) => hk,
        None => {
            tracing_note(&format!("热键 {key} = {raw:?} 解析失败：这一条没有注册"));
            return Combo {
                hk: None,
                raw,
                why: Some("这串组合解析不出来".to_string()),
            };
        }
    };
    match manager.register(hk) {
        Ok(()) => {
            tracing_note(&format!("热键已注册 {key} = {raw}"));
            Combo {
                hk: Some(hk),
                raw,
                why: None,
            }
        }
        Err(e) => {
            tracing_note(&format!("热键注册失败 {key} = {raw}：{e}"));
            Combo {
                hk: None,
                raw,
                why: Some(format!("系统拒了：{e}")),
            }
        }
    }
}

/// 量宽度用的那一档：与 `f` **同字号同字重**的左起档。
///
/// 为什么不能直接拿 `f` 量：右对齐与居中那两档在 `maxWidth = ∞` 的布局里，交回来的
/// `widthIncludingTrailingWhitespace` 是 **0** —— 字是按盒子的右边／中线摆的，"宽度"这个
/// 字段整个塌掉。现量：同一句 21 个字用 `caption_right` 量回 0.0、用 `caption` 量是 181.0；
/// 星期分布柱顶那档 `center_small` 同样量回 0.0。拿 0 当"装得下"等于给这一族格子摘掉了夹取，
/// 症状不是报错，是字照画到邻居身上。
///
/// 副本走 `text_format`（本仓每一档都是它建的：同一个族名、同一个 locale、同一句 `NO_WRAP`），
/// 所以同字号同字重就是它自己，只差对齐。字号与字重都从 `f` 现取，不在这里重写常数。
pub(crate) fn measure_format(
    dw: &IDWriteFactory,
    f: &IDWriteTextFormat,
) -> Option<IDWriteTextFormat> {
    let (size, weight) = unsafe { (f.GetFontSize(), f.GetFontWeight()) };
    let key = (size.to_bits(), weight.0);
    MEASURE_FORMATS.with(|cache| {
        if let Some(hit) = cache.borrow().iter().find(|(k, _)| *k == key) {
            return Some(hit.1.clone());
        }
        // 头一回见这一档才真建；建不出来就照旧交回 `None`（调用方退回全角尺子）。
        let made = text_format(dw, size, weight).ok()?;
        cache.borrow_mut().push((key, made.clone()));
        Some(made)
    })
}

thread_local! {
    /// `clip_to_cell` 复核时要的那份"左起副本"，按（字号, 字重）缓存。
    ///
    /// 为什么值得缓存：副本只跟字号与字重有关（全仓就那么十来档），而 `clip_to_cell`
    /// 在表格、设置页、剪贴板页里**一帧要调几十次**，每次现建一个 `IDWriteTextFormat`
    /// 是这一格里最贵的一次 COM 调用。画图只在 UI 线程上跑，所以线程局部就够。
    static MEASURE_FORMATS: std::cell::RefCell<Vec<((u32, i32), IDWriteTextFormat)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// 夹到这一格**真能画下**：先问全角尺子，尺子说装得下就直接放行（一次 COM 都不问）；
/// 尺子说装不下时再用 DirectWrite 量一次实际宽度复核。
///
/// 为什么要复核：`char_budget_at` 按"每个字都占满一个字号"折算，那是**全角**那一档。
/// 而这一族格子里大半的句子是数字与日期 —— 拉丁字母、数字、逗号只有约半个全角宽，
/// 于是屏上明明画得下的句子也被夹出省略号（现量：「今日 9,618 / 20,000」实测 115.7 DIP，
/// 格子 150 DIP，旧尺子按 11 个字算，画出来是「今日 9,6…000」）。
///
/// 复核后确实装不下才夹，且仍夹到尺子那一档：这块 UI 每一档都是 `NO_WRAP` 且不设
/// `DWRITE_TRIMMING`，越界不是"被截断"而是照画到邻居身上，宁可少念也不放行。
/// 量不出来（工厂或布局建不起来）同样退回尺子。
///
/// 字号取**画这一格的那档字体自己**（`GetFontSize`），不在调用点重写常数：写两遍就是两把尺子。
/// 量的那一档是它的左起副本，见 [`measure_format`] —— 右对齐与居中直接量回来的是 0。
pub(crate) fn clip_to_cell(
    dw: &IDWriteFactory,
    text: &str,
    f: &IDWriteTextFormat,
    rect_w: f32,
) -> String {
    let budget = char_budget_at(rect_w, unsafe { f.GetFontSize() });
    if text.chars().count() <= budget {
        return text.to_string();
    }
    match measure_format(dw, f).and_then(|m| measure_text_cached(dw, text, &m)) {
        Some(w) if w <= rect_w => text.to_string(),
        _ => clip_middle(text, budget),
    }
}

/// 多行动态文本：先按 [`capped_lines`] 定行数（超上限时最后一行说还有几行），
/// 再逐行夹宽。整段一起夹会把换行当普通字符量 —— 宽的那一行会把后面几行整段吃掉，
/// 而行数又不按高度裁，多出来的行直接画到下一个控件身上。
pub(crate) fn clip_text_lines(
    p: &P<'_>,
    text: &str,
    f: &IDWriteTextFormat,
    width: f32,
    max: usize,
) -> String {
    capped_lines(text, max)
        .iter()
        .map(|line| p.clip(line, f, width))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 状态行里哪些该用危险色画。"注意…" 是历史形状（双计提醒、搬迁没成那一类），
/// 另外这几类也必须算：一条热键没注册上、以及截图那句"没存盘 / 图没编出来 / 剪贴板没进去"。
/// 这些都要人去做点什么，用灰字画出来会被当成普通回执掠过去——旧 Webview 版给热键失败
/// 就是红色的那一档。
pub(crate) fn status_is_warning(line: &str) -> bool {
    line.starts_with("注意")
        // 失败是这一类的主形状：备份/导出/导入/清理/压缩/开机自启/插件授权……
        // 一处一处列前缀会漏掉后来新增的动作；"失败"这两个字在回执里没有成功含义。
        || line.contains("失败")
        || line.starts_with("没注册上：")
        || line.starts_with("没存盘：")
        || line.starts_with("图没编出来：")
        || line.starts_with("没有可出的图：")
        || line.starts_with("导入未完成：")
        || line.starts_with("设备名没有还原：")
        || line.contains("没改成")
        || line.starts_with("设置没有改：")
        || line.starts_with("热键没有改：")
        || line.contains("没写进 config.ini")
        || line.contains("没有生效")
        || line.contains("打不开")
        || line.contains("剪贴板没进去")
}

/// 顶栏那条全局回执。
///
/// 插件页的安装 / 卸载 / 动作失败都只写 `status`，而那一页的正文没有画它的位置
/// （设置页有卡片底部那一行，插件页没有）—— 从前坏包点下去、插件动作抛错在屏上
/// 都是"点了没反应"。
///
/// 其余页只画**警告**：启动时"某条热键没注册上"、备份/导入失败都写进同一个
/// `status`，而设置页底部那一行只有进设置才看得见。顶栏在 `FocusFlow · 效率追踪器`
/// 与三颗窗口按钮之间本来就空着，把这些要人处理的话放到每一页的头上。
pub(crate) fn topbar_status_line(
    view: usize,
    status: Option<&str>,
    w: f32,
) -> Option<(String, bool, D2D_RECT_F)> {
    // 设置页自己底部有完整的一行，顶栏不再重复。
    if view == V_SETTINGS {
        return None;
    }
    let line = status?.trim();
    if line.is_empty() {
        return None;
    }
    if view != V_PLUGINS && !status_is_warning(line) {
        return None;
    }
    let left = 16.0 + 250.0;
    let right = win_buttons(w)[0].left - 12.0;
    let width = right - left;
    if width < 120.0 {
        return None;
    }
    Some((
        line.to_string(),
        status_is_warning(line),
        rect(left, 16.0, width, 20.0),
    ))
}

/// 各条热键的注册结局拼成状态栏那一行。**点名到哪一条**是这条读数的全部意义：
/// "截图的热键被别的程序占了"和"唤出的热键写错了"是两件完全不同的事，用户要改的东西不一样，
/// 而只报"注册上 N 条（详见日志）"等于让人去翻日志。全成都把各条当前组合念出来。
///
/// `offs` 是他**主动清空**的那几条（值还在文件里，只是空的）：那不算失败，用红色喊出来
/// 就是骗他去做点什么；但也不能不提——不然"各条热键已注册"这句话本身就是假的。
pub(crate) fn hotkey_status_line(
    items: &[(&str, String, Option<String>)],
    offs: &[&str],
) -> String {
    let mut failed: Vec<String> = Vec::new();
    for (label, raw, why) in items {
        if let Some(why) = why {
            failed.push(format!("{label} {raw}：{why}"));
        }
    }
    let off_tail = if offs.is_empty() {
        String::new()
    } else {
        format!("；未启用 {} 条（{}）", offs.len(), offs.join("、"))
    };
    if failed.is_empty() {
        let live: Vec<String> = items
            .iter()
            .map(|(l, raw, _)| format!("{l} {raw}"))
            .collect();
        if live.is_empty() {
            return format!("五条热键都没挂上{off_tail}");
        }
        return format!("已按配置注册：{}", live.join(" · ")) + &off_tail;
    }
    let ok = items.len() - failed.len();
    let mut line = format!("没注册上：{}", failed.join("；"));
    if ok > 0 {
        line.push_str(&format!("；其余 {ok} 条已注册"));
    }
    line.push_str(&off_tail);
    line
}

/// 注销此刻真正注册着的组合（总开关关掉、或改完要重注册时先走这一步）。
pub(crate) fn unregister_combos(manager: Option<&GlobalHotKeyManager>, list: [Option<HotKey>; 5]) {
    let Some(manager) = manager else { return };
    let all: Vec<HotKey> = list.into_iter().flatten().collect();
    if !all.is_empty() {
        let _ = manager.unregister_all(&all);
    }
}

/// 设置页里能改、启动时要注册的那几条热键（`[hotkey]` 段的键名）。
/// 这份清单只写一次：写入前的校验与改完重注册都读它，加一条不用改第二处。
pub(crate) const HOTKEY_KEYS: [&str; 5] = [
    "toggle_window",
    "snip",
    "snip_pin",
    "snip_annotate",
    "clipboard",
];

/// 「更改数据文件夹」要落的那两行，以及它们的**顺序**：先写待搬运标记，再改 `data_home`。
/// 反过来说明中间崩掉会留下哪种半态：目录已改、标记没写 ⇒ 新进程按空的
/// 新目录起步，旧历史永远不会再被搬；而标记已写、目录还没改是安全的 —— core 的
/// `plan_migration` 认得这一种，清掉标记就行（旧目录里的数据一个都没动过）。
/// 抽成纯函数就是为了让这条顺序能被单测钉住。
pub(crate) fn data_move_writes(
    src: &std::path::Path,
    dst: &std::path::Path,
) -> [(&'static str, &'static str, String); 2] {
    [
        ("paths", "data_migrate_from", src.display().to_string()),
        ("paths", "data_home", dst.display().to_string()),
    ]
}

/// 安排一次数据目录搬迁：先用 core 的同一把尺子校验目标，再把那两行按顺序写下并**当场落盘**。
/// 本进程不动任何数据文件，仍然照旧往旧目录写满；搬运由下一个进程在启动早期兑现。
/// （返回类型写全：`Result` 这个名字在本文件里是 windows-result 的那一个。）
pub(crate) fn arrange_data_move(
    src: &std::path::Path,
    dst: &std::path::Path,
) -> std::result::Result<String, String> {
    focusflow_core::data_location::validate_new_data_home(src, dst)?;
    let cfg = focusflow_core::config::instance();
    let old_from = cfg.get("paths", "data_migrate_from");
    let old_home = cfg.get("paths", "data_home");
    let writes = data_move_writes(src, dst);
    write_data_move_config(
        &old_from,
        &old_home,
        &writes,
        |section, key, value| cfg.set(section, key, value).map_err(|e| e.to_string()),
        || {
            // 去抖那 300 毫秒不一定赶得上：用户点完可能马上就退出，标记得先在磁盘上。
            cfg.save().map_err(|e| format!("{e:#}"))
        },
        |section, key, value| {
            // 落盘失败就恢复内存旧值；界面刷新时才不会把一个没安排的搬迁显示成已安排。
            if let Err(e) = cfg.set(section, key, value) {
                tracing::warn!("搬迁失败后回滚 [{section}] {key} 没写回内存: {e}");
            }
        },
    )?;
    Ok(format!(
        "已安排：重启后把 data/ 与 backup/ 从 {} 搬到 {}",
        src.display(),
        dst.display()
    ))
}

/// 写「待搬运标记 + 新 data_home」并在落盘失败时把两格内存旧值放回。
/// 失败不能只把错误交上去：`cfg.set` 已经改了进程内的值，随后刷新会把界面显示成
/// 已安排，本进程还会往新目录写而磁盘配置仍是旧目录（重启后旧进程看不到这批数据）。
pub(crate) fn write_data_move_config(
    old_from: &str,
    old_home: &str,
    writes: &[(&str, &str, String)],
    mut set: impl FnMut(&str, &str, &str) -> std::result::Result<(), String>,
    mut save: impl FnMut() -> std::result::Result<(), String>,
    mut restore: impl FnMut(&str, &str, &str),
) -> std::result::Result<(), String> {
    let mut failure = None;
    for (section, key, value) in writes {
        if let Err(e) = set(section, key, value) {
            failure = Some(e);
            break;
        }
    }
    if failure.is_none() {
        if let Err(e) = save() {
            failure = Some(e);
        }
    }
    if let Some(e) = failure {
        restore("paths", "data_migrate_from", old_from);
        restore("paths", "data_home", old_home);
        return Err(e);
    }
    Ok(())
}

/// 测试钩子 `FOCUSFLOW_PLUGIN_SEL="<页面 id 或标题>|<行 id 或 first>|<sel 按钮 id 可空>"`：
/// 按记录 id 选中页面表格里的一行，再按一颗 `sel` 按钮 —— 调的就是点击那条路径上的
/// 同两个方法（`select_plugin_row` / `press_sel_button`）。
/// 为什么按 id 不按坐标：注入的点击要算像素，而表格行的位置随视图与滚动变化；
/// 这里要验的是"页面交回的 ids/group/onselect 有没有真的走到"，坐标那一段仍归眼验。
pub(crate) fn run_plugin_sel_test(hwnd: HWND) {
    let Ok(spec) = std::env::var("FOCUSFLOW_PLUGIN_SEL") else {
        return;
    };
    let mut it = spec.split('|');
    let plugin = it.next().unwrap_or("").to_string();
    let want = it.next().unwrap_or("first").to_string();
    let button = it.next().unwrap_or("").to_string();
    if plugin.is_empty() {
        tracing_note("sel-test bad-spec");
        return;
    }
    let Some(app) = (unsafe { app_ptr(hwnd) }) else {
        return;
    };
    // 规格里给页面 id 或标题，两种都认。
    let id = app
        .panel_entries
        .iter()
        .find(|e| e.id == plugin || e.title == plugin)
        .map(|e| e.id);
    let Some(id) = id else {
        tracing_note(&format!("sel-test no-page {plugin}"));
        return;
    };
    if app.plugin_open.as_deref() != Some(id) {
        app.open_panel_view(hwnd, id);
    }
    let Some(view) = app.open_view().map(|(_, v)| v) else {
        tracing_note(&format!("sel-test no-view {plugin}"));
        return;
    };
    let (w, h) = app.client_dip(hwnd);
    let card = content_card(w, h, content_top(V_PLUGINS));
    let area = rect(
        card.left,
        card.top + 40.0,
        card.right - card.left,
        card.bottom - card.top,
    );
    let sel_map = app.plugin_sel.clone();
    let ops = plugin_view_ops(&view, area, 0.0, &sel_map);
    let Some((ids, group, onselect)) = ops.iter().find_map(|op| match op {
        POp::Table {
            ids,
            group,
            onselect,
            ..
        } if !ids.is_empty() => Some((ids.clone(), group.clone(), onselect.clone())),
        _ => None,
    }) else {
        tracing_note(&format!("sel-test no-table {plugin}"));
        return;
    };
    let picked = if want == "first" {
        ids[0].clone()
    } else {
        want.clone()
    };
    if !ids.contains(&picked) {
        tracing_note(&format!("sel-test missing id {picked}"));
        return;
    }
    app.select_plugin_row(hwnd, &plugin, &group, &onselect, &picked);
    if !button.is_empty() {
        app.press_sel_button(hwnd, &plugin, &button, &group);
    }
}

/// 五条组合的键名，**顺序就是它们各自落进哪个字段 / 状态行点名的顺序**：
/// 0＝`toggle_window`（唤出主窗口）、1＝`snip`（松手即存）、2＝`snip_pin`（并贴图）、
/// 3＝`snip_annotate`（进标注）、4＝`clipboard`（剪贴板历史弹窗）。
pub(crate) const COMBO_KEYS: [&str; 5] = [
    "toggle_window",
    "snip",
    "snip_pin",
    "snip_annotate",
    "clipboard",
];

/// 这一次启动要挂哪几条组合：总开关 `[hotkey] enabled` 关掉 ⇒ 空表；剪贴板功能
/// `[clipboard] enabled` 关掉 ⇒ 只挂前四条（不占用它的键）。
///
/// 抽成纯函数是因为"关掉之后还剩几条在占键"这种形状编译器与现有腿都不响。
pub(crate) fn combo_keys(enabled: bool, clipboard_enabled: bool) -> &'static [&'static str] {
    if !enabled {
        &[]
    } else if clipboard_enabled {
        &COMBO_KEYS
    } else {
        &COMBO_KEYS[..4]
    }
}

/// 一次按键只会被处理一次：`global-hotkey` 在 Windows 上先发 Pressed、松手后再发
/// Released。两条都处理的话，唤出窗会开一下又藏、剪贴板弹窗开了又关。
pub(crate) fn hotkey_is_press(state: HotKeyState) -> bool {
    matches!(state, HotKeyState::Pressed)
}

/// 开机注册各条热键的结局。写成结构体而不是五元组：调用处按名字取值，
/// 也不用为了多带一句状态把返回类型越拧越复杂。
pub(crate) struct HotkeysAtBoot {
    pub(crate) manager: Option<GlobalHotKeyManager>,
    pub(crate) toggle: Option<HotKey>,
    pub(crate) snip: Option<HotKey>,
    pub(crate) pin: Option<HotKey>,
    pub(crate) annotate: Option<HotKey>,
    pub(crate) clipboard: Option<HotKey>,
    /// 有条没注册上时给状态栏的那句话（全成都成功是 None）
    pub(crate) warning: Option<String>,
}

pub(crate) fn make_hotkeys() -> HotkeysAtBoot {
    let manager = match GlobalHotKeyManager::new() {
        Ok(m) => Some(m),
        Err(e) => {
            tracing_note(&format!("热键管理器创建失败：{e}"));
            None
        }
    };
    let cfg = focusflow_core::config::instance();
    let enabled = cfg.get_bool("hotkey", "enabled", true);
    let clipboard_enabled = cfg.get_bool("clipboard", "enabled", true);
    let mut slots: [Option<HotKey>; 5] = [None, None, None, None, None];
    let mut parts: Vec<(&'static str, String, Option<String>)> = Vec::new();
    let mut offs: Vec<&'static str> = Vec::new();
    for (i, key) in combo_keys(enabled, clipboard_enabled).iter().enumerate() {
        if hotkey_is_off(key) {
            offs.push(hotkey_label(key));
            continue;
        }
        let combo = register_combo(manager.as_ref(), key);
        parts.push(combo.part(hotkey_label(key)));
        slots[i] = combo.hk;
    }
    let warning = if !enabled {
        tracing_note("热键未注册（[hotkey] enabled = false）：本次不占用任何全局键");
        Some("全局热键没开（[hotkey] enabled = false）：五条组合都不注册".to_string())
    } else if parts.iter().any(|(_, _, why)| why.is_some()) {
        Some(hotkey_status_line(&parts, &offs))
    } else {
        None
    };
    HotkeysAtBoot {
        manager,
        toggle: slots[0],
        snip: slots[1],
        pin: slots[2],
        annotate: slots[3],
        clipboard: slots[4],
        warning,
    }
}

/// 代码画的那颗蓝色圆点：**只当兜底**（`assets/focusflow.ico` 读不到时才用它，见 `make_tray`）。
/// 正常形态下托盘那颗是 `.ico` 里的真图——留在这里是因为"缺一个图标"不该让整个托盘起不来，
/// 但屏上必须看得出来那是退路（它跟别的图标明显不一样）。
pub(crate) fn tray_icon_rgba(size: u32) -> Vec<u8> {
    let mut px = vec![0u8; (size * size * 4) as usize];
    let c = (size as f32 - 1.0) / 2.0;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - c;
            let dy = y as f32 - c;
            let d = (dx * dx + dy * dy).sqrt() / c;
            let alpha = if d <= 1.0 { 255 } else { 0 };
            let i = ((y * size + x) * 4) as usize;
            px[i] = 0x5B;
            px[i + 1] = 0x9C;
            px[i + 2] = 0xF7;
            px[i + 3] = alpha;
        }
    }
    px
}

/// 静默启动那一趟欠一次材质：DWM 在窗口从没显示过之前会把深色属性/背板丢掉，所以
/// `main()` 里不贴，等第一次真的唤出时补。只在这一条路上是 true。
pub(crate) static GLASS_ON_FIRST_SHOW: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 开机静默进托盘这个意图，今天有两个入口：开机自启那条快捷方式带的 `--hidden`
/// （`crates/core/src/autostart.rs` 写进 `.lnk` 的参数），和设置页那行 `[gui] start_to_tray`
/// （持久版）。两条在改之前都没人读 —— 参数全仓没有解析点，配置键只有界面那一行。
pub(crate) const HIDDEN_ARG: &str = "--hidden";

/// 命令行参数优先于配置：带 `--hidden` 的那一次一定静默，不管配置里写着什么。
pub(crate) fn hidden_at_startup(args: &[String], start_to_tray: bool) -> bool {
    args.iter().any(|a| a == HIDDEN_ARG) || start_to_tray
}

/// `[gui] start_to_tray` 的现量读点。默认**关**：接线之前 true 是个死值，接上之后还留 true
/// 就等于"每个新装用户第一次打开只看得见托盘图标、找不到程序窗口"。
pub(crate) fn start_to_tray_cfg() -> bool {
    focusflow_core::config::instance().get_bool("gui", "start_to_tray", false)
}

pub(crate) unsafe fn bring_to_front(hwnd: HWND) {
    // 显示**之前**先把渲染目标建好并画完整一帧。
    //
    // 为什么必须有这一步：收进托盘时 `hide_to_tray` 把目标放掉了，此刻 DWM 手里没有旧内容
    // 可以显示。先显示再等 `WM_PAINT` 的话，屏上会出现一小段"只有底色、没有内容"的面板 ——
    // 2026-10-31 连拍现量到 9 帧、t=19 ms 起约 110 ms（`.scratch/hide_show_first_frame.ps1`；
    // 同一块屏幕位置在窗口还藏着时 diff_vs_reference=0.449，证明那不是桌面透出来，
    // 而是一块画了底、没画内容的表面）。
    //
    // 代价由这一侧付：建目标 + 画一帧落在"按下唤出"与"窗口出现"之间，用户看到的是打开略慢，
    // 而不是一眼能看见的白面板 —— 这正是接这条改动时定下的取舍。
    //
    // `app_ptr` 交回的是共享引用，换写法与下面 `apply_glass` 那一处一致（同一时刻只有这条
    // 路径在改 App，且消息循环单线程）。
    //
    // 静默启动这一趟：Mica 要等显示之后才贴，首帧只能先按不透明档画（`ensure_target`
    // 走的是合成目标，见那一节）；贴完由 `glass_ready_after_first_show` 换档并重画。
    if let Some(app) = app_ptr(hwnd) {
        if let Some(app) = (app as *const App as *mut App).as_mut() {
            // 剪贴板页若被 unload 过，`draw` 里会先重查再画（见那一处注释）。
            app.draw(hwnd);
        }
    }
    let _ = ShowWindow(hwnd, SW_SHOW);
    // 只在**真的最小化**时还原：`SW_RESTORE` 对最大化的窗口是"还原成普通尺寸"，
    // 无条件调用会把用户最大化好的窗口在唤出时压回普通档。
    if unsafe { IsIconic(hwnd) }.as_bool() {
        let _ = ShowWindow(hwnd, SW_RESTORE);
    }
    // 静默启动时存档说"上次是最大化"：窗口一直藏着，最大化留到这一刻补。
    if MAIN_MAXIMIZE_ON_SHOW.swap(false, std::sync::atomic::Ordering::Relaxed) {
        let _ = ShowWindow(hwnd, SW_MAXIMIZE);
    }
    // 上屏**之后**才催：反过来线程可能先醒一次、问到的还是"没人看"，那一催就白花了，
    // 症状照旧是点开窗口先看见上一份旧数。
    poke_snapshot();
    let _ = SetForegroundWindow(hwnd);
    if GLASS_ON_FIRST_SHOW.swap(false, std::sync::atomic::Ordering::Relaxed) {
        // 补贴材质要把 `mica` 一起改：只改 DWM 不改那一位，界面会按不透明档画、底下却是
        // Mica，两层深色叠在一起。放在唤窗之后、消息返回之前 —— 首帧的 WM_PAINT 还在队列里。
        if let Some(app) = app_ptr(hwnd) {
            if let Some(app) = (app as *const App as *mut App).as_mut() {
                app.mica = apply_glass(hwnd);
                // 首帧那一下是按不透明档画的；玻璃贴上了就把档位换过来，并重画一帧。
                if app.glass_ready_after_first_show() {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
        }
        fix_backdrop(hwnd);
    }
}

/// 一个实例只留一个：抢不到互斥体就把已有窗口叫出来，自己退出。
///
/// 名字按**当前用户 SID** 分开（`Global\\FocusFlow.Native.P0.<SID>`）：同一台机器上
/// 另一个用户开着的实例不该把这一位拦掉 —— 旧名是全局的，多用户下会互相误判。
/// `Global\\` 在受限会话/沙箱里可能建不出来（没有 SeCreateGlobalPrivilege），这时回退到
/// 本会话命名空间 `Local\\`；两处都失败才放弃单实例保护（照常启动并留一条日志）。
pub(crate) fn already_running() -> Option<HANDLE> {
    // 自动验收钩子：`FOCUSFLOW_INSTANCE_SUFFIX` 让第二份进程用另一个互斥体名，
    // 从而能与已安装的正实例同时跑（验收用临时数据目录，不碰正实例的数据）。
    // 不设这个变量时名字与从前逐字相同；它只影响"抢不抢得到那一位"，不碰任何数据。
    let tag = focusflow_core::instance_lock::instance_suffix_from_env();
    let sid = current_user_sid_string();
    let mut why = String::new();
    for scope in ["Global", "Local"] {
        let name =
            instance_name_with_suffix(instance_mutex_name(scope, sid.as_deref()), tag.as_deref());
        let wide = HSTRING::from(name.as_str());
        match unsafe { CreateMutexW(None, true, PCWSTR(wide.as_ptr())) } {
            Ok(handle) => {
                // GetLastError 必须紧跟着读：中间任何一次 Win32 调用都可能把它改写。
                if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                    wake_existing_instance();
                    return None;
                }
                return Some(handle);
            }
            Err(e) => why = format!("{name}: {e}"),
        }
    }
    tracing_note(&format!(
        "单实例互斥体创建失败：{why}（本次不做单实例保护）"
    ));
    Some(HANDLE::default())
}

/// 互斥体名字：带当前用户 SID；SID 拿不到就退回不带后缀的旧名（行为与旧版一致）。
/// 命名规则与 CLI 共用 core::instance_lock 那一份。
pub(crate) fn instance_name_with_suffix(name: String, tag: Option<&str>) -> String {
    focusflow_core::instance_lock::instance_name_with_suffix(name, tag)
}

pub(crate) fn instance_mutex_name(scope: &str, sid: Option<&str>) -> String {
    focusflow_core::instance_lock::instance_mutex_name(scope, sid)
}

/// 第二个实例：把已有窗口叫到前台，然后自己退出。
pub(crate) fn wake_existing_instance() {
    if let Ok(existing) = unsafe { FindWindowW(CLASS_NAME, None) } {
        if !existing.is_invalid() {
            // 跨进程只投消息：唤窗那一步读的是本进程的 App 指针，
            // 新进程里解引用就是野指针（见 `WM_SECOND_INSTANCE` 的注释）。
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(existing, Some(&mut pid)) };
            if pid != 0 {
                let _ = unsafe { AllowSetForegroundWindow(pid) };
            }
            if unsafe { PostMessageW(Some(existing), WM_SECOND_INSTANCE, WPARAM(0), LPARAM(0)) }
                .is_err()
            {
                // UIPI 挡住消息时至少把窗口显示出来；是否能抢到前台由系统决定。
                let _ = unsafe { ShowWindow(existing, SW_SHOW) };
                let _ = unsafe { SetForegroundWindow(existing) };
            }
        }
    }
}

/// 当前进程用户的 SID 字符串（`S-1-5-21-…`）。拿不到就 `None`。
pub(crate) fn current_user_sid_string() -> Option<String> {
    focusflow_core::instance_lock::current_user_sid_string()
}
