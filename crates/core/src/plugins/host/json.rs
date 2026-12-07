//! `state.json` 的 Lua ↔ JSON 适配（从 `plugins/host/mod.rs` 抽出，逻辑未改）。
//!
//! 两条硬约束写在常量上：嵌套层数与单层条目数。自引用的表（`t.self = t`）会打穿线程栈，
//! 而 release 是 abort + 无控制台，用户看到的就是「插件一存东西程序就没了」。

use mlua::Lua;

/// 一次转换最多往下走几层（与控件解析 `MAX_WIDGET_DEPTH` 同一族防护）。
///
/// 为什么必须有：`local t = {}; t.self = t` 是自引用的表，无界递归会打穿线程栈 ——
/// 栈溢出是 SIGSEGV，不走 panic hook，release 又是 abort + 无控制台，
/// 用户看到的是"插件一存东西程序就没了"。
const MAX_STORE_DEPTH: u32 = 8;

/// 一层里最多转换多少个条目（配额最终兜住总量，这里防的是一次转换把内存吃掉）。
const MAX_STORE_ITEMS: usize = 4000;

/// Lua 值 → JSON 值。转不动的东西交 `Err` 并说清是哪一个，不许折成 `null`。
///
/// 表的两种形状按 Lua 自己的样子分：键正好是 `1..n` 的整数才是数组，其余当对象。
/// 反过来说也成立 —— 读回来时数组是 `{1,2,3}`、对象是 `{a=1}`，插件不需要猜。
pub(super) fn lua_to_json(value: mlua::Value, depth: u32) -> Result<serde_json::Value, String> {
    use serde_json::Value as J;
    if depth > MAX_STORE_DEPTH {
        return Err(format!(
            "存储的值嵌套超过 {MAX_STORE_DEPTH} 层，本次没有写入：state.json 是给设置项用的，\
             不是记录库（要存很多条请换地方）"
        ));
    }
    match value {
        mlua::Value::Nil => Err("存储不许写 nil：要删掉一个键请调 store.delete(key)".to_string()),
        mlua::Value::Boolean(b) => Ok(J::Bool(b)),
        mlua::Value::Integer(n) => Ok(J::from(n)),
        mlua::Value::Number(f) => {
            if f.is_finite() {
                Ok(J::from(f))
            } else {
                // JSON 里没有 NaN / inf；写成 null 会让下一次读回来变成一个说不清的假值
                Err(format!("存储不许写非有限的数（{f}）"))
            }
        }
        mlua::Value::String(s) => Ok(J::String(s.to_string_lossy())),
        mlua::Value::Table(t) => {
            let mut entries: Vec<(mlua::Value, mlua::Value)> = Vec::new();
            for kv in t.pairs::<mlua::Value, mlua::Value>() {
                let (k, v) = kv.map_err(|e| format!("表读不动：{e}"))?;
                entries.push((k, v));
                if entries.len() > MAX_STORE_ITEMS {
                    return Err(format!("一层里超过 {MAX_STORE_ITEMS} 个条目，本次没有写入"));
                }
            }
            let n = entries.len();
            let is_array = n > 0
                && entries.iter().enumerate().all(|(i, (k, _))| match k {
                    mlua::Value::Integer(x) => *x == (i as i64) + 1,
                    _ => false,
                });
            if is_array {
                let mut out = Vec::with_capacity(n);
                for (_, v) in entries {
                    out.push(lua_to_json(v, depth + 1)?);
                }
                Ok(J::Array(out))
            } else {
                let mut map = serde_json::Map::new();
                for (k, v) in entries {
                    let key = match k {
                        mlua::Value::String(s) => s.to_string_lossy(),
                        mlua::Value::Integer(n) => n.to_string(),
                        mlua::Value::Number(f) => f.to_string(),
                        mlua::Value::Boolean(b) => b.to_string(),
                        _ => return Err("存储的键名只能是字符串或数".to_string()),
                    };
                    map.insert(key, lua_to_json(v, depth + 1)?);
                }
                Ok(J::Object(map))
            }
        }
        mlua::Value::Function(_) => Err("存储不许写函数（函数不会被序列化）".to_string()),
        // 兜住其余一切"落不了盘的东西"：userdata、协程、错误对象，以及 mlua 里那个
        // 说不清的 `Other`。逐条列会漏变体（编译器只在这条 match 上穷尽），
        // 而漏出去的那一支就是"写进去了一个说不清的值"。
        _ => Err("存储只收字符串、数、布尔与表；这一样落不了盘".to_string()),
    }
}

/// JSON 值 → Lua 值。
pub(super) fn json_to_lua(lua: &Lua, value: &serde_json::Value) -> mlua::Result<mlua::Value> {
    use serde_json::Value as J;
    Ok(match value {
        J::Null => mlua::Value::Nil,
        J::Bool(b) => mlua::Value::Boolean(*b),
        J::Number(n) => match n.as_i64() {
            Some(i) => mlua::Value::Integer(i),
            None => mlua::Value::Number(n.as_f64().unwrap_or(0.0)),
        },
        J::String(s) => mlua::Value::String(lua.create_string(s)?),
        J::Array(items) => {
            let t = lua.create_table()?;
            for (i, item) in items.iter().enumerate() {
                t.set(i + 1, json_to_lua(lua, item)?)?;
            }
            mlua::Value::Table(t)
        }
        J::Object(map) => {
            let t = lua.create_table()?;
            for (k, v) in map {
                t.set(k.as_str(), json_to_lua(lua, v)?)?;
            }
            mlua::Value::Table(t)
        }
    })
}
