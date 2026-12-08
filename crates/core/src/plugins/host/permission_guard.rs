//! 权限闸的装配（从 `plugins/host/mod.rs` 抽出，逻辑未改）。
//!
//! 给每个**需要权限的**名字换一层 Lua 壳：壳先问 Rust 那头的 `Gate`，被拒就 `error()` 把原因
//! 原样抛出去（走既有的「插件报了什么」那条路，不新增一种沉默），放行才 `return f(...)`。
//! 壳写在 Lua 是因为 `...` 的转发在 Rust 侧会改变插件看到的形状；判定逻辑一行都不留在 Lua。

use std::sync::Arc;

use mlua::{Lua, Table};

/// 给这一张 `focusflow` 装上权限闸（方案 3.7 的"用必声明 + 授权绑权限哈希"落到注册表上）。
///
/// 做法是给每个**需要权限的**名字换一层 Lua 壳：壳先问 Rust 那头的 `Gate`，被拒就 `error()`
/// 把原因原样抛出去（方案 9.1 定的就是"API 失败时抛错"，而抛出来的这句会走既有的
/// 「插件报了什么」那条路进插件页 —— 不新增一种沉默），放行才 `return f(...)`。
///
/// 为什么壳写在 Lua 而不是 Rust：`...` 的**转发**在 Rust 侧要么逐个已知元数、要么把返回值
/// 重新拼一遍，两种都会改变插件看到的形状（本仓为"多一个返回值"专门写过注释）。
/// 判定逻辑一行都不留在 Lua —— 那里只剩"问一次、转一次"，`permissions.rs` 因此不出现
/// 任何 mlua 类型（方案 3.4 那条判据在权限这一族的照法，`guard_ships_the_decision_not_the_wording`
/// 钉着）。
///
/// 交回装了壳的名字清单：调用方与用例都要能核对"该拦的真的拦了"，而不是只信函数跑完了。
///
/// **前提**：必须在 [`super::register_host_api`] 之后调用，且 `host` 就是它返回的那张表 ——
/// 那段 Lua 读的是全局 `focusflow`，而全局与这张表是同一个对象（注册那一步末尾设的）。
pub fn install_permission_guard(
    lua: &Lua,
    host: &Table,
    gate: Arc<crate::plugins::permissions::Gate>,
    names: &[&'static str],
    store_verbs: &[&'static str],
    clipboard_verbs: &[&'static str],
) -> mlua::Result<Vec<String>> {
    let check = lua.create_function(move |_lua, (api, verb): (String, Option<String>)| {
        let perm = crate::plugins::permissions::required_for(&api, verb.as_deref());
        let verdict = match perm {
            // 名单里登记了、这里读不出权限 = 两份清单分家了，宁可放行也不许把话说到别处去
            None => (true, String::new()),
            Some(p) => match gate.check(&api, p) {
                Ok(()) => (true, String::new()),
                Err(why) => (false, why),
            },
        };
        if !verdict.0 {
            tracing::warn!("{}", verdict.1);
        }
        Ok(verdict)
    })?;
    // 这个名字只在装壳这一段里活着，装完摘掉：留着就是给插件一个能自己问闸的口子
    host.set("__permission_guard", check)?;

    // 名单由调用方给（Rust 侧那份 `EXTENSION_API_NAMES` 与权限表同源），Lua 这段只认它交给的名字
    let mut name_array = Vec::new();
    for n in names {
        name_array.push((*n).to_string());
    }
    let mut verb_array = Vec::new();
    for v in store_verbs {
        verb_array.push((*v).to_string());
    }
    let mut clip_array = Vec::new();
    for v in clipboard_verbs {
        clip_array.push((*v).to_string());
    }
    host.set("__guard_names", name_array)?;
    host.set("__guard_verbs", verb_array)?;
    host.set("__guard_clip_verbs", clip_array)?;
    let wrapped: Vec<String> = lua
        .load(
            r#"
            local guard = focusflow.__permission_guard
            local names = focusflow.__guard_names
            local verbs = focusflow.__guard_verbs
            local clip_verbs = focusflow.__guard_clip_verbs
            focusflow.__permission_guard = nil
            focusflow.__guard_names, focusflow.__guard_verbs = nil, nil
            focusflow.__guard_clip_verbs = nil
            local out = {}
            local function wrap(box, key, label)
              local f = box[key]
              if type(f) ~= "function" then return end
              box[key] = function(...)
                local ok, why = guard(label.name, label.verb)
                if not ok then error(why, 0) end
                return f(...)
              end
              out[#out + 1] = (label.verb and (label.name .. "." .. label.verb)) or label.name
            end
            -- on 这一格特殊：权限按**事件名**分（app_change 要 events.app，tick / day_change
            -- 要 timer），所以不能按"整格一个名字"包，得把第一个参数一起交给闸去判。
            local function wrap_event(key, need_verb)
              local f = focusflow[key]
              if type(f) ~= "function" then return end
              focusflow[key] = function(name, ...)
                local ok, why = guard(key, tostring(name))
                if not ok then error(why, 0) end
                return f(name, ...)
              end
              out[#out + 1] = need_verb
            end
            for _, n in ipairs(names) do
              if n == "on" then
                wrap_event("on", "on(event)")
              else
                wrap(focusflow, n, { name = n })
              end
            end
            if type(focusflow.store) == "table" then
              for _, v in ipairs(verbs) do wrap(focusflow.store, v, { name = "store", verb = v }) end
            end
            if type(focusflow.clipboard) == "table" then
              -- 权限动词（read/write）与 API 键名（read_text/write_text）不是同一个词：
              -- 闸按权限名记账，包壳得落到真正的函数名上。
              local clip_keys = { read = "read_text", write = "write_text" }
              for _, v in ipairs(clip_verbs) do
                wrap(focusflow.clipboard, clip_keys[v] or v, { name = "clipboard", verb = v })
              end
            end
            return out
            "#,
        )
        .eval()?;
    Ok(wrapped)
}
