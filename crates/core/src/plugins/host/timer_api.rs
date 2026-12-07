//! 定时器 / 事件订阅那几格（`every` `after` `on` `off` `cancel` `timers`）的装配
//! （从 `plugins/host/mod.rs` 抽出，逻辑未改）。
//!
//! Rust 这头只管排程（`__ff_arm`/`__ff_cancel`，装完就摘），回调留在插件自己的
//! `_ff_timers[handle]` —— `mlua::Function` 不是 `Send`，排程表却要活在进程级登记里。
//! 类型检查放在 Lua 那一层是有意的：错的写法要指着**那一个参数**说话。

use std::sync::Arc;

use mlua::{Lua, Table};

use super::api_gate::CLIPBOARD_MIN_PLUGIN_API;

/// 把 `focusflow.every` / `after` / `cancel` / `on` / `off` 装进这张表（方案 3.6）。
///
/// Rust 这一头只管**排程**（`__ff_arm` / `__ff_cancel`，两个内部名字装完就摘掉），
/// 回调函数留在插件自己 Lua 里那一格 `_ff_timers[handle]` —— `mlua::Function` 不是 `Send`，
/// 而排程表要活在进程级那一份登记里（`plugin_timers`），两边只能这么分。
///
/// 类型检查放在 Lua 那一层是有意的：`every(5, "print")` 这种写法要被拒 in place，
/// 并指着**那一个参数**说话；交给 Rust 只能报"第二参数读不出函数"。
///
/// `allow_clipboard_events`：`on("clipboard")` 收到的载荷是每次复制的原文 —— 那是
/// **读**那一侧的能力，必须与 `focusflow.clipboard` 同一道版本闸（见
/// [`CLIPBOARD_MIN_PLUGIN_API`]）。`PLUGIN_API <= 1` 的存量插件走 `GateMode::Free`，
/// 权限闸根本不装，光摘掉 `clipboard` 表挡不住这条订阅。
pub fn install_timer_api(
    lua: &Lua,
    host: &Table,
    owner: &str,
    allow_clipboard_events: bool,
) -> mlua::Result<()> {
    install_timer_api_with_board(
        lua,
        host,
        crate::plugins::plugin_timers::board_for(owner),
        allow_clipboard_events,
    )
}

/// 同 [`install_timer_api`]，但排程表由调用方交进来。
///
/// 重载路径要用这一条：新实例先把回调排进一份**尚未登记**的空表，脚本与 `init()`
/// 都跑成功之后才 publish 进名册 —— 失败时名册上那份旧表一个字都不动，
/// 旧实例的定时器与事件照常到期（见 [`crate::plugins::plugin_timers::publish`]）。
pub fn install_timer_api_with_board(
    lua: &Lua,
    host: &Table,
    board: Arc<std::sync::Mutex<crate::plugins::plugin_timers::Board>>,
    allow_clipboard_events: bool,
) -> mlua::Result<()> {
    use crate::plugins::plugin_timers::Kind;
    let for_arm = Arc::clone(&board);
    let arm = lua.create_function(move |_lua, (kind, secs): (String, i64)| {
        if kind == "clipboard" && !allow_clipboard_events {
            return Ok((
                0u64,
                Some(format!(
                    "剪贴板事件要 PLUGIN_API >= {CLIPBOARD_MIN_PLUGIN_API}（这一份声明的是更低的一版）：\
                     收事件与主动读是同一格隐私能力，版本闸一起管"
                )),
            ));
        }
        let kind = match kind.as_str() {
            "every" => Kind::Every,
            "after" => Kind::After,
            "tick" => Kind::Tick,
            "day_change" => Kind::DayChange,
            "app_change" => Kind::AppChange,
            "clipboard" => Kind::Clipboard,
            other => {
                let known = if allow_clipboard_events {
                    "every / after / tick / day_change / app_change / clipboard"
                } else {
                    "every / after / tick / day_change / app_change"
                };
                return Ok((
                    0u64,
                    Some(format!("认不得的定时器类型「{other}」：可写 {known}")),
                ));
            }
        };
        if secs < 0 {
            return Ok((0u64, Some(format!("定时器的秒数不许是负数（收到 {secs}）"))));
        }
        let mut guard = for_arm.lock().unwrap_or_else(|e| e.into_inner());
        match guard.arm(kind, secs as u64, std::time::Instant::now()) {
            Ok(handle) => Ok((handle, None)),
            Err(why) => Ok((0u64, Some(why))),
        }
    })?;
    let for_cancel = Arc::clone(&board);
    let cancel = lua.create_function(move |_lua, handle: u64| {
        let mut guard = for_cancel.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard.cancel(handle))
    })?;
    host.set("__ff_arm", arm)?;
    host.set("__ff_cancel", cancel)?;
    // 计数那一格给插件页与用例读：`focusflow.timers()` 说"我还挂着几格"
    let for_count = Arc::clone(&board);
    let count = lua.create_function(move |_lua, ()| {
        Ok(for_count.lock().unwrap_or_else(|e| e.into_inner()).len())
    })?;
    host.set("timers", count)?;

    lua.load(
        r#"
        local arm = focusflow.__ff_arm
        local cancel = focusflow.__ff_cancel
        _ff_timers = {}
        local function one(kind, secs, fn, verb)
          if type(fn) ~= "function" then
            error(verb .. " 的第二参数要写函数（这里收到的是 " .. type(fn) .. "）", 0)
          end
          local h, why = arm(kind, secs)
          if why then error(verb .. " 没排上：" .. why, 0) end
          _ff_timers[h] = fn
          return h
        end
        focusflow.every = function(sec, fn) return one("every", sec, fn, "focusflow.every(sec, fn)") end
        focusflow.after = function(sec, fn) return one("after", sec, fn, "focusflow.after(sec, fn)") end
        focusflow.on = function(name, fn)
          local kind = (name == "tick" and "tick")
            or (name == "day_change" and "day_change")
            or (name == "app_change" and "app_change")
            or (name == "clipboard" and "clipboard")
          if not kind then
            error("focusflow.on 这一版只认 tick / day_change / app_change / clipboard（收到「" .. tostring(name) .. "」）", 0)
          end
          return one(kind, 0, fn, "focusflow.on(event, fn)")
        end
        local function drop(h)
          if type(h) ~= "number" then
            error("取消要交回排期时拿到的那个句柄（收到 " .. type(h) .. "）", 0)
          end
          local ok = cancel(h)
          _ff_timers[h] = nil
          return ok
        end
        focusflow.cancel = drop
        focusflow.off = drop
        focusflow.__ff_arm, focusflow.__ff_cancel = nil, nil
        "#,
    )
    .set_name("focusflow-timers")
    .exec()?;
    Ok(())
}
