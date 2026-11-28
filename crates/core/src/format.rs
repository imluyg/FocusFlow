//! 展示辅助：键鼠分类、数字格式化与导出转义（desktop/desktop 导出/CLI 共用）。
//!
//! 导出转义必须只有一份实现：CLI 与 GUI 曾各自维护一套，CLI 那份漏了转义，
//! 键名里带逗号会让 CSV 串列、带 `<`/`&` 会污染 HTML 报告。

/// 键鼠名 → 分组名（分组统计页的 8 个固定分组）。
pub fn classify_key(key_name: &str) -> &'static str {
    if key_name.starts_with("滚轮") {
        return "滚轮";
    }
    if key_name.starts_with("鼠标") {
        return "鼠标点击";
    }
    // 小键盘：`listener` / `device_stats` 把小键盘各键叫「数字键盘0」「数字键盘回车」…
    // 数字与主键区一样归「数字键」、回车与主「回车」一样归「编辑键」；不认的话
    // 整块小键盘会落进「其他」，而主键区那几颗同义键却在各自分组里。
    if let Some(rest) = key_name.strip_prefix("数字键盘") {
        if rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit() {
            return "数字键";
        }
        if rest == "回车" {
            return "编辑键";
        }
    }
    if matches!(
        key_name,
        "Shift"
            | "左Shift"
            | "右Shift"
            | "Ctrl"
            | "左Ctrl"
            | "右Ctrl"
            | "Alt"
            | "左Alt"
            | "右Alt"
            | "Win"
            | "左Win"
            | "右Win"
            // `listener` 把 VK_RMENU（右 Alt）记成 AltGr（rdev 的 Key::AltGr = 165），
            // 与设备侧的「右Alt」是同一个物理键。不收进来的话它会被分到「其他」。
            | "AltGr"
    ) {
        return "修饰键";
    }
    if key_name.starts_with('F')
        && key_name.len() > 1
        && key_name[1..].chars().all(|c| c.is_ascii_digit())
    {
        return "功能键";
    }
    if key_name.len() == 1 && key_name.chars().next().unwrap().is_ascii_digit() {
        return "数字键";
    }
    if key_name.len() == 1 && key_name.chars().next().unwrap().is_ascii_alphabetic() {
        return "字母键";
    }
    if matches!(
        key_name,
        "空格"
            | "回车"
            | "退格"
            | "Tab"
            | "Esc"
            | "Delete"
            | "Insert"
            | "Home"
            | "End"
            | "PageUp"
            | "PageDown"
            | "↑"
            | "↓"
            | "←"
            | "→"
    ) {
        return "编辑键";
    }
    "其他"
}

/// 键位分组的固定顺序（`classify_key` 的全部可能输出）。
///
/// 这份顺序就是「分组」那一屏的栏位清单：桌面端 `data::rank_break` 按它出行，
/// 所以顺序改了会直接改到屏上（它以前随 WebView 删过一段"没人读"的日子）。
pub const KEY_GROUPS: [&str; 8] = [
    "字母键",
    "数字键",
    "功能键",
    "修饰键",
    "编辑键",
    "鼠标点击",
    "滚轮",
    "其他",
];

/// `KEY_GROUPS` 里属于"鼠标"的那两个分组名。
///
/// 它的读者是桌面端：卡片的"鼠标 vs 键盘"拆分与「分组」那一屏的总次数都从这里取
/// （`desktop-native/src/data.rs::rank_is_mouse` / `rank_break`）。旧前端那边曾各写一遍
/// `"鼠标点击"`/`"滚轮"` 字面量 ⇒ `classify_key` 一改产出名，鼠标那一路就静默拿到 0
/// （键盘＝总数），数字看着完全正常、没有任何用例报错 —— 收成一份就是那次换来的。
pub const MOUSE_GROUPS: [&str; 2] = ["鼠标点击", "滚轮"];

/// 排名比较器：**次数降序，同次数按名字升序**。全仓唯一一份。
///
/// 为什么必须在 core 而不是桌面侧：今天用它的一共三方 —— **CLI 自己的那几个排名与两份
/// 导出器**（`crates/cli/src/main.rs`）、core 的两处榜（`db/queries.rs` 的设备榜与设备详情
/// 那一列）、原生端的五处榜（`desktop-native/src/data.rs` 屏上两份 + `main.rs` 周报那三个
/// Top 榜）。放在 desktop 里 CLI 就够不着，而"同一把尺子抄两个 crate 各写一遍"正是本函数
/// 要防的事 —— 上面模块头记的就是同一族的上一次事故（CLI 与 GUI 各维护一套导出转义，
/// CLI 那套漏了转义）。
///
/// ⚠ 这条守起来过一回、又松过一回：重写原生端时那五处各手写了一遍"次数降序、同分按名字
/// 升序"，core 自己还留着两处，形状一致但一共七份。现在七处都走本函数，两个 crate 各有一条
/// 判据钉住"生产代码里不许再出现手抄的那半截"（`the_core_boards_use_the_one_comparator`
/// 与 `rank_ruler_tests`）。
///
/// 少了"同分按名字"这一半会怎样：这些榜的输入全部来自 `HashMap`，`iter().collect()`
/// 出来的序每进程都不一样（SipHash 随机种子），而 `sort_by` 是稳定排序 —— 它只是把
/// 那份随机原样留在结果里。紧跟在排序后面的是 `truncate` / `take(n)` /
/// `if rank >= N { break }`，于是随机性不止"同分的先后换了"，而是**谁进榜**都换。
/// 屏幕上那次（他真实库 113 个键、第 99~102 名并列 2 次正好被 100 那条线切开）已经
/// 因此修过一遍，导出与 CLI 是漏掉的另一半。
pub fn cmp_rank_desc(
    name_a: &str,
    count_a: &i64,
    name_b: &str,
    count_b: &i64,
) -> std::cmp::Ordering {
    count_b
        .cmp(count_a)
        .then_with(|| name_a.as_bytes().cmp(name_b.as_bytes()))
}

/// 千分位格式化（如 1234567 → "1,234,567"，支持负数）。
///
/// 取绝对值走无符号：`i64::MIN.abs()` 在 debug 下 panic、release 下回绕成它自己
/// （输出会变成 `--9,223,…`）。库里的计数来自旧版导入/恢复文件，坏到 i64::MIN 时
/// 屏上只是读一个数，不该让整个程序 abort（release 是 `panic = "abort"`）。
pub fn fmt_thousands(n: i64) -> String {
    let s = n.unsigned_abs().to_string();
    let mut out = String::new();
    let len = s.len();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

/// 秒 → 「1小时23分」/「45分」/「30秒」。
///
/// 放在 core 是因为同一份时长要在两处念：桌面那份 HTML/CSV 报告与 `focusflow-cli --apps`。
/// 各写一份就会出现"同一屏数据两种说法"（本仓对 `check_years_readable`、`vacuum_line`
/// 走的是同一条路：话只说一遍）。
pub fn fmt_duration(secs: i64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    if h > 0 {
        format!("{h}小时{m}分")
    } else if m > 0 {
        format!("{m}分")
    } else {
        format!("{secs}秒")
    }
}

/// 次数 → 「1.2万」或千分位（`≥10000` 收成一位小数的「万」）。
///
/// 现在只有悬浮窗在「一百万及以上」这一档用它兜底：卡片值格放不下七位数，
/// 而那一栏是 NO_WRAP + CLIP。看板 KPI、看板那句话、两张排行卡与排行页
/// 都直接写千分位全数（[`fmt_thousands`]）。
/// 负数与 `i64::MIN` 不许 panic（`abs` 在那一档会溢出，所以按无符号走）。
pub fn fmt_compact(n: i64) -> String {
    if n.unsigned_abs() >= 10_000 {
        let sign = if n < 0 { "-" } else { "" };
        let v = (n as f64).abs() / 10_000.0;
        return format!("{sign}{v:.1}万");
    }
    fmt_thousands(n)
}

/// 秒 → 紧凑时长：`≥1h` 用「3.2h」，`≥1m` 用「42m」，`<1m` 用「<1m」。
///
/// 与 [`fmt_duration`] 是**两把不同的尺子**，不是一个的两种写法：那一把给报表与命令行念
/// 「1小时23分」，这一把给 KPI 那一格念「3.2h」（一格放不下一句中文时长）。
/// 分两处定义而不是一处派生另一处，是因为它们的舍入方向本来就不同
/// （「1小时23分」要的是分解，「3.2h」要的是一位小数）。
///
/// 不足一分钟必须念「<1m」而不是「0m」：同一屏上按键数写着 40 次而活跃时长写着 0m，
/// 读到的第一反应是"这时长没统计上"，而它其实只是一段不到一分钟的活动。
pub fn fmt_compact_duration(secs: i64) -> String {
    if secs >= 3600 {
        return format!("{:.1}h", secs as f64 / 3600.0);
    }
    if secs >= 60 {
        return format!("{}m", secs / 60);
    }
    if secs > 0 {
        return "<1m".to_string();
    }
    "0m".to_string()
}

/// CSV 字段转义：含逗号/引号/换行时加引号并将内部引号双写；
/// `=`/`+`/`-`/`@`/Tab/CR/LF 开头加前导单引号，防止 Excel 公式注入。
///
/// 键名来自旧版导入数据与恢复文件，不是可信内部常量，必须转义后再落盘。
///
/// `-`、`\t`、CR 与 LF 都在 OWASP 列出的公式前缀里。对本项目 `-` 尤其不是理论风险：
/// 减号键本身就叫 `-`，`-=~` 这类组合键名会以 `-` 开头，Excel 会按公式求值
/// （如 `-2+3` → 计算结果，`=cmd()|certutil` 之类可执行外部命令）。LF 那一条不能
/// 靠"反正整格会加引号"兜住：引号是 CSV 语法，Excel 打开后仍会把换行后的 `=` 当公式。
pub fn csv_field(s: &str) -> String {
    let escaped = if matches!(
        s.chars().next(),
        Some('=' | '+' | '-' | '@' | '\t' | '\r' | '\n')
    ) {
        format!("'{s}")
    } else {
        s.to_string()
    };
    if escaped.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", escaped.replace('"', "\"\""))
    } else {
        escaped
    }
}

/// HTML 文本/属性转义（含单引号：属性值可能用单引号包裹）。
pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 排名比较器：次数降序 + **同分按名字升序**，而且结果不许依赖输入顺序。
    ///
    /// 这条要钉的是这样一类事故：榜的输入是 `HashMap`，排序只比次数，而排序后面就跟着
    /// 截断 —— 屏幕上（旧桌面端那一屏：真实库第 99~102 名并列被 100 那条线切开）、
    /// 桌面导出、CLI，同一个形状一共栽过三回。所以断言写成
    /// "把输入倒过来喂，取出的榜必须逐位相同"，而不是"看起来有序"。
    #[test]
    fn rank_comparator_is_total_and_independent_of_input_order() {
        const TIED: [&str; 12] = [
            "k00", "k01", "k02", "k03", "k04", "k05", "k06", "k07", "k08", "k09", "k10", "k11",
        ];
        let build = |reverse: bool| -> Vec<(String, i64)> {
            let mut v: Vec<(String, i64)> = vec![("zzz-big".to_string(), 90)];
            for n in TIED {
                v.push((n.to_string(), 10));
            }
            if reverse {
                v.reverse();
            }
            v
        };
        let rank8 = |v: &mut Vec<(String, i64)>| -> Vec<String> {
            v.sort_by(|a, b| cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));
            v.iter().take(8).map(|(k, _)| k.clone()).collect()
        };

        let mut fwd = build(false);
        let mut rev = build(true);
        let (a, b) = (rank8(&mut fwd), rank8(&mut rev));
        assert_eq!(a, b, "同一份数据换个输入序就换榜 ⇒ 截断出来的是随机的");
        assert_eq!(a[0], "zzz-big", "次数降序这一半不能丢");
        assert_eq!(
            &a[1..],
            &["k00", "k01", "k02", "k03", "k04", "k05", "k06"],
            "并列那组里进榜的必须是名字最小的 7 个"
        );
        // 反向断言：把 `.then_with` 那半截掉，这条就会红（同分先后的随序留进结果里）
        assert!(
            !a.iter().any(|k| k == "k11"),
            "名字最大的那个并列项不该挤进榜：{a:?}"
        );
    }

    /// 千分位格式化
    #[test]
    fn thousands_formatter() {
        assert_eq!(fmt_thousands(0), "0");
        assert_eq!(fmt_thousands(1000), "1,000");
        assert_eq!(fmt_thousands(1234567), "1,234,567");
        assert_eq!(fmt_thousands(-500), "-500");
        // i64::MIN 那一档：`n.abs()` 会溢出（debug panic / release 回绕出双负号）。
        assert_eq!(fmt_thousands(i64::MIN), "-9,223,372,036,854,775,808");
    }

    /// 「1.2万」那一档的折叠边界（现在只有悬浮窗的百万以上兜底走它）。
    ///
    /// 期望值全部手算，不拿被测函数自己算：那样一改折叠规则判据就跟着一起变，红不了。
    #[test]
    fn compact_numbers_collapse_only_at_ten_thousand() {
        assert_eq!(fmt_compact(0), "0");
        assert_eq!(fmt_compact(9_999), "9,999", "差一个数就换写法，边界要钉住");
        assert_eq!(fmt_compact(10_000), "1.0万", "正好一万要折叠，不是 10,000");
        assert_eq!(fmt_compact(12_345), "1.2万");
        // 一位小数是**四舍五入**：99999 = 9.9999 万 → 进位成 10.0 万（不是截成 9.9）
        assert_eq!(fmt_compact(99_999), "10.0万");
        assert_eq!(fmt_compact(-12_345), "-1.2万", "负数不能丢掉符号");
        // `i64::MIN` 那一档：`fmt_thousands` 走的是 `n.abs()`，在那里会溢出 panic；
        // 这一条走的是无符号判据 + f64，必须活着回来（release 是 panic=abort）
        let extreme = fmt_compact(i64::MIN);
        assert!(
            extreme.starts_with('-') && extreme.ends_with('万'),
            "{extreme}"
        );
    }

    /// 紧凑时长：`≥1h` 一位小数小时、`≥1m` 分钟、不足一分钟**不许念 0m**。
    ///
    /// 「0m」那一档是这条尺子存在的理由：KPI 一行里「按键总数 42」与「活跃时长 0m」
    /// 同时出现，读到的第一反应是"时长没统计上"，而它真的只是一段不到一分钟的活动
    /// （本仓那条「同一页不许自己对着说」的规矩）。
    #[test]
    fn compact_durations_split_at_an_hour_and_never_write_a_false_zero() {
        assert_eq!(fmt_compact_duration(0), "0m", "一秒都没有才是 0m");
        assert_eq!(fmt_compact_duration(45), "<1m");
        assert_eq!(fmt_compact_duration(59), "<1m");
        assert_eq!(fmt_compact_duration(60), "1m");
        assert_eq!(fmt_compact_duration(2_520), "42m", "方案里写的那个例子");
        assert_eq!(fmt_compact_duration(3_599), "59m", "差一秒还不是一小时");
        assert_eq!(fmt_compact_duration(3_600), "1.0h");
        assert_eq!(fmt_compact_duration(11_520), "3.2h");
        assert_eq!(fmt_compact_duration(-5), "0m", "坏数据不许念成负时长");
    }

    #[test]
    fn classify_categories() {
        assert_eq!(classify_key("滚轮下滑"), "滚轮");
        assert_eq!(classify_key("鼠标左键"), "鼠标点击");
        assert_eq!(classify_key("F12"), "功能键");
        assert_eq!(classify_key("左Ctrl"), "修饰键");
        assert_eq!(classify_key("A"), "字母键");
        assert_eq!(classify_key("7"), "数字键");
        // 小键盘与主键区同义键必须同组：数字归数字键、回车归编辑键。
        assert_eq!(classify_key("数字键盘7"), "数字键");
        assert_eq!(classify_key("数字键盘回车"), "编辑键");
        assert_eq!(classify_key("数字键盘."), "其他");
        assert_eq!(classify_key("空格"), "编辑键");
        assert_eq!(classify_key("未知键"), "其他");
    }

    /// 回归：CLI 与 GUI 共用同一份转义（CLI 曾漏转义 → CSV 串列 / HTML 注入）。
    #[test]
    fn csv_field_escapes_and_blocks_formula_injection() {
        assert_eq!(csv_field("A"), "A");
        assert_eq!(csv_field("鼠标左键"), "鼠标左键");
        // 逗号/引号/换行 → 加引号；内部引号双写
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_field("l1\nl2"), "\"l1\nl2\"");
        // 公式注入前缀
        assert_eq!(csv_field("=cmd()"), "'=cmd()");
        assert_eq!(csv_field("+1"), "'+1");
        assert_eq!(csv_field("@x"), "'@x");
        // `-` 与 Tab 也在 OWASP 的公式前缀里，且对本项目不是理论风险：
        // 减号键的键名就是 "-"，组合键名会是 "-=~-_+" 这类形态。
        assert_eq!(csv_field("-"), "'-");
        assert_eq!(csv_field("-=~-_+"), "'-=~-_+");
        assert_eq!(csv_field("-2+3"), "'-2+3");
        assert_eq!(csv_field("\tA"), "'\tA");
        // CR 与 LF 同属 OWASP 的前缀表。整格会因为换行被加引号，但引号只是 CSV 语法，
        // Excel 打开后仍会把换行后的 `=` 当公式 —— 前导单引号那一道不能漏。
        assert_eq!(csv_field("\r=cmd()"), "\"'\r=cmd()\"");
        assert_eq!(csv_field("\n=cmd()"), "\"'\n=cmd()\"");
        // 注入 + 逗号同时命中：先加前导引号，再因逗号整体加引号
        assert_eq!(csv_field("=a,b"), "\"'=a,b\"");
    }

    #[test]
    fn html_escape_covers_text_and_attribute_contexts() {
        assert_eq!(html_escape("A"), "A");
        assert_eq!(
            html_escape("<b>x&y</b>"),
            "&lt;b&gt;x&amp;y&lt;/b&gt;",
            "标签与 & 必须转义"
        );
        assert_eq!(
            html_escape("\"onmouseover='x'"),
            "&quot;onmouseover=&#39;x&#39;"
        );
        assert!(
            !html_escape("'").contains('\''),
            "单引号也要转义，否则属性值可被闭合"
        );
    }

    /// 分组名只许有一处真相：`classify_key` 的产出、`KEY_GROUPS` 的清单、
    /// `MOUSE_GROUPS` 的子集必须互相对得上。
    ///
    /// 回归的由来：旧桌面端的卡片/图表与旧周报导出的行筛选各写一遍
    /// `"鼠标点击"`/`"滚轮"` 字面量 ⇒ `classify_key` 一改产出名，鼠标那一路就静默拿到 0
    /// （键盘＝总数，看着完全正常，没有用例会红）。那两侧已随 WebView 删掉；这条现在守的是
    /// core 内部的三处一致：`classify_key` 的产出、`KEY_GROUPS` 的清单、`MOUSE_GROUPS` 的子集。
    #[test]
    fn group_names_stay_one_source_for_the_mouse_keyboard_split() {
        for g in MOUSE_GROUPS {
            assert!(
                KEY_GROUPS.contains(&g),
                "鼠标分组 {g:?} 不在 KEY_GROUPS 里 ⇒ 桌面端按 KEY_GROUPS 渲染时它会消失"
            );
        }
        for raw in [
            "a",
            "7",
            "F12",
            "左Shift",
            "↑",
            "数字键盘7",
            "数字键盘回车",
            "鼠标左键",
            "滚轮下",
            "奇怪名字",
        ] {
            let g = classify_key(raw);
            assert!(KEY_GROUPS.contains(&g), "{raw:?} → {g:?} 落不进 KEY_GROUPS");
            assert_eq!(
                MOUSE_GROUPS.contains(&g),
                raw.starts_with("鼠标") || raw.starts_with("滚轮"),
                "{raw:?} 的鼠标/键盘归属与桌面算法不一致 ⇒ 鼠标拿 0 就等于键盘＝总数"
            );
        }
    }
}
