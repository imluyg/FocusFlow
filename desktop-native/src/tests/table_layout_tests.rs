use super::*;

/// 数字列（次数 / 占比）必须停在下一列的左沿之前，整张表也不许越过卡片右边距。
///
/// 这块 UI 不按矩形裁切（`NO_WRAP`、不设 `DWRITE_TRIMMING`），列一旦比盒子宽，数字就
/// 直接画到下一列上 —— 设备那一页「596,600」被「还原」按钮盖住、屏上只剩「596,6」，
/// 就是他 2026-10-30 报的「直接被挡住了」。列宽改了却没人看这条时，症状只会是屏上那
/// 几个数缺一半，日志一个字都没有。
#[test]
fn the_numeric_columns_stop_before_the_next_one() {
    for w in [1000.0f32, 1200.0, 1600.0] {
        let card = left_card(w, 860.0);
        let g = table_geom(card);
        let restore = restore_button(&g, 0.0);
        assert!(
            g.x_count_right_ops < restore.left,
            "w={w}: 次数列右沿 {} 顶到了「还原」{}",
            g.x_count_right_ops,
            restore.left
        );
        assert!(
            g.x_count_right < g.x_last,
            "w={w}: 次数列右沿 {} 顶到了占比列 {}",
            g.x_count_right,
            g.x_last
        );
        assert!(
            g.x_share_left + SHARE_COL_W <= card.right - g.pad,
            "w={w}: 占比列右沿 {} 越过了卡片右边距",
            g.x_share_left + SHARE_COL_W
        );
        // 名字列先被挤扁：窗口窄到它装不下一个设备名时，该改的是窗口下限而不是继续缩。
        assert!(
            device_name_width(&g) >= 100.0,
            "w={w}: 设备名那一列只剩 {} px",
            device_name_width(&g)
        );
        // 类型标签、名字、次数三段首尾不许互相压住：标签左沿就是名字列左沿，
        // 名字从标签之后起，名字右沿再让 12 px 给次数列。
        assert!(
            device_name_x(&g) >= g.x_name + KIND_CHIP_W,
            "w={w}: 类型标签与设备名重叠了"
        );
        assert!(
            device_name_x(&g) + device_name_width(&g) < g.x_count_right_ops - NUM_COL_W,
            "w={w}: 设备名那一列画进了次数列"
        );
        assert!(
            name_col_width(&g) >= 100.0,
            "w={w}: 名字列只剩 {} px",
            name_col_width(&g)
        );
    }
}

/// 类型标签钉在设备名前面（行首同一列）。
///
/// 旧形态是名字后面飘一个右对齐的类型：名字长短不一，类型就跟着飘，按类型看榜
/// 只能一行一行读。画图那一段跑不起来，按源码钉住两端：标签从 `g.x_name` 起画、
/// 名字格读 `device_name_x` —— 只改一边的话名字会压在标签上。
#[test]
fn the_kind_chip_sits_before_the_device_name() {
    let src = crate::src_scan_util::prod_src();
    let start = src
        .find("let d = &snap.devices[idx];")
        .expect("设备行画法不见了");
    let end = src[start..]
        .find("if d.has_alias")
        .map(|n| n + start)
        .expect("还原按钮不见了");
    let body = &src[start..end];
    assert!(
        body.contains("rect(g.x_name, y + 3.0, KIND_CHIP_W, 18.0)"),
        "类型标签不在行首固定列上"
    );
    assert!(
        body.contains("device_name_x(&g)"),
        "名字格没跟着标签右移，会压在类型标签上"
    );
    assert!(!body.contains("kind_x"), "名字后面那格右对齐的类型又回来了");
}

/// 胶囊组与它左边那句读数都不许越出左卡。这块 UI 不按矩形裁切（`NO_WRAP`），越出去的字
/// 照画到右边那张卡上，点还点不中。
///
/// 改前原点写死 `card.left + 322` ⇒ 最后一颗右沿 = `card.left + 682`，装得下要 w ≥ 约 1177：
/// 1000px 超 108px、960px 超 132px ⇒ 这条对 w<1177 必红，就是它的区分性。1200px（默认宽度）
/// 改前改后只差 0.4px（698 → 697.6），默认宽度的验收坐标不动。
#[test]
fn the_pill_group_and_its_summary_stop_at_the_card_edge() {
    for w in [960.0f32, 1000.0, 1100.0, 1177.0, 1200.0, 1400.0] {
        let card = left_card(w, 860.0);
        let pills = rank_pills(card);
        let x0 = rank_pills_x0(card);
        assert!(
            pills[4].right <= card.right - 8.0,
            "w={w}: 胶囊组右沿 {} 越过了卡片右沿减 8（{}）",
            pills[4].right,
            card.right - 8.0
        );
        let sb = rank_summary_box(card, table_geom(card).pad);
        assert!(
            sb.right <= x0,
            "w={w}: 摘要框右沿 {} 顶到了胶囊组原点 {x0}",
            sb.right
        );
        assert!(
            x0 - sb.right >= SUMMARY_PILL_GAP - 0.001,
            "w={w}: 读数与胶囊贴着脸（缝 {} 小于 {SUMMARY_PILL_GAP}）",
            x0 - sb.right
        );
        // 预算与这一格同宽：按预算换算出来的像素不许超过格子，再多一个字就该装不下。
        let box_w = sb.right - sb.left;
        let budget = char_budget_at(box_w, CAPTION_PT);
        assert!(
            budget as f32 * CAPTION_PT <= box_w + 0.001,
            "w={w}: 预算 {budget} 个字按 {CAPTION_PT}px 要 {} px，格子只有 {box_w} px",
            budget as f32 * CAPTION_PT
        );
        assert!(
            (budget + 1) as f32 * CAPTION_PT > box_w,
            "w={w}: 预算保守到白少念一个字"
        );
    }
}

/// 组宽度由胶囊表导出，原点只许有一份表达式。
///
/// 钉的是**调用形态**而不是函数名：以前 `rank_pills` 与 `rank_pill_captions` 各写一遍
/// `card.left + 322`，改一处忘一处 ⇒ 点中的是胶囊、画的是另一处。有人再手抄一份时这条要红。
#[test]
fn the_pill_group_origin_and_width_have_one_source_each() {
    assert_eq!(PILL_DX.len(), 5);
    assert_eq!(
        rank_pill_group_w(),
        PILL_DX[4] + PILL_W,
        "组宽度该由最后一颗的右沿导出，别写第二个常数"
    );
    let card = left_card(1200.0, 860.0);
    assert!(
        (rank_pills(card)[4].right - (rank_pills_x0(card) + rank_pill_group_w())).abs() < 0.001,
        "最后一颗右沿与 x0 + 组宽度不是同一个数"
    );
    assert!(
        (rank_pill_captions(card).0.left - rank_pills_x0(card)).abs() < 0.001,
        "两句小字的原点不是胶囊组那一份"
    );
    // O1.1：胶囊几何与组宽已拆到 `layout.rs`，扫「不含 ui」那份夹具。
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod: String = src
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        prod.matches("fn rank_pills_x0(").count(),
        1,
        "倒推原点的表达式被人抄了第二份"
    );
    for f in [
        "fn rank_pills(",
        "fn rank_pill_captions(",
        "fn rank_summary_box(",
    ] {
        let at = prod.find(f).unwrap_or_else(|| panic!("{f} 不见了"));
        let body: String = prod[at..].chars().take(320).collect();
        assert!(
            body.contains("rank_pills_x0(card)"),
            "{f} 不再读那份倒推的原点：
{body}"
        );
    }
    assert!(
        !prod.contains("card.left + 322"),
        "又出现写死的胶囊原点：窄窗口下它会顶出卡片"
    );
}

/// 窄窗口下那句长读数**当场被夹**，而且夹完还在格子内；默认宽度下短句子一个字不动。
///
/// 只把格子收窄不等于屏上不再顶出去 —— 判据要看见那串字确实变短。这条同时钉住字号取的
/// 是 `caption` 那一档：借隔壁那档时，换算出来的字数与屏上像素不是一把尺子。
#[test]
fn a_long_summary_is_clipped_inside_the_narrow_box() {
    let card = left_card(960.0, 860.0);
    let sb = rank_summary_box(card, table_geom(card).pad);
    let box_w = sb.right - sb.left;
    let long = "共 1,478,603 次";
    assert!(
        long.chars().count() > char_budget_at(box_w, CAPTION_PT),
        "夹具前提：这句在窄窗口下本来就该长到装不下（格子 {box_w}px）"
    );
    let clipped = clip_middle(long, char_budget_at(box_w, CAPTION_PT));
    assert_ne!(clipped, long, "窄窗口下这句一个字都没被夹 = 夹取没接上");
    assert!(
        clipped.chars().count() <= char_budget_at(box_w, CAPTION_PT),
        "夹完还在预算外：{clipped}"
    );
    assert!(clipped.contains('…'), "中间那段要标成省略：{clipped}");
    // 默认宽度那一格：短句子不许被这条夹取误伤。
    let wide = rank_summary_box(
        left_card(1200.0, 860.0),
        table_geom(left_card(1200.0, 860.0)).pad,
    );
    assert_eq!(
        clip_middle(long, char_budget_at(wide.right - wide.left, CAPTION_PT)),
        long,
        "默认宽度下不该动字"
    );
}
