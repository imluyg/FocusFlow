#![allow(unused_imports)]

use super::super::*;
use super::support::*;

/// 死循环必须被指令数上限打断，且沙箱里不能留着"换个线程躲开 hook"的出口。
///
/// 实测（去掉本修复前）：同样规模的主线程循环被 hook 中断，而包进
/// `coroutine.create` 就一路跑完不报错 —— Lua 的 hook 是 per-thread 的。
/// 用有界循环而不是 `while true`：绕过成立时测试会自己跑完，不会挂住 CI。
#[test]
fn instruction_limit_cannot_be_escaped_by_coroutines() {
    let lua = PluginManager::create_sandboxed_lua().unwrap();
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(1_000),
        |_lua, _dbg| -> mlua::Result<VmState> {
            Err(mlua::Error::RuntimeError("超出指令数上限".into()))
        },
    );

    let err = lua
        .load("local n = 0 for i = 1, 200000 do n = n + i end")
        .exec()
        .expect_err("主线程死循环必须被 hook 中断");
    assert!(err.to_string().contains("指令数上限"), "{err}");

    assert!(
        lua.globals()
            .get::<mlua::Value>("coroutine")
            .unwrap()
            .is_nil(),
        "协程是唯一能把指令计数搬走的入口，必须整体不可用"
    );
    let escaped = lua
        .load(
            "coroutine.resume(coroutine.create(function() \
             local n = 0 for i = 1, 200000 do n = n + i end end))",
        )
        .exec();
    assert!(
        escaped.is_err(),
        "协程入口被移除后这段要立刻报错，而不是安静跑完"
    );
}

/// 沙箱必须让 io/package 库不可用、os 高危函数被移除，
/// 同时保留 os.date 等插件在用的安全函数。
#[test]
fn sandboxed_lua_blocks_dangerous_stdlib() {
    let lua = PluginManager::create_sandboxed_lua().unwrap();
    // io/package 库整体不可用
    assert!(lua.globals().get::<mlua::Value>("io").unwrap().is_nil());
    assert!(lua
        .globals()
        .get::<mlua::Value>("package")
        .unwrap()
        .is_nil());
    // os 高危函数已移除
    for name in ["execute", "exit", "getenv", "remove", "rename", "tmpname"] {
        let v: mlua::Value = lua.load(format!("return os.{name}")).eval().unwrap();
        assert!(v.is_nil(), "os.{name} 应为 nil");
    }
    // base 库 mlua 会无条件打开（白名单里没有 BASE 也挡不住），能落盘的两个
    // 入口只能按名字摘掉；协程与 require 则整体不在白名单内
    for name in ["dofile", "loadfile", "coroutine", "require"] {
        let v: mlua::Value = lua.globals().get(name).unwrap();
        assert!(v.is_nil(), "{name} 应为 nil");
    }
    // 插件在用的安全函数仍在
    for expr in [
        "return os.date",
        "return os.time",
        "return os.clock",
        "return string.format",
        "return math.floor",
    ] {
        lua.load(expr).exec().unwrap();
    }
    // 运行时兜底：io.open 即便被伪造调用也应报"未定义"
    let err = lua.load("return io.open('C:/x.txt','w')").exec();
    let Err(err) = err else {
        panic!("io 不可用时必须报错");
    };
    assert!(err.to_string().contains("io"));
}

#[test]
fn sandboxed_lua_cannot_require_a_real_module() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("sandbox_require");
    let module = tmp.path().join("probe_module.lua");
    std::fs::write(&module, "return { value = 42 }\n").unwrap();
    let lua = PluginManager::create_sandboxed_lua().unwrap();
    let script = format!(
        "package.path = [[{}]]\nreturn require('probe_module')",
        module.display()
    );
    let loaded = lua.load(&script).eval::<mlua::Value>();
    assert!(
        loaded.is_err(),
        "真实模块就在盘上，旧沙箱会加载成功；本次必须失败: {loaded:?}"
    );
}

/// 指令上限的配置值：笔误的大数按默认处理，不许当成"没有上限"。
///
/// 这条防的是把"防死循环"这道保险用一次配置就关掉：`every_nth_instruction` 的
/// 粒度是"跑满 N 条才查一次钩子"，N 被夹到 42.9 亿时一次 UI 调用永远查不到第二次，
/// `while true do end` 照旧冻住主线程 —— 症状与没有这道保险完全一样，
/// 而插件页上不会有任何异常。
#[test]
fn a_typo_in_instruction_limit_does_not_disable_the_guard() {
    let default = DEFAULT_INSTRUCTION_LIMIT as u32;
    assert_eq!(instruction_budget_from(0), default, "没写/写 0 用默认");
    assert_eq!(
        instruction_budget_from(-1),
        default,
        "负数不能变成 0 次检查"
    );
    assert_eq!(
        instruction_budget_from(5_000_000),
        5_000_000,
        "合理值原样采纳"
    );
    assert_eq!(
        instruction_budget_from(MAX_INSTRUCTION_LIMIT),
        MAX_INSTRUCTION_LIMIT as u32,
        "上边界本身要收（夹的是越界，不是边界）"
    );
    assert_eq!(
        instruction_budget_from(MAX_INSTRUCTION_LIMIT + 1),
        default,
        "越界按笔误回落默认，不能往上夹成 u32::MAX"
    );
    assert_eq!(instruction_budget_from(999_999_999_999), default);
    assert_eq!(
        instruction_budget_from(i64::MAX),
        default,
        "天文数字也不能翻上去"
    );

    // 接线：旧的那句 clamp 不许回来。needle 用拼接 —— 上面那个函数的**注释里
    // 就写着这串原文**，直接当字面量会先匹配到说明文字，把判据变成自己盯自己。
    // O1.2：`arm_instruction_budget`（`instruction_budget_from` 的唯一用点）已抽到 `core.rs`，生产段拼起来扫。
    let mut src = include_str!("../mod.rs").replace("\r\n", "\n");
    src.truncate(src.find("#[cfg(test)]").expect("测试模块的起点找不到了"));
    src.push_str(&include_str!("../core.rs").replace("\r\n", "\n"));
    let prod = &src[..];
    let old_clamp = format!("clamp(0, {} as i64)", "u32::MAX");
    assert!(
        !prod.contains(old_clamp.as_str()),
        "指令上限又回到「越界就抬到最大」的夹法了"
    );
    assert_eq!(
        prod.match_indices("instruction_budget_from(").count(),
        2,
        "应当是「定义一处 + arm_instruction_budget 用一处」"
    );
}
