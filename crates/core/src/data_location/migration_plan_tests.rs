use super::*;

/// 把配置里的 `[paths] data_home` 原文展开成"应当生效的那个目录"。
fn configured_of(app: &Path, raw: &str) -> PathBuf {
    expand_data_home(raw, app)
}

/// 目标目录这次没生效（回落到程序目录）时，绝不能清掉迁移标记。
///
/// 旧实现只看 `data_migrate_from == 实际生效的 data_home`：而 `resolve_data_home`
/// 在建不出目标时（USB/网络盘开机还没就绪是最常见的一种，而"改数据目录"的人多半
/// 正是为了把数据放到那种盘上）回落到程序目录，旧目录在此刻**也**就是程序目录，
/// 于是这一对撞成相同 → 清标记 → "这次没搬成"变成"永远不再搬"：全部历史留在旧目录，
/// 盘挂上之后新目录从今天起开始攒第二份，两边越差越远。
#[test]
fn a_target_that_never_took_effect_keeps_the_marker() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("plan_fallback");
    // 夹具：目标建不出来（路径中间是个普通文件）⇒ 本进程回落到程序目录
    let blocker = app.path().join("not_a_dir");
    std::fs::write(&blocker, "x").unwrap();
    let wanted = configured_of(app.path(), &blocker.join("FocusData").to_string_lossy());
    let resolved = app.path().to_path_buf();

    // 前提：这正是旧代码会误判成"半写状态"的那一对 —— 旧目录与生效目录是同一个
    let from = resolved.clone();
    assert_eq!(
        from, resolved,
        "夹具的前提就是旧代码那一对相等，否则这条照不出回归"
    );
    let plan = plan_migration(
        &from.to_string_lossy(),
        &wanted.to_string_lossy(),
        app.path(),
        &resolved,
    );
    match &plan {
        MigrationPlan::RetryLater {
            configured,
            problem,
        } => {
            assert_eq!(
                configured, &wanted,
                "话要说清是**哪个**目标没到，不是回落后那个"
            );
            assert!(
                problem.contains("没能生效"),
                "文案该说清为什么不动手: {problem}"
            );
            assert!(
                problem.contains("标记保留"),
                "要说清下次启动会重试: {problem}"
            );
        }
        _ => panic!("目标没生效时必须留着标记重试，不该清标记、也不该删源: {plan:?}"),
    }
}

/// 反向腿：三种"目标确实生效"的写法都不许被误判成没生效。
///
/// 这一半才是这条修改真正的风险 —— 误判会让用户每次启动都搬不成、还永远看不到原因。
#[test]
fn a_target_that_did_take_effect_is_never_called_a_fallback() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("plan_ok");
    let target = paths::test_app_dir("plan_ok_target");
    let from = app.path().to_path_buf();

    // ① 绝对路径、盘也真的建出来了：正常搬运
    let raw = target.path().to_string_lossy().to_string();
    let plan = plan_migration(
        &from.to_string_lossy(),
        &raw,
        app.path(),
        &configured_of(app.path(), &raw),
    );
    assert!(
        matches!(plan, MigrationPlan::Migrate { .. }),
        "目标生效时该搬运: {plan:?}"
    );

    // ② 同一个目录多写一个尾随分隔符（用户在配置里手打路径的常态）
    let spelled = format!("{raw}{}", std::path::MAIN_SEPARATOR);
    let plan = plan_migration(
        &from.to_string_lossy(),
        &spelled,
        app.path(),
        &configured_of(app.path(), &raw),
    );
    assert!(
        !matches!(plan, MigrationPlan::RetryLater { .. }),
        "同一个目录的另一种写法不该被判成没生效: {plan:?}"
    );

    // ③ 相对写法：按程序目录展开后与生效目录一致
    let rel_home = app.path().join("MyData");
    std::fs::create_dir_all(&rel_home).unwrap();
    let plan = plan_migration(&from.to_string_lossy(), "MyData", app.path(), &rel_home);
    assert!(
        !matches!(plan, MigrationPlan::RetryLater { .. }),
        "相对形式的 data_home 不该被判成没生效: {plan:?}"
    );
}

/// 半写状态（写了 `data_migrate_from`、`data_home` 还是旧目录）必须仍走"清掉标记"，
/// 这是 `change_data_dir` 刻意先写标记再写新目录时所依赖的那一支。
#[test]
fn the_half_written_state_still_clears_the_marker() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("plan_half");
    let plan = plan_migration(
        &app.path().to_string_lossy(),
        &app.path().to_string_lossy(),
        app.path(),
        app.path(),
    );
    assert!(
        matches!(plan, MigrationPlan::ClearMarker),
        "data_home 与标记都指旧目录 = 半写状态，该清标记: {plan:?}"
    );

    // 配置里根本没写 data_home（便携包的默认布局）时也照旧走原来的两条分支
    let plan2 = plan_migration(&app.path().to_string_lossy(), "", app.path(), app.path());
    assert!(matches!(plan2, MigrationPlan::ClearMarker), "{plan2:?}");

    // 同一目录换一种大小写写法（Windows 不区分大小写）也要清标记：
    // 字节比较会把它放去 Migrate，最后交回一份「搬了 0 个文件、旧目录已清空」的回执。
    let mut spelled = app.path().to_string_lossy().to_string();
    let first = spelled.chars().next().unwrap_or('?');
    if first.is_ascii_alphabetic() {
        let flipped = if first.is_ascii_uppercase() {
            first.to_ascii_lowercase()
        } else {
            first.to_ascii_uppercase()
        };
        spelled.replace_range(0..1, &flipped.to_string());
        let plan3 = plan_migration(
            &spelled,
            &app.path().to_string_lossy(),
            app.path(),
            app.path(),
        );
        assert!(
            matches!(plan3, MigrationPlan::ClearMarker),
            "同一目录的大小写写法该清标记: {plan3:?}"
        );
    }
}
