use super::*;

/// 同一本读不动的年度库会被两趟读数各点名一次（本期与「较上期」都跨那一年）：
/// 同一句缺口只保留一次，否则页脚把条数数重、年份念成「2025 年、2025 年」
/// 等 2 年。
#[test]
fn the_same_gap_is_only_counted_once() {
    let gaps = vec![
        "2025 年库按键统计读不出来: 库被占用".to_string(),
        "2025 年库按键统计读不出来: 库被占用".to_string(),
        "2026 年库按键统计读不出来: 打不开".to_string(),
        "2025 年库按键统计读不出来: 库被占用".to_string(),
    ];
    let deduped = data::dedup_gaps(gaps);
    assert_eq!(
        deduped,
        vec![
            "2025 年库按键统计读不出来: 库被占用".to_string(),
            "2026 年库按键统计读不出来: 打不开".to_string(),
        ],
        "只合并逐字相同的缺口，并保留第一次出现的顺序"
    );
    assert_eq!(
        gap_years(&deduped, queries::DOMAIN_KEYS),
        "2025 年、2026 年"
    );
    let foot = footer_line(r"E:\data", &deduped, queries::DOMAIN_KEYS);
    assert!(
        foot.contains("2 条读数没读全"),
        "重复的那条不许再算进条数: {foot}"
    );
}

#[test]
fn each_chart_claims_only_its_own_domain() {
    let gaps = vec![
        "2025 年库每日趋势读不出来: 库被占用".to_string(),
        "2026 年库每小时分布读不出来: 打不开".to_string(),
    ];
    assert_eq!(
        gap_note(&gaps, queries::DOMAIN_DAILY),
        " · 2025 年没读全",
        "每日那一栏只该说自己那一条，别的栏位的话不许顶到它这儿来"
    );
    assert_eq!(
        gap_note(&gaps, queries::DOMAIN_KEYS),
        "",
        "没轮到它的栏位，一个字都不许出声"
    );
    assert_eq!(
        gap_note(&[], queries::DOMAIN_HOURLY),
        "",
        "读全了就没有后面那一截"
    );
    // 同一栏缺了两个年度库 ⇒ 两个年份都要念出来，不是只报第一个。
    let two = vec![
        "2024 年库每日趋势读不出来: a".to_string(),
        "2025 年库每日趋势读不出来: b".to_string(),
    ];
    assert_eq!(
        gap_note(&two, queries::DOMAIN_DAILY),
        " · 2024 年、2025 年没读全"
    );
}

/// 那句"没读全"必须有个长度上界：屏上这几格都是一行，`NO_WRAP` 的字体装不下就会
/// 画到隔壁卡上去 —— 这一条钉的就是"缺多少年都不会把句子拉长"。
#[test]
fn the_note_stays_short_however_many_years_are_missing() {
    let many: Vec<String> = (2000..2030)
        .map(|y| format!("{y} 年库每日趋势读不出来: 原因"))
        .collect();
    let note = gap_note(&many, queries::DOMAIN_DAILY);
    assert_eq!(
        note, " · 2000 年、2001 年、2002 年 等 30 年没读全",
        "念前三个、把总数折成一句，才既说得清又有上界"
    );
    assert!(
        note.chars().count() <= 40,
        "这句长度没有上界，早晚会画出自己那格：{note}"
    );
    // 形状对不上（core 改了那句话）时宁可念原样，也不许把这一条悄悄吞掉。
    let odd = vec!["一整句没有年份形状的话".to_string()];
    assert_eq!(
        gap_note(&odd, "没有的域名"),
        "",
        "按域名认领这一步先于形状：不认领就不出声"
    );
    let odd2 = vec!["2025 年库每日趋势读不出来".to_string()];
    assert_eq!(
        gap_note(&odd2, queries::DOMAIN_DAILY),
        " · 2025 年没读全",
        "没有冒号后面那截原因，也照样念得出年份"
    );
    // 认领这一步用的是"这句话里点过这一栏"，所以域名写在原因位置也一样认得出来。
    let tail = vec!["2025 年库读不出来: 每日趋势这一栏断了".to_string()];
    assert_eq!(
        gap_note(&tail, queries::DOMAIN_DAILY),
        " · 2025 年没读全",
        "认领只看这句话点没点这一栏，压缩只看年份那一段的形状"
    );
    // 年份位置不是数字（core 改了那句话）时念原样的前半截 —— 宁可啰嗦，不许吞掉这一条。
    let odd3 = vec!["前年 年库每日趋势读不出来: x".to_string()];
    assert_eq!(
        gap_note(&odd3, queries::DOMAIN_DAILY),
        " · 前年没读全",
        "形状对不上也要出声，只是说不出是哪一年"
    );
}

/// 面板认领的域名必须都在 core 那份清单上，而且必须是"该由面板接"的那几栏。
/// 新增一条域名而这里没接，红在缺登记那一句；面板自创一个名字，红在第一句。
#[test]
fn the_panel_claims_only_registered_domains() {
    // 整行注释先滤掉：这条数的是"代码里真的点了一栏"，文档里提一句函数名不算认领。
    let prod = crate::src_scan_util::prod_src()
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    // 域名常量名与它那个值的对照：core 加一条而这里没登记 ⇒ 下面按名字查表时会红。
    let table = [
        ("DOMAIN_KEYS", queries::DOMAIN_KEYS),
        ("DOMAIN_APPS", queries::DOMAIN_APPS),
        ("DOMAIN_DEVICES", queries::DOMAIN_DEVICES),
        ("DOMAIN_DAILY", queries::DOMAIN_DAILY),
        ("DOMAIN_HOURLY", queries::DOMAIN_HOURLY),
        ("DOMAIN_DAY_HOURS", queries::DOMAIN_DAY_HOURS),
    ];
    let prefix = ["queries::", "DOMAIN_"].concat();
    let mut claimed: Vec<&str> = Vec::new();
    let mut from = 0usize;
    while let Some(i) = prod[from..].find(prefix.as_str()) {
        let after = from + i + prefix.len();
        let mut end = after;
        for (k, b) in prod.as_bytes()[after..].iter().enumerate() {
            if b.is_ascii_alphanumeric() || *b == b'_' {
                end = after + k + 1;
            } else {
                break;
            }
        }
        if end == after {
            // 前缀后面接的不是标识符（比如写了个通配），那一次不算认领。
            from = end + 1;
            continue;
        }
        // 名字要连着 `DOMAIN_` 一起取：对照表用的就是常量全名。
        let name = &prod[after - "DOMAIN_".len()..end];
        if !claimed.contains(&name) {
            claimed.push(name);
        }
        from = end;
    }
    assert!(
        !claimed.is_empty(),
        "生产代码里一处域名都没点：这条判据就变成永远绿的空转"
    );
    // 名字 → 值：查不到就是界面点了一个 core 清单上没有的名字（域名分叉）。
    let claimed_values: Vec<&str> = claimed
        .iter()
        .map(|name| {
            let (_, value) = table
                .iter()
                .find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("面板点了 {name}，可 core 那份清单上查不到它"));
            *value
        })
        .collect();
    for value in claimed_values.iter() {
        assert!(
            queries::PANEL_READ_DOMAINS.contains(value),
            "面板认领了「{value}」，但它不在该由面板接的那一栏清单上"
        );
    }
    // 反向的那一半不许数"域名名字出现过"：`lane` 那个 match 里三个榜的域名本来就在，
    // 就算提示从没照它调过一次，名字也照样全 —— 这条最初就是这么写的，变异跑（把调用
    // 写死成 KEYS）当场证明它骗人。所以这里钉的是**调用形态**。
    for (form, want, why) in [
        (
            ["footer_line(&snap.data_home, &snap.gaps, lane"].concat(),
            1usize,
            "左表那一屏按榜分栏说",
        ),
        (
            ["gap_note(&snap.gaps, queries::DOMAIN_DAILY"].concat(),
            2,
            "趋势图 + 星期分布（后者从每日序列聚合，继承同一句）",
        ),
        (
            ["gap_note(&snap.gaps, queries::DOMAIN_HOURLY"].concat(),
            2,
            "小时图 + 节奏网格（两者是同一趟窗口读）",
        ),
    ] {
        assert_eq!(
            prod.matches(form.as_str()).count(),
            want,
            "{why}：这个形态少一处，就是有一栏的\"没读全\"再没人调用"
        );
    }
    // 光有 `gap_note(..., lane)` 一句还不够：`lane` 三个分支要是都指同一个域名，
    // 上面那条照样绿，另外两栏却永远不会出声。
    for arm in [
        "1 => queries::DOMAIN_APPS,",
        "2 => queries::DOMAIN_DEVICES,",
        "_ => queries::DOMAIN_KEYS,",
    ] {
        assert!(
            prod.contains(arm),
            "`lane` 里少了 {arm}：三个榜说的是同一栏的话，另外两栏的提示永远不出现"
        );
    }
    // 页脚那句现在是一个真函数（`footer_line`），它的排法由下面那组用例直接钉；
    // 这里只保证画的那一处仍然调它 —— 换回手写格式串，用例就再也看不见屏上那句。
    assert!(
        prod.contains("let foot = footer_line(&snap.data_home, &snap.gaps, lane);"),
        "页脚不再走 footer_line：那句的排法没人算了，用例也就成了摆设"
    );
}

/// 页脚那句的排法：装不下时被截掉的是句尾，所以路径必须在最后、警告必须在最前。
#[test]
fn the_footer_puts_the_warning_before_the_path() {
    let path = "E:\\somewhere\\FocusFlow";
    assert_eq!(
        footer_line(path, &[], "按键统计"),
        format!("数据源：{path}"),
        "读全了就只报数据源，一个字都不多加"
    );
    let gaps = vec![
        "2025 年库按键统计读不出来: 打不开".to_string(),
        "2024 年库应用排行读不出来: 打不开".to_string(),
    ];
    let mine = footer_line(path, &gaps, queries::DOMAIN_KEYS);
    assert_eq!(
        mine,
        format!("本栏2025 年没读全 · 2 条读数没读全（上面那些数字是下界） · 数据源：{path}")
    );
    // 别的栏缺了、本栏没缺：只说整屏那句，不许冒认一个年份。
    let other = footer_line(path, &gaps, queries::DOMAIN_APPS);
    assert!(
        other.starts_with("2 条读数没读全"),
        "本栏没缺读时它不该抢那句：{other}"
    );
    // 三段的先后顺序就是这条用例的全部意思。
    let at_note = mine.find("本栏").expect("本栏那句不见了");
    let at_bound = mine.find("下界").expect("下界那句不见了");
    let at_path = mine.find("数据源：").expect("数据源不见了");
    assert!(
        at_note < at_bound && at_bound < at_path,
        "页脚排成了：{mine}"
    );
}
