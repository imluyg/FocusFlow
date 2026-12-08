//! 自动粘贴 / 还焦点（从 `clipboard_popup.rs` 抽出，逻辑未改）。
//!
//! 复制完成后把焦点还给原窗口再 `SendInput` 一次 Ctrl+V：先判能不能粘（目标、是不是自己、
//! 配置与门禁），再按 `RESTORE_TICK_MS` 分几拍还焦点，最后一拍把失败原因留给「下次打开」说。
use super::*;

/// 自动粘贴被拒绝、窗口留在原地时那句状态。`why` 来自 `autopaste_gate`。
pub(super) fn kept_message(why: &str) -> String {
    match why {
        "没有可粘贴的目标窗口" => "已复制 · 没有可粘贴的窗口（Esc 关闭）".to_string(),
        "目标是本程序自己的窗口" => {
            "已复制 · 目标是本程序窗口，未自动粘贴（Ctrl+V 粘贴，Esc 关闭）".to_string()
        }
        other => format!("已复制 · 未自动粘贴：{other}；请按 Ctrl+V"),
    }
}

/// 目标窗口能不能作为粘贴对象。纯函数：三条否决理由各自能被单测点到。
pub(super) fn autopaste_gate(
    has_target: bool,
    is_self: bool,
    foreground_ok: bool,
) -> Result<(), &'static str> {
    if !has_target {
        return Err("没有可粘贴的目标窗口");
    }
    if is_self {
        return Err("目标是本程序自己的窗口");
    }
    if !foreground_ok {
        return Err("焦点没能还给原窗口（前台锁或提权窗口）");
    }
    Ok(())
}

pub(super) fn start_restore(hwnd: HWND, target: HWND, paste: bool) {
    with_state(hwnd, |st| {
        st.restore = Some(RestoreJob {
            target,
            paste,
            ticks_left: RESTORE_MAX_TICKS,
            stray_ticks: 0,
            claim_left: 1,
        });
    });
    unsafe {
        let _ = SetTimer(Some(hwnd), RESTORE_TIMER, RESTORE_TICK_MS, None);
    }
    // 第一跳立刻做：多数机器上隐藏弹窗后前台当场就是目标窗口，不必等 25ms。
    restore_tick(hwnd);
}

pub(super) fn clear_restore(hwnd: HWND) {
    with_state(hwnd, |st| st.restore = None);
    unsafe {
        let _ = KillTimer(Some(hwnd), RESTORE_TIMER);
    }
}

/// 重新打开弹窗时取消还没跑完的任务：否则那一发 Ctrl+V 可能落进搜索框。
pub(super) fn cancel_restore(hwnd: HWND) {
    let pending = with_state(hwnd, |st| st.restore.is_some()).unwrap_or(false);
    if pending {
        clear_restore(hwnd);
        crate::tracing_note("剪贴板自动粘贴被新的弹窗取消");
    }
}

/// 一跳的结论。抽成纯函数：目标没了 / 前台换了 / 该不该继续等，都能脱离窗口句柄单测。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RestoreAction {
    TargetGone,
    ForegroundReady,
    ClaimAndWait,
    GiveUpStray,
    GiveUpTimeout,
    Wait,
    WaitStray,
}

/// 一跳的结论。`can_claim` = 这次还允许硬抢前台：第一跳必须抢一次（正常粘贴
/// 靠它），之后若用户已经点去第三方窗口，就只数 stray、不再每跳硬拽。
pub(super) fn next_restore_action(
    target_alive: bool,
    foreground_is_target: bool,
    foreground_is_self: bool,
    ticks_left: u8,
    stray_ticks: u8,
    can_claim: bool,
) -> RestoreAction {
    if !target_alive {
        return RestoreAction::TargetGone;
    }
    if foreground_is_target {
        return RestoreAction::ForegroundReady;
    }
    if can_claim {
        return RestoreAction::ClaimAndWait;
    }
    if !foreground_is_self && stray_ticks >= RESTORE_MAX_STRAY {
        return RestoreAction::GiveUpStray;
    }
    if ticks_left == 0 {
        return RestoreAction::GiveUpTimeout;
    }
    if foreground_is_self {
        RestoreAction::Wait
    } else {
        RestoreAction::WaitStray
    }
}

/// 一跳：确认目标还活着 → 最小化就还原 → 抢前台 → 前台真的换了才粘贴。
pub(super) fn restore_tick(hwnd: HWND) {
    let Some(job) = with_state(hwnd, |st| st.restore).flatten() else {
        unsafe {
            let _ = KillTimer(Some(hwnd), RESTORE_TIMER);
        }
        return;
    };
    let target_alive = !job.target.0.is_null() && unsafe { IsWindow(Some(job.target)) }.as_bool();
    if target_alive && unsafe { IsIconic(job.target) }.as_bool() {
        unsafe {
            let _ = ShowWindowAsync(job.target, SW_RESTORE);
        }
    }
    let fg = unsafe { GetForegroundWindow() };
    let action = next_restore_action(
        target_alive,
        target_alive && fg == job.target,
        fg == hwnd,
        job.ticks_left,
        job.stray_ticks,
        job.claim_left > 0,
    );
    // 目标已经在前台，但用户的手还按着 Alt/Shift/Win：此刻注入 Ctrl+V，目标收到的是
    // Ctrl+Alt+V / Ctrl+Shift+V —— 那不是"粘贴"。等用户松手再发；一直按住就按失败收场，
    // 松手之后也不许补发（那时用户已经不知道粘贴从哪来）。
    // 用**全局实时**按键状态，不用 `GetKeyState`：后者是"本线程消息队列里读到的状态"，
    // 另一进程刚按下的修饰键在应用线程还没处理到那一条时会读成"没按"，门卫就被绕过去了
    //（实测：按住 Shift 回车，Ctrl+V 仍被注入，目标收到 ctrl+shift+V）。
    let modifiers_held = job.paste
        && unsafe {
            GetAsyncKeyState(0x12) < 0 // VK_MENU
                || GetAsyncKeyState(0x10) < 0 // VK_SHIFT
                || GetAsyncKeyState(0x5B) < 0
                || GetAsyncKeyState(0x5C) < 0
        };
    if modifiers_held && action == RestoreAction::ForegroundReady {
        if job.ticks_left == 0 {
            finish_restore(
                hwnd,
                job,
                Err(
                    "修饰键一直按着（Alt/Shift/Win），没有自动粘贴；内容已在剪贴板，请松手后按 Ctrl+V"
                        .to_string(),
                ),
            );
        } else {
            with_state(hwnd, |st| {
                if let Some(j) = st.restore.as_mut() {
                    j.ticks_left = j.ticks_left.saturating_sub(1);
                    j.stray_ticks = 0;
                    // 目标已经在前台：这次等人的过程中不必再"抢"一次。名额留着的话，
                    // 用户按住修饰键时点去别的窗口，几拍之后反而会被硬拽回目标窗口。
                    j.claim_left = 0;
                }
            });
        }
        return;
    }
    match action {
        RestoreAction::TargetGone => {
            finish_restore(hwnd, job, Err("原窗口已经关闭".to_string()));
        }
        RestoreAction::ClaimAndWait => {
            claim_foreground(job.target);
            with_state(hwnd, |st| {
                if let Some(j) = st.restore.as_mut() {
                    j.claim_left = j.claim_left.saturating_sub(1);
                    j.ticks_left = j.ticks_left.saturating_sub(1);
                }
            });
        }
        RestoreAction::ForegroundReady => {
            if job.paste {
                match send_ctrl_v() {
                    Ok(()) => crate::tracing_note("clip_autopaste ok=true"),
                    Err(e) => {
                        crate::tracing_note(&format!("clip_autopaste ok=false why={e}"));
                        note_restore_issue(
                            "提权窗口拦下了模拟按键；内容已在剪贴板，请按 Ctrl+V".to_string(),
                        );
                    }
                }
            }
            clear_restore(hwnd);
        }
        RestoreAction::GiveUpStray => {
            finish_restore(hwnd, job, Err("前台已经切到别的窗口".to_string()));
        }
        RestoreAction::GiveUpTimeout => {
            let why = if job.paste {
                "没能把焦点还给原窗口（前台锁或提权窗口）；内容已在剪贴板，请按 Ctrl+V".to_string()
            } else {
                "没能把焦点还给原窗口（前台锁或提权窗口）".to_string()
            };
            finish_restore(hwnd, job, Err(why));
        }
        RestoreAction::Wait | RestoreAction::WaitStray => {
            let stray = action == RestoreAction::WaitStray;
            with_state(hwnd, |st| {
                if let Some(j) = st.restore.as_mut() {
                    j.ticks_left = j.ticks_left.saturating_sub(1);
                    j.stray_ticks = if stray {
                        j.stray_ticks.saturating_add(1)
                    } else {
                        0
                    };
                }
            });
        }
    }
}

pub(super) fn finish_restore(hwnd: HWND, job: RestoreJob, outcome: Result<(), String>) {
    if let Err(why) = outcome {
        if job.paste {
            crate::tracing_note(&format!("clip_autopaste ok=false why={why}"));
        } else {
            crate::tracing_note(&format!("剪贴板弹窗关闭后没能把焦点还给原窗口：{why}"));
        }
        note_restore_issue(why);
    }
    clear_restore(hwnd);
}

pub(super) fn note_restore_issue(msg: String) {
    if let Ok(mut slot) = LAST_RESTORE_ISSUE.lock() {
        *slot = Some(msg);
    }
}

pub(super) fn take_restore_issue() -> Option<String> {
    LAST_RESTORE_ISSUE
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
}

/// 往当前前台窗口注入一次 Ctrl+V。返回值是"插入了几个事件"，被 UIPI 拦下时是 0。
pub(super) fn send_ctrl_v() -> Result<(), String> {
    fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if up {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS(0)
                    },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }
    let inputs = [
        key(VK_CONTROL, false),
        key(VK_V, false),
        key(VK_V, true),
        key(VK_CONTROL, true),
    ];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(format!(
            "SendInput 只插入 {sent}/{} 个事件（提权窗口或 UIPI 拦截）",
            inputs.len()
        ));
    }
    Ok(())
}
