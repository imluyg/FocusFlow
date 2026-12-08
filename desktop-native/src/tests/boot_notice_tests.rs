use super::*;

fn say(tag: &str) -> Option<String> {
    Some(tag.to_string())
}

/// 优先级整条逐格走一遍：每一句都要能在"上面都没话"时顶上，也要能在"上面有话"时让位。
/// 只断言头尾两格的写法照不出中间换位（把两个参数对调，它照样绿）。
#[test]
fn the_boot_line_says_only_the_most_urgent_thing() {
    let all = || {
        (
            say("搬不成"),
            say("配置没读出来"),
            say("数据目录回落"),
            say("两处采集"),
            say("搬完了"),
            say("热键没注册上"),
            say("日志文件建不出来"),
        )
    };
    let (a, b, c, d, e, f, g) = all();
    assert_eq!(
        boot_notice(
            a.clone(),
            b.clone(),
            c.clone(),
            d.clone(),
            e.clone(),
            f.clone(),
            g.clone()
        ),
        a
    );
    assert_eq!(
        boot_notice(
            None,
            b.clone(),
            c.clone(),
            d.clone(),
            e.clone(),
            f.clone(),
            g.clone()
        ),
        b
    );
    assert_eq!(
        boot_notice(
            None,
            None,
            c.clone(),
            d.clone(),
            e.clone(),
            f.clone(),
            g.clone()
        ),
        c
    );
    assert_eq!(
        boot_notice(None, None, None, d.clone(), e.clone(), f.clone(), g.clone()),
        d
    );
    assert_eq!(
        boot_notice(None, None, None, None, e.clone(), f.clone(), g.clone()),
        e
    );
    assert_eq!(
        boot_notice(None, None, None, None, None, f.clone(), g.clone()),
        f,
        "前面都没话时说得出「热键没注册上」，也不许被最后那格挤掉"
    );
    assert_eq!(
        boot_notice(None, None, None, None, None, None, g.clone()),
        g,
        "文件日志那一层没建成必须被念出来：之前 core 存了这件事、全仓却一个读点都没有"
    );
    assert_eq!(
        boot_notice(None, None, None, None, None, None, None),
        None,
        "一切正常时这一格该是空的"
    );
}

/// 接线腿：那两句降级得真的走进这一格。纯函数排好位而调用方不喂，屏上依旧零信号 ——
/// 这条缺陷的形状正是"日志里说了，屏上没说"，所以钉的是调用形态而不是函数名。
#[test]
fn the_boot_line_is_fed_both_silent_degradations() {
    // O1.1：调用点随 `App::new` 搬到了 `app_paint.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    // 钉"调用形态"而不是函数名：光找 `boot_notice(` 会先撞上那句 `fn boot_notice(`
    // 的定义，把定义自身的参数表当成调用点读一遍（假红）。
    let call = ["= ", "boot_notice", "("].concat();
    let at = prod
        .find(call.as_str())
        .expect("生产代码里没有启动状态行的调用点");
    // 只看这一处调用的参数区：整文件 contains 会让别处同名的词顶班。
    // 按字符取窗口，不按字节 —— 这一段里全是中文，`&prod[at..at + 900]` 会切进
    // 一个汉字的中间直接 panic（本机第一次跑就这样红在自己身上）。
    let args: String = prod[at..].chars().take(1200).collect();
    for needle in [
        ["corrupt_note", "()"].concat(),
        ["data_home_fallback_notice", "()"].concat(),
        // 文件日志那一层没建成：core 存了这件事，读点以前随旧前端一起删了（注释还写着
        // "由启动报告带出来"，屏上却一个字不说）。这条针钉的是**调用点真把它喂进来**。
        ["logger", "::file_log_failure()"].concat(),
    ] {
        assert!(
            args.contains(needle.as_str()),
            "启动状态行没把这句降级喂进去（缺 {needle}）"
        );
    }
}
