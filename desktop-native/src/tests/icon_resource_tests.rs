use super::*;

/// 把资源表那份拼回 `.ico` 后，必须与随包的原始文件**逐字节相同**。
///
/// 这条是"托盘可以不再依赖散文件"的地基：字节相同 ⇒ 走的是 `Icon::from_path`
/// 那条已经验证过的解码路径，颜色与 alpha 不经过第二把尺子（贴图过曝那次就是
/// 多了一道转换）。
/// 真的从**这个可执行文件自己的资源表**里取出那颗图。
///
/// 前两条钉的是形状与顺序，这条把整条链跑完一遍：`build.rs` 写进镜像的
/// `RT_GROUP_ICON`（id 1）能被 `Icon::from_resource` 解出来 ⇒ 托盘不再需要
/// `assets\` 那个散文件也在。拿不到就是资源根本没链进镜像，那时这条要先红。
#[test]
fn the_tray_icon_resolves_from_this_executables_resource_table() {
    Icon::from_resource(1, Some((16, 16))).unwrap_or_else(|e| panic!("镜像里那颗图取不出来：{e}"));
}

/// 取图顺序按调用形状钉：先镜像资源，再散文件，圆点只当最后的退路。
/// 这条盯的是"少接一份"那一族：`build.rs` 那份资源一直在，只是运行时没人读它。
#[test]
fn the_tray_and_the_title_bar_both_ask_the_module_first() {
    // O1.1：托盘/标题栏取图已拆到 `app_boot.rs`。
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    let at = prod
        .find("fn tray_icon_image")
        .expect("托盘取图函数的起点找不到了");
    let tray = &prod[at..prod[at..]
        .find("\nfn ")
        .map(|e| at + e)
        .unwrap_or(prod.len())];
    let m = tray
        .find("Icon::from_resource(1, Some((side, side)))")
        .expect("托盘要先问镜像里的 RT_GROUP_ICON");
    let f = tray.find("app_icon_file()").expect("散文件仍是第二顺位");
    assert!(m < f, "顺序反了：镜像资源该在散文件之前");
    assert!(
        prod.contains("LoadIconW(Some(hinst), PCWSTR(1usize as *const u16))"),
        "标题栏/任务栏那颗也要先取镜像里的 RT_GROUP_ICON"
    );
}
