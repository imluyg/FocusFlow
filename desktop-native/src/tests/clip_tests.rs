use super::*;

fn dw() -> IDWriteFactory {
    unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).expect("DWrite 工厂") }
}

/// 热力板键帽标签那道「装不装得下」的判据，必须走**左起副本**量出来的真实宽度。
///
/// 钉的是那个坑本身：键帽标签用的是居中档（`center_tiny` / `center_small`），而居中档
/// 直接量回来是 **0** —— 拿 0 去比「装不装得下」永远成立。第一版就是这么写的：
/// 判据恒真、最小窗口下一片互相压住的字一个都没少画。
#[test]
fn a_centered_tier_measures_zero_but_its_left_copy_measures_the_real_width() {
    let dw = dw();
    let f = build_formats(&dw).expect("Formats");
    assert!(
            measure_text(&dw, "Esc", &f.center_tiny)
                .unwrap_or(1.0)
                .abs()
                < 0.001,
            "居中档直接量回来不再是 0 —— DirectWrite 这一族布局变了，`measure_format` 的左起副本该重新评估"
        );
    let left = measure_format(&dw, &f.center_tiny).expect("左起副本建得出来");
    let real = measure_text(&dw, "Esc", &left).expect("左起副本量得出来");
    assert!(
        real > 1.0,
        "左起副本量回来该是真实宽度（{real}）：拿它判「装不装得下」才有意义"
    );
}

/// 接线守卫：热力板画键帽标签必须过 `p.fits`，不许直接 `p.text` 硬画。
///
/// 矮窗口下（960×480，内容区只有 172 高，扣掉标题与图例只剩 68 px 给整块键盘，一个键帽
/// 不到 8 px 宽）`NO_WRAP` 的 `DrawText` 不裁切，字会照画到隔壁键帽上。
#[test]
fn the_heat_key_label_is_gated_on_the_real_measured_width() {
    let src = crate::src_scan_util::prod_src();
    assert!(
        src.contains("if p.fits(k.label, fmt, cap_w)"),
        "热力板键帽标签不再按实测宽度判「装不装得下」"
    );
    assert!(
        !src.contains("p.measure(k.label, fmt)"),
        "又拿居中档直接量出来的 0 当宽度：判据恒真，最小窗口下重新糊成一片"
    );
}

/// 现量那条症状：两个 114 / 91 字符的路径拼进底部那一格，句子画到窗口外面，
/// 用户看到的是一句括号都没闭合的半句。夹过之后必须**两头都在**。
///
/// 走的是产品那一道（`clip_to_cell` + 真的 `text12` 档），不是自己复刻一把尺子：
/// 复刻的尺子测不到"接线的是这一道"。
#[test]
fn a_long_status_line_keeps_its_head_and_its_tail() {
    let home = r"E:mydataagentdatacodeFocusFlow.scratchab_longpathProgram Files (x86)FocusFlow 便携版数据目录 2026-10-29 迁移测试data";
    let target = r"E:mydataagentdatacodeFocusFlow.scratchab_longpath新位置 OneDrive 同步中 请等它跑完再关 2026-10-29";
    let line = format!("注意：没能搬到 {home} ({target}（搬家没成，仍记在旧目录）");
    assert!(
        line.chars().count() > 120,
        "夹具前提：这句本来就该长到顶出窗口"
    );

    let dw = dw();
    let f = build_formats(&dw).expect("Formats");
    // 1136 = 默认宽度那一格；这一句实测远超它，所以复核后仍按全角尺子夹
    let budget = char_budget_at(1136.0, unsafe { f.text12.GetFontSize() });
    let clipped = clip_to_cell(&dw, &line, &f.text12, 1136.0);
    let n = clipped.chars().count();
    assert!(n <= budget, "夹完必须落在预算内：{n} > {budget}");
    assert!(
        measure_text(&dw, &clipped, &f.text12).unwrap_or(f32::MAX) <= 1136.0,
        "夹完还是画到窗口外面：{clipped}"
    );
    assert!(
        clipped.starts_with("注意：没能搬到"),
        "句首要认得出在说什么事"
    );
    assert!(
        clipped.ends_with("仍记在旧目录）"),
        "句尾（要做的那一步）不许被砍掉：{clipped}"
    );
    assert!(clipped.contains('…'), "中间那段要标成省略，实得: {clipped}");
}

/// 右对齐与居中那两档要按**真实宽度**复核，不许把 DirectWrite 在 `maxWidth = ∞` 下交回来的
/// 0 当成"装得下"。
///
/// 现量的坑：同一句 21 个字用 `caption` 量是 181 DIP、用 `caption_right` 量是 **0**；
/// 星期分布柱顶那档 `center_small` 同样是 0。少了 `measure_format` 那个左起副本，症状不是
/// 报错，是这两族格子的夹取被整个摘掉 —— 目标条右边那句压到进度条上、邻柱的数字叠在一起。
/// 这条同时钉两半：真装不下的必须夹（摘掉副本就红），确实装得下的不许夹（改过头就红）。
#[test]
fn the_right_aligned_and_centered_tiers_measure_their_real_width() {
    let dw = dw();
    let f = build_formats(&dw).expect("Formats");
    let over = "连续打卡 123 天 · 近一年最长 365 天";
    assert!(
        measure_text(&dw, over, &f.caption).unwrap_or(0.0) > 198.0,
        "夹具前提：这句在 198 DIP 这一格里真装不下"
    );
    assert!(
            measure_text(&dw, over, &f.caption_right).unwrap_or(1.0).abs() < 0.001,
            "右起档量回来的不再是 0 —— DirectWrite 这一族布局变了，`measure_format` 的左起副本该重新评估"
        );
    assert_ne!(
        clip_to_cell(&dw, over, &f.caption_right, 198.0),
        over,
        "右起档把 0 读成装得下：这句会压到进度条上"
    );
    let fits = "连续打卡 0 天 · 近一年最长 17 天";
    assert_eq!(
        clip_to_cell(&dw, fits, &f.caption_right, 198.0),
        fits,
        "右起档里真装得下的那句被白夹了"
    );
    assert_eq!(
        clip_to_cell(&dw, "9,618", &f.center_small, 40.0),
        "9,618",
        "居中档里真装得下的数字被白夹了"
    );
    assert_ne!(
        clip_to_cell(&dw, "12,345,678", &f.center_small, 40.0),
        "12,345,678",
        "居中档的长数字越出去会叠到邻柱"
    );
}

/// 短的那句一个字都不许动 —— 否则这条夹取本身就成了新的信息损失。
#[test]
fn a_line_that_fits_is_left_alone() {
    for s in ["备份完成：3 份", "已取消", ""] {
        assert_eq!(clip_middle(s, 90), s, "不该动的被动了: {s}");
    }
    // 恰好等于预算：不动；多一个字才动
    let exact = "字".repeat(90);
    assert_eq!(clip_middle(&exact, 90), exact);
    let over = "字".repeat(91);
    assert_ne!(clip_middle(&over, 90), over);
}

/// 屏上那三处省略号的现量症状：句子按全角尺子算"装不下"，DirectWrite 量出来却装得下。
///
/// 每条都先钉住"旧尺子本来会把它夹掉"（夹具前提），再钉"实测复核之后一个字都没动"。
/// 少了前一条，这条就退化成"函数没被改坏"的空话 —— 拿本来就装得下的句子来测，
/// 摘掉复核照样绿。宽度用的是画它的那一格的真宽度。
#[test]
fn a_number_heavy_line_that_fits_is_not_clipped() {
    let f = build_formats(&dw()).expect("Formats");
    let dw = dw();
    for (text, fmt, rect_w) in [
        // 活跃分析页顶部：今日 N / M 那一格 150 DIP
        ("今日 9,618 / 20,000", &f.body, 150.0),
        // 同一格右边：连续打卡那句 198 DIP
        ("连续打卡 0 天 · 近一年最长 17 天", &f.caption_right, 198.0),
        // 趋势图横轴起点：库里交回的那一项去掉 `YYYY-`
        ("10-02", &f.caption, 60.0),
        // 图上那枚读数气泡（150 减左右各 6）
        ("2026-11-01 · 9,618 次", &f.small, 138.0),
        // 排行页摘要那一格（960px 窗口下实测只剩 ~100 DIP）
        ("共 1,478,603 次", &f.caption, 100.0),
    ] {
        // 尺子按**画这一格的那档字体自己**换算，与 clip_to_cell 同一份：
        // 借隔壁那档时这条前提量的就不是屏上那一格。
        let budget = char_budget_at(rect_w, unsafe { fmt.GetFontSize() });
        assert!(
            text.chars().count() > budget,
            "夹具前提：「{text}」按全角尺子在 {rect_w} DIP 这一格里本来就装不下\
                 （预算 {budget} 个字）——换成装得下的句子来测，摘掉实测复核这条照样绿"
        );
        assert_eq!(
            clip_to_cell(&dw, text, fmt, rect_w),
            text,
            "DirectWrite 量着装得下，却被全角尺子夹掉了：{text}"
        );
    }
}

/// 复核不许变成"永不夹取"：真装不下的句子仍要夹，且夹完量一次确实进了格子。
#[test]
fn a_line_that_really_overflows_is_still_clipped() {
    let dw = dw();
    let f = build_formats(&dw).expect("Formats");
    let long = "字".repeat(40);
    assert!(
        measure_text(&dw, &long, &f.body).unwrap() > 150.0,
        "夹具前提：这串全角字在 150 DIP 这一格里真装不下"
    );
    let clipped = clip_to_cell(&dw, &long, &f.body, 150.0);
    assert_ne!(
        clipped, long,
        "越界的那句一个字都没被夹 = 复核把夹取整个吃掉了"
    );
    assert!(
        measure_text(&dw, &clipped, &f.body).unwrap() <= 150.0,
        "夹完还是画到邻居身上：{clipped}"
    );
}

/// 格子算出负数时（窄窗口下 `r.right - r.left - 92.0` 真能到负）不许整串放行，
/// 也不许回 0 个字：念一个省略号，比画到邻居身上和"这一格空着"都强。
#[test]
fn a_negative_box_still_says_something() {
    let dw = dw();
    let f = build_formats(&dw).expect("Formats");
    assert_eq!(
        clip_to_cell(&dw, &"字".repeat(9), &f.body, -40.0),
        "…",
        "极窄格子里的出口不是整串放行"
    );
}

/// 预算跟着格子走，并且永远给得出一个能画的数。
///
/// 不写死"560 → 46"：那个数跟着说明行的字号走（`SETTINGS_HELP_PT`），字号一调大
/// 就成了"改字号还要回来改用例"。这里钉的是关系 —— 预算个字**装得下**，再多一个
/// 就装不下（两边各留一条，右边那条防的是"预算保守到白少念好几个字"）。
#[test]
fn the_budget_follows_the_box_and_never_collapses() {
    let budget = char_budget_at(560.0, SETTINGS_HELP_PT);
    assert!(
        budget as f32 * SETTINGS_HELP_PT <= 560.0,
        "预算 {budget} 个字按 {SETTINGS_HELP_PT} px 一行要 {} px，比格子还宽",
        budget as f32 * SETTINGS_HELP_PT
    );
    assert!(
        (budget + 1) as f32 * SETTINGS_HELP_PT > 560.0,
        "预算太保守：还能再念一个字"
    );
    assert!(
        char_budget_at(1136.0, SETTINGS_HELP_PT) > char_budget_at(560.0, SETTINGS_HELP_PT),
        "宽格子该念更多"
    );
    // 窗口拖到极窄（甚至矩形算出负数）时也不许回 0：那样这一格一个字都不念，
    // 用户连"有事发生"都看不见。
    assert_eq!(char_budget_at(0.0, SETTINGS_HELP_PT), 1);
    assert_eq!(char_budget_at(-40.0, SETTINGS_HELP_PT), 1);
}

/// 接线腿：两处画长文本的地方都必须过实测复核那一道夹取，且状态行那处的预算与它画进去的
/// 矩形是**同一个宽度**（写死一个常数的话，窗口拖窄就又顶出去了）。
#[test]
fn the_two_long_text_rows_are_clipped_to_their_own_box() {
    // 设置页的绘制已搬到 `ui/views/settings.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let prod: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    // 压平空白 + 去掉 rustfmt 在多行参数列表尾上留的那个逗号：
    // 按行比会把"修复还在、只是被排版拆开"误判成夹取不见了。
    let flat: String = prod
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .replace(",)", ")");
    for needle in [
        "p.clip(&dir_line,&p.fmt.text12,note_w)",
        "p.clip(line,status_fmt,status_w)",
    ] {
        assert_eq!(
            flat.matches(needle).count(),
            1,
            "这一处夹取不见了或被改写成两份：{needle}",
        );
    }
    // 状态行那格：夹取吃的宽度必须就是画它的那个矩形的宽度（写死常数就又不跟窗口走）
    let at = flat.find("letstatus_w=").expect("status_w 不见了");
    let win: String = flat[at..].chars().take(300).collect();
    assert!(
        win.contains("status_w,") && win.contains("p.clip(line,status_fmt,status_w)"),
        "预算与矩形不是同一个宽度了：
{win}",
    );
    assert!(
        win.contains("letstatus_fmt=ifwarn"),
        "状态行的夹取不再问画它那一档字体自己（加粗那档比常规宽）：
{win}"
    );
}

/// 又一批定宽格子接上同一道夹取：设备名、左表页脚那句、插件名 / 版本作者 / 第二行 /
/// 头部目录 / 目录读不动那句、设置页的值框、设备详情弹窗那两行、图上悬停读数、目标条那句、
/// 热键那两行说明、趋势图横轴起点、星期分布柱顶数字、目标条右边那句连续打卡。
///
/// 这块 UI 的文本是 `NO_WRAP` 且不设 `DWRITE_TRIMMING` —— 越界不是"被截断"，是照画到
/// 邻居身上（设备那一列窄窗口只有 ~200 px，而别名上限 24 个汉字、兜底名截到 40 字符，
/// 两路都能越过去；插件那两格吃的是作者自己写的字符串）。每条针都同时钉"过的是实测复核
/// 那一道"与"夹取与矩形是同一个宽度表达式"，因为分家正是这一族的复发形状。比的是压平空白之后的
/// 文本：rustfmt 会把长参数列表折行，按行比会把"修复还在、只是被排版拆开"误判成夹取不见了。
#[test]
fn four_more_fixed_width_cells_clip_their_own_text() {
    let prod: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    // rustfmt 会在多行参数列表末尾留一个逗号 —— 压平之后它会让 "f(a,b,)" 与 "f(a,b)"
    // 变成两种写法，这里统一掉，免得判据红在排版上。
    let flat: String = prod
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .replace(",)", ")");
    for (needle, want) in [
            // 设备名：夹取与画它的那一格都用 device_name_width(&g)，起点在类型标签之后
            ("letcell=rect(device_name_x(&g),y+3.0,device_name_width(&g),18.0);letclipped=p.clip(&d.name,&p.fmt.table_name,device_name_width(&g));", 1),
            // 页脚那句：同一个 r.right-r.left-g.pad*2.0
            ("p.clip(&table_footer_text(snap,lane,tab),&p.fmt.caption,r.right-r.left-g.pad*2.0),rect(r.left+g.pad,foot_y,r.right-r.left-g.pad*2.0,16.0)", 1),
            // 值框：夹取与画它的矩形共用 val_w（那一格还要给右边的按钮让位）
            ("p.clip(shown,&p.fmt.text13,val_w),rect(vb.left+8.0,vb.top,val_w,vb.bottom-vb.top)", 1),
            // 设备详情弹窗：名字与副行同一个 detail_w
            // 设备详情与应用详情两页共用这一份夹取尺子（名字是库里的原文：应用名同样没有长度上限）
            ("p.clip(&d.name,&p.fmt.body,detail_w),rect(x,dialog.top+40.0,detail_w,20.0)", 2),
            ("p.clip(&sub,&p.fmt.caption,detail_w),rect(x,dialog.top+62.0,detail_w,18.0)", 1),
            // 图上悬停读数：夹的是气泡里面那一条
            ("p.clip(text,&p.fmt.small,w-12.0),rect(x+6.0,y+1.0,w-12.0,16.0)", 1),
            // 目标条那句"今日 N / M"：150 之后 8 px 就是进度条
            ("p.clip(&format!(\"今日{}/{}\",thousands(todayasu64),thousands(goalasu64)),&p.fmt.body,150.0),rect(r.left+pad,r.top+14.0,150.0,18.0)", 1),
            // 插件面板一族：作者给的字符串，宽度全是插件自己挑的
            ("p.clip(text,&p.fmt.body,r.right-r.left),*r,&p.fmt.body,&p.br.fg", 1),
            // 单行的那一格（Label）仍就地夹；多行的 Body 走 `clip_text_lines`（逐行 + 行数上限），
            // 两处各有自己的针，别把 Body 的夹取悄悄丢了。
            ("p.clip(text,&p.fmt.caption,r.right-r.left),*r,&p.fmt.caption,&p.br.muted", 1),
            (
                "clip_text_lines(p,text,&p.fmt.caption,r.right-r.left,PV_TEXTAREA_MAX_LINES)",
                1,
            ),
            (
                "clip_text_lines(p,m.content,&p.fmt.caption,cr.right-cr.left,modal_content_cap(m,h))",
                1,
            ),
            ("p.clip(key,&p.fmt.caption,140.0),rect(r.left,r.top,140.0,18.0)", 1),
            ("p.clip(value,&p.fmt.small,r.right-r.left-146.0),rect(r.left+146.0,r.top,r.right-r.left-146.0,18.0)", 1),
            // Field 与 Select 的标签同一格、按同一份 label_w 夹（纵排 146 / 横排紧凑 70）⇒ 两处
            (
                "p.clip(label,&p.fmt.caption,(*label_w-6.0).max(20.0)),rect(r.left,r.top+4.0,(*label_w-6.0).max(20.0),18.0)",
                2,
            ),
            ("p.clip(value,&p.fmt.caption,vb.right-vb.left-16.0)", 1),
            // Select 的值格：可编辑时右边让 28 px 给箭头，只读时只留 16 —— 夹取与画它的
            // 矩形共用同一个 value_w（从前两处都写死 28，只读那一档会白留一段）。
            (
                "p.clip(shown,&p.fmt.caption,value_w),rect(vb.left+8.0,vb.top+3.0,value_w,18.0)",
                1,
            ),
            ("p.clip(htxt,&p.fmt.caption,cw-12.0),rect(r.left+6.0+iasf32*cw,r.top+4.0,cw-12.0,16.0)", 1),
            ("letcell_rect=rect(rr.left+6.0+ciasf32*cw,rr.top+2.0,cw-12.0,16.0);letclipped=p.clip(text,&p.fmt.small,cw-12.0);", 1),
            // 下拉菜单的每一项：选项文字是插件给的（分类名可以很长）
            ("p.clip(label,&p.fmt.caption,ir.right-ir.left-12.0),rect(ir.left+6.0,ir.top+3.0,ir.right-ir.left-12.0,18.0)", 1),
            ("p.clip(&f.label,&p.fmt.caption,136.0),rect(row.left,row.top+7.0,136.0,18.0)", 1),
            ("p.clip(shown,&p.fmt.caption,vb.right-vb.left-28.0),rect(vb.left+8.0,vb.top+3.0,vb.right-vb.left-28.0,18.0)", 1),
            ("p.clip(m.title,&p.fmt.body,g.dialog.right-g.dialog.left-72.0)", 1),
            // 基础行的说明列不再写死 560/640：那比按钮前的实际空位宽出一百多像素，
            // 长路径/长热键会压到右边那颗按钮上。每一处都吃 `note_w`，宽度与矩形同一个数。
            ("&p.fmt.text12,640.0)", 0),
            ("&p.fmt.text12,note_w)", 16),
            // 键名/应用名是库里的原文，长度没有上限：与设备名同一把夹取尺子
            (
                // F-3：归了类的行右边要留 30px 标签位，名字与夹取**共用同一个 name_w**。
                "letcell=rect(g.x_name,y+3.0,name_w,18.0);letclipped=p.clip(app,&p.fmt.table_name,name_w);",
                1,
            ),
            (
                "letcell=rect(g.x_name,y+3.0,name_col_width(&g),18.0);letclipped=p.clip(key,&p.fmt.table_name,name_col_width(&g));",
                1,
            ),
            // 趋势图横轴起点：60 px 那一格吃的是库里的日期串
            ("p.clip(&left,&p.fmt.caption,60.0),rect(plot.left,plot.bottom+4.0,60.0,14.0)", 1),
            // 星期分布柱顶数字：居中，越界两头都跑
            ("p.clip(&thousands(count.max(0)asu64),&p.fmt.center_small,bw),rect(x,plot.bottom-hh-WEEKDAY_VALUE_HEADROOM,bw,16.0)", 1),
            // 目标条右边那句：右对齐，左边 8 px 就是进度条
            ("p.clip(&format!(\"连续打卡{}天·近一年最长{}天\",g.streak,g.best),&p.fmt.caption_right,198.0),rect(dots_x-206.0,r.top+14.0,198.0,18.0)", 1),
            // 详情弹窗那一叠行（设备与应用两页同一套尺子）：标签 76、值吃到弹窗右边减 100
            ("p.clip(label,&p.fmt.caption,76.0),rect(cx,yy,76.0,18.0)", 2),
            ("p.clip(value,&p.fmt.body,dialog.right-cx-100.0),rect(cx+82.0,yy,dialog.right-cx-100.0,18.0)", 2),
        ] {
            assert_eq!(
                flat.matches(needle).count(),
                want,
                "这一处夹取不见了、被改写成两份、或夹取与矩形分了家：{needle}（期望 {want} 处）"
            );
        }
}

/// 这一族的**中央**接线腿：生产段里只许有两处按字符折算的地方 ——
/// `clip_middle` 的定义与 `clip_to_cell` 里那一次退回。
///
/// 为什么钉这个：把"全角尺子"直接抄进新的格子，症状不是报错，是屏上明明画得下的句子
/// 长出省略号（这一轮那三处就是这么来的）。新格子必须过 `p.clip`，让 DirectWrite
/// 复核一次；`char_budget_at` 只留给 `clip_to_cell` 自己当退回档。
#[test]
fn no_new_cell_may_clip_by_the_full_width_ruler_alone() {
    let prod: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let flat: String = prod.chars().filter(|c| !c.is_whitespace()).collect();
    // `fn clip_middle(` 与 `clip_to_cell` 里 `_=>clip_middle(text,budget)` 各一处
    assert_eq!(
        flat.matches("clip_middle(").count(),
        2,
        "生产段里按字符折算的入口多了：除定义与 clip_to_cell 那一次退回之外，\
             新格子要走 p.clip（实测复核），不要手抄全角尺子"
    );
    // `fn char_budget_at(` 与 `clip_to_cell` 里那一处 `letbudget=`
    assert_eq!(
        flat.matches("char_budget_at(").count(),
        2,
        "全角尺子被抄到了 clip_to_cell 外面"
    );
    assert_eq!(
        flat.matches("fnclip_to_cell(").count() + flat.matches("pubfnclip_to_cell(").count(),
        1,
        "实测复核那一道不见了"
    );
}

/// 接线腿：五张卡的副行也要过同一道夹取，且预算与画它的那个矩形用同一个宽度表达式。
///
/// 现量的形状是卡片副行顶出格子：那句改成种数之后最长可到「本周期 1234 个键位」，
/// 而窄窗口下一张卡只剩几十像素宽 —— `NO_WRAP` 的 DrawText 不会自己省略，
/// 多出来的字照画到隔壁那张卡上（本仓已为路径行与状态行立过同一把尺子）。
#[test]
fn the_card_sub_lines_are_clipped_to_the_card_width() {
    // O1.1：卡片副行与 `draw_screen` 已拆到 `screen.rs`。
    let src = crate::src_scan_util::prod_src_without_ui();
    let flat: String = src.chars().filter(|c| !c.is_whitespace()).collect();
    assert_eq!(
        flat.matches("p.clip(sub,&p.fmt.caption,cw-24.0)").count(),
        1,
        "卡片副行那道夹取不见了，或被改写成两份"
    );
    assert_eq!(
        flat.matches("rect(cx+12.0,r.top+58.0,cw-24.0,16.0)")
            .count(),
        1,
        "预算与矩形不再是同一个宽度表达式（cw-24.0 那一档）"
    );
}

/// 搜索框里那个原生 EDIT 的矩形必须是自己那块底框内缩而来，并跟着底框一起走。
///
/// 底框按客户区宽度**右边**定位，所以窗口一改尺寸它就挪；输入框不跟着重算就分家 ——
/// 屏上剩一个点下去没反应的空框，占位文案留在原地跟着每一拍重绘闪（他报的那两条症状
/// 是同一条的两个面）。
#[test]
fn the_search_edit_rect_follows_its_own_box() {
    let box_at_1200 = search_box_rect(1200.0);
    let (x, y, ew, eh) = search_edit_px(box_at_1200, 1.0);
    assert_eq!((x, y), (916, 133), "底框内缩 8/3 那道边没了：{x},{y}");
    assert_eq!((ew, eh), (244, 20), "输入框的尺寸不再等于底框减去两边");
    // 窗口加宽 400：右边定位的底框整块往右挪 400，输入框必须一起挪
    let box_at_1600 = search_box_rect(1600.0);
    assert_eq!(
        search_edit_px(box_at_1600, 1.0).0 - x,
        400,
        "输入框没跟着自己的底框走"
    );
    // 缩放档位要一起进算式（150% 时交回的是物理像素）
    assert_eq!(search_edit_px(box_at_1200, 1.5).0, (916.0 * 1.5) as i32);
}

/// 接线腿：窗口几何变的那两条消息都必须重摆输入框。
/// 上面那条纯函数只证明"算得对"，摆位没人调它照样分家。
#[test]
fn the_geometry_messages_replace_the_search_edit() {
    let prod = crate::src_scan_util::prod_src();
    for (name, until) in [
        ("WM_SIZE =>", "WM_ENTERSIZEMOVE =>"),
        ("WM_EXITSIZEMOVE =>", "WM_DPICHANGED =>"),
    ] {
        let at = prod.find(name).unwrap_or_else(|| panic!("{name} 不见了"));
        let end = prod[at..]
            .find(until)
            .map(|n| n + at)
            .unwrap_or_else(|| panic!("{until} 不见了"));
        let body = &prod[at..end];
        assert!(
            body.contains("app.place_search_edit(hwnd)"),
            "{name} 这一拍没有重摆搜索框的输入窗口：拖大窗口或最大化之后点它没反应"
        );
        assert!(
            body.contains("app.place_clip_search_edit(hwnd)"),
            "{name} 这一拍没有重摆剪贴板页的搜索框：底框与输入窗口会分家"
        );
    }
    // 摆位一共六处：进设置页那一下、WM_SIZE、拖拽结束、点搜索框叫出输入层、
    // 焦点递回来那一下、Ctrl+F 那一下。多一处少一处都要红。
    assert_eq!(
        prod.matches("place_search_edit(hwnd)").count(),
        6,
        "搜索框的摆位调用点数变了"
    );
}

/// Ctrl+F 在剪贴板统计页上不许变成死键：先回历史页，再聚焦搜索框。
#[test]
fn ctrl_f_on_the_clipboard_stats_page_returns_to_history_first() {
    // O1.1：这一支搬到了 `app_clipboard.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let at = prod
        .find("fn focus_clip_search")
        .expect("focus_clip_search 不见了");
    // 下一支方法的起点：拆出的模块里方法都带 `pub(crate)` 前缀，两种写法都要认。
    let end = ["\n    fn ", "\n    pub(crate) fn "]
        .iter()
        .filter_map(|p| prod[at..].find(p))
        .min()
        .map(|n| n + at)
        .expect("下一个函数不见了");
    let body = &prod[at..end];
    let mode = body
        .find("set_mode(clipboard_page::Mode::History)")
        .expect("统计页上按 Ctrl+F 没有先回历史页：这是死键");
    let focus = body
        .find("ensure_clip_search_edit")
        .expect("聚焦搜索框那一步不见了");
    assert!(
        mode < focus,
        "必须先回历史页再聚焦搜索框，否则搜索框被藏起来又抢焦点"
    );
}

/// 宿主窗只递"哪个 EDIT 变了"，设置搜索框必须在 `WM_EDIT_CHANGED` 里被认领 ——
/// 它的父窗是宿主，所以主窗的 WM_COMMAND 永远收不到这条通知。
#[test]
fn edit_changed_routes_to_the_right_search_box() {
    assert_eq!(
        edit_changed_route(1, Some(1), Some(2)),
        EditChangedRoute::SettingsSearch
    );
    assert_eq!(
        edit_changed_route(2, Some(1), Some(2)),
        EditChangedRoute::ClipSearch
    );
    assert_eq!(
        edit_changed_route(3, Some(1), Some(2)),
        EditChangedRoute::Ignore
    );
    assert_eq!(edit_changed_route(1, None, None), EditChangedRoute::Ignore);
}

/// 同一周期内也要按代数作废：旧载入结果回来时，refresh_now 可能已经画过新值。
#[test]
fn a_stale_snapshot_load_is_discarded() {
    assert!(snapshot_is_current(7, 7, 3, 3));
    assert!(
        !snapshot_is_current(7, 30, 3, 3),
        "换了周期，旧快照必须作废"
    );
    assert!(
        !snapshot_is_current(7, 7, 2, 3),
        "同周期但期间落过新快照，也要作废"
    );
}

/// 抬代数必须排在载入之前，否则这一趟载入自己就把新代数当成基线。
#[test]
fn refresh_now_bumps_the_generation_before_loading() {
    // O1.1：`refresh_now` 搬到了 `app_misc.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let at = prod
        .find("fn refresh_now(&mut self)")
        .expect("refresh_now 不见了");
    let rest = &prod[at..];
    let end = rest.find("\n    }\n").map(|n| n + 7).unwrap_or(rest.len());
    let body = &rest[..end];
    let bump = body
        .find("fetch_add(1")
        .expect("refresh_now 没有抬快照代数");
    let load = body
        .find("let next = data::load")
        .expect("refresh_now 的载入不见了");
    assert!(
        bump < load,
        "代数必须在载入之前抬，否则新快照仍可能被更早开始的旧结果盖回去"
    );
}

/// 键鼠排行的滚轮上限要和滚动条/绘制用同一把尺子（筛选/分组后的行数）。
#[test]
fn the_keys_wheel_counts_filtered_rows() {
    let prod = crate::src_scan_util::prod_src();
    let at = prod
        .find("V_APPS => snap.apps.len(),")
        .expect("滚轮那一处的计数 match 不见了");
    let window: String = prod[at..].chars().take(500).collect();
    assert!(
        window.contains("V_KEYS => left_rows(&snap, V_KEYS, app.rank_tab, app.rank_filter).len(),"),
        "V_KEYS 的滚轮上限又按未筛选的 rank.len() 算了: {window}"
    );
}

/// 接线腿：`WM_EDIT_CHANGED` 里必须真的处理设置搜索框，否则路由函数绿着也没用。
#[test]
fn the_settings_search_is_wired_from_edit_changed() {
    let prod = crate::src_scan_util::prod_src();
    let at = prod
        .find("WM_EDIT_CHANGED =>")
        .expect("WM_EDIT_CHANGED 不见了");
    let end = prod[at..]
        .find("WM_SNIP_START =>")
        .map(|n| n + at)
        .expect("WM_SNIP_START 不见了");
    let body = &prod[at..end];
    assert!(
        body.contains("EditChangedRoute::SettingsSearch") && body.contains("read_hosted_edit_text"),
        "设置搜索框没有接到 WM_EDIT_CHANGED：输入不会筛列表"
    );
}

/// 接线腿：提示文案只在控件**没有**焦点时由父窗写，焦点变化必须从子类过程递回来。
///
/// 这条缺陷的形状不是"算错了"，是两块表面往同一批像素上写字：那块矩形属于叠在底框上的
/// 原生 EDIT，父窗有焦点时照样往那儿画提示，就出现"看得见提示、看不见光标、字在闪"。
/// ⚠ 上一版这条腿把 `WM_SETFOCUS|WM_KILLFOCUSif_data==2` 原样钉了进来 —— **守卫把缺陷钉成了
/// 规格**：子类过程的第 5 个参数才是子类 id，第 6 个是两处都传 0 的 `dwRefData`，那一支
/// 永远不成立，于是修复上线后屏上仍是"焦点在 EDIT 上而提示照旧在画"
/// （2026-11-01 用 `search_geom_probe.ps1` + 连拍抓屏现量）。所以这里钉的是**角色从哪儿取**。
#[test]
fn the_hint_yields_the_box_to_the_control_that_owns_it() {
    // 提示字现在画在 `ui/views/settings.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let flat: String = crate::src_scan_util::prod_src()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(
        flat.contains("iffilter.is_empty()&&!vs.search_focused"),
        "父窗又无条件把提示字画进控件的矩形里了：有焦点时就是闪烁"
    );
    assert!(
        flat.contains("search_focus_signal(id,msg)"),
        "子类过程不按第 5 个参数（子类 id）认角色了：焦点递不回来，提示永远压在控件上"
    );
    assert!(
        !flat.contains("if_data=="),
        "又拿 `dwRefData` 当子类 id 用了 —— 两处 SetWindowSubclass 传的都是 0"
    );
    assert!(
        flat.contains("app.search_focused=w.0!=0"),
        "收回来的焦点位没落到 App 上"
    );
    // 两个 EDIT 各占一个 id，且这两个 id 必须真的不同：相同就没有这条角色轴可言。
    assert_ne!(SEARCH_EDIT_SUBCLASS, RENAME_EDIT_SUBCLASS);
    assert!(
        flat.contains("SetWindowSubclass(edit,Some(edit_proc),subclass_id,0)"),
        "宿主化的 EDIT 没按传入的子类 id 注册：父窗分不出是谁在递焦点"
    );
    for (call, name) in [
        (
            "create_hosted_edit(parent,self.ui_font,SEARCH_EDIT_SUBCLASS)",
            "搜索框",
        ),
        (
            "create_hosted_edit(parent,self.ui_font,RENAME_EDIT_SUBCLASS)",
            "行内编辑",
        ),
    ] {
        assert!(
            flat.contains(call),
            "{name}那一支子类化没按 id 注册了：父窗分不出是谁在递焦点"
        );
    }
}

/// 焦点信号只属于搜索框那一支，两条消息的方向也不能反。
///
/// 抽成纯函数就是为了这一条：`edit_proc` 是 `extern "system"`，无头造不出"子类过程收到一条
/// WM_SETFOCUS"，而它偏偏是本场唯一在屏上量到过的缺陷。剩下的接线由上面那条腿钉。
#[test]
fn only_the_search_edit_reports_focus() {
    assert_eq!(
        search_focus_signal(SEARCH_EDIT_SUBCLASS, WM_SETFOCUS),
        Some(true),
        "焦点进框没递回'该让位'"
    );
    assert_eq!(
        search_focus_signal(SEARCH_EDIT_SUBCLASS, WM_KILLFOCUS),
        Some(false),
        "焦点出框没递回'该把提示画回来'"
    );
    assert_eq!(
        search_focus_signal(RENAME_EDIT_SUBCLASS, WM_SETFOCUS),
        None,
        "改名框开始递焦点了"
    );
    assert_eq!(
        search_focus_signal(RENAME_EDIT_SUBCLASS, WM_KILLFOCUS),
        None
    );
    assert_eq!(
        search_focus_signal(SEARCH_EDIT_SUBCLASS, WM_CHAR),
        None,
        "打字被当成焦点变化"
    );
    assert_eq!(
        search_focus_signal(0, WM_SETFOCUS),
        None,
        "没带 id 的调用被当成搜索框"
    );
}

/// 剪贴板页搜索框：导航键必须转给页面，改字键必须留给文本框。
#[test]
fn clip_search_forwards_navigation_keys_but_keeps_text_keys() {
    for vk in [0x09, 0x21, 0x22, 0x26, 0x28] {
        assert!(
            clip_search_key_goes_to_page(CLIP_SEARCH_EDIT_SUBCLASS, WM_KEYDOWN, vk),
            "0x{vk:02X} 应当转给页面（Tab/翻页/上下）"
        );
    }
    for vk in [0x2E, 0x24, 0x23] {
        assert!(
            !clip_search_key_goes_to_page(CLIP_SEARCH_EDIT_SUBCLASS, WM_KEYDOWN, vk),
            "0x{vk:02X} 是删字/移光标，必须留给文本框"
        );
    }
    assert!(
        !clip_search_key_goes_to_page(SEARCH_EDIT_SUBCLASS, WM_KEYDOWN, 0x09),
        "设置页搜索框后面没有列表，不许抢 Tab"
    );
    assert!(
        !clip_search_key_goes_to_page(CLIP_SEARCH_EDIT_SUBCLASS, WM_CHAR, 0x09),
        "只接 WM_KEYDOWN：WM_CHAR 是字符输入"
    );
}

/// 剪贴板弹窗搜索框：Enter/Esc 的 WM_KEYDOWN 已交给列表后，系统仍会生成一条 WM_CHAR
/// （'\r' / 0x1B）；单行 EDIT 收到它会响系统提示音。`edit_proc` 必须在 DefSubclassProc
/// 之前静默吞掉这两条 WM_CHAR（与 edit_host 的行内/设置搜索框同一口径）。
#[test]
fn the_popup_search_edit_swallows_enter_and_esc_char_messages() {
    let src = include_str!("../clipboard_popup/wndproc.rs").replace("\r\n", "\n");
    let at = src
        .find("pub(super) unsafe extern \"system\" fn edit_proc(")
        .expect("edit_proc 不见了");
    let rest = &src[at..];
    let end = rest
        .find("pub(super) fn edit_key_goes_to_list(")
        .expect("edit_proc 的收尾不见了");
    // 去掉注释行再比：注释里写着 WM_CHAR/VK_RETURN 不能算接线。
    let flat: String = rest[..end]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let guard =
        "ifmsg==WM_CHAR&&(w.0==VK_RETURN.0asusize||w.0==VK_ESCAPE.0asusize){returnLRESULT(0);}";
    assert!(
        flat.contains(guard),
        "edit_proc 没拦下 Enter/Esc 的 WM_CHAR：单行 EDIT 会 beep。实际: {flat}"
    );
    let guard_at = flat.find("ifmsg==WM_CHAR").unwrap();
    let def_at = flat
        .rfind("DefSubclassProc(hwnd,msg,w,l)")
        .expect("DefSubclassProc 不见了");
    assert!(
        guard_at < def_at,
        "WM_CHAR 拦截必须排在 DefSubclassProc 之前，否则字符已经喂给 EDIT 了"
    );
}

/// 周报数「达标」的那把尺子必须与面板/连续打卡那一份同值。
///
/// 现量症状（`goal.daily_keys = 0`）：周报里「达标天数 7 / 7（每日目标 0 次）」连零活动
/// 那天都算达标、每日活跃那栏还画 ✅，而设置页的「连续 N 天」按 `effective_goal` 兜成 1
/// 之后判成 0 天。这条对拍拿的是同一天、同一份原始目标 ⇒ 任何一边换掉尺子都会红。
#[test]
fn the_weekly_report_and_the_panel_count_goal_the_same_way() {
    use focusflow_core::stats::goal_status;
    let today = chrono::Local::now().date_naive();
    let day_key = |i: i64| {
        (today - chrono::Duration::days(i))
            .format("%Y-%m-%d")
            .to_string()
    };
    // 近 7 天（旧→新）：两个零活动日就是被"0 目标"念成达标的那两天
    let counts: [i64; 7] = [3, 0, 7, 0, 12, 1, 5];
    for raw_goal in [0i64, -5, 1, 5, 20000] {
        let rows: Vec<(String, i64)> = counts
            .iter()
            .enumerate()
            .map(|(i, c)| (day_key(6 - i as i64), *c))
            .collect();
        let st = goal_status(raw_goal, &rows, &day_key(0), 0);
        assert_eq!(st.days.len(), counts.len(), "夹具前提：近 7 天每天都有判定");
        for (i, (_, _, met)) in st.days.iter().enumerate() {
            assert_eq!(
                weekly_goal_met(counts[i], raw_goal),
                *met,
                "原始目标 {raw_goal} 下第 {i} 天（{} 次）两把尺子判得不一样",
                counts[i]
            );
        }
        if raw_goal <= 0 {
            assert!(
                !weekly_goal_met(0, raw_goal),
                "目标兜住之后，零活动那天不该算达标（原始值 {raw_goal}）"
            );
            assert!(
                weekly_goal_met(1, raw_goal),
                "兜成 1 就该按 1 判（原始值 {raw_goal}）"
            );
        }
    }
}
/// 搜索框「要不要回写」的判据：与控件里现有的字比较，只差首尾空白不算。
///
/// 这一句把缺陷的形状钉在名字上：光标放到中间打字、拖一下窗口边框，下一拍
/// `place_clip_search_edit` 就会走到这里 —— 返回 false 才轮不到 `SetWindowTextW`。
#[test]
fn the_clip_search_write_only_happens_when_the_text_really_differs() {
    assert!(!crate::app_clipboard::clip_search_needs_write(
        "abc def", "abc def"
    ));
    assert!(
        !crate::app_clipboard::clip_search_needs_write("abc def ", "abc def"),
        "行尾那个空格是用户正在打的：回写会把它吃掉并把光标弹回 0"
    );
    assert!(!crate::app_clipboard::clip_search_needs_write(
        "  abc", "abc"
    ));
    assert!(!crate::app_clipboard::clip_search_needs_write("", ""));
    assert!(
        crate::app_clipboard::clip_search_needs_write("abc", "abcd"),
        "词真的变了才该同步"
    );
    assert!(crate::app_clipboard::clip_search_needs_write("", "abc"));
}

/// 接线守卫：缩放热路径上不许重写搜索框 —— 回写必须在 `clip_search_needs_write` 之后。
#[test]
fn resizing_never_rewrites_the_clip_search_text() {
    let prod = crate::src_scan_util::prod_src();
    let at = prod
        .find("fn place_clip_search_edit(")
        .expect("place_clip_search_edit 不见了");
    let end = prod[at..]
        .find("\n    pub(crate) fn ")
        .map(|n| at + n)
        .unwrap_or(prod.len());
    let body = &prod[at..end];
    let read = body
        .find("read_hosted_edit_text")
        .expect("不先读控件里的字，就没法判断要不要写");
    let gate = body
        .find("clip_search_needs_write(")
        .expect("缩放时又无条件回写搜索框：光标会被弹回 0");
    let write = body
        .find("SetWindowTextW")
        .expect("回写不见了（这一支只在文字真的该同步时走）");
    assert!(read < gate && gate < write, "先读、再判、最后才写");
}
