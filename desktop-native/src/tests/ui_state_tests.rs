//! 设置页运行态与模态的非纯逻辑接线守卫。
//!
//! 本仓的 `App` 不靠真实 HWND 进单测；这里钉住三条会直接影响用户操作的接线：
//! 托盘切剪贴板必须刷新快照、后台动作忙时动作行不能打开确认框、确认框打开时
//! 悬停不能继续点亮被盖住的设置控件。纯判据各自住在实现模块里，由各自的用例覆盖。

/// 只去掉整行注释，避免新增的注释恰好包含调用文本而让守卫假绿。
fn without_line_comments(src: &str) -> String {
    src.replace("\r\n", "\n")
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 托盘「记录剪贴板」改完配置必须刷新快照：暂停采集时后台那一拍会走复用捷径
/// （只看数据代次/周期/日期），不会因为配置改了重新载入，设置页便一直显示旧值；
/// 用户再点设置行时还会按旧值取反，第一下失效。
#[test]
fn tray_clipboard_toggle_refreshes_the_snapshot() {
    let src = without_line_comments(include_str!("../app_actions.rs"));
    let start = src
        .find("pub(crate) fn toggle_clipboard")
        .expect("toggle_clipboard 不见了");
    let end = src[start..]
        .find("clipboard_popup::notify_changed();")
        .expect("toggle_clipboard 的结尾锚不见了")
        + start;
    let body = &src[start..end];
    assert!(
        body.contains("self.refresh_now();"),
        "切完剪贴板开关没有刷新快照：设置页会停在旧状态，第一次点击按旧值取反"
    );
}

/// 后台动作跑着时，设置页的动作行画成灰色；点击/Enter 也必须直接忽略，
/// 不能先弹确认框再让 `run_action` 因 busy 静默吞掉确认结果。
#[test]
fn busy_action_rows_do_not_open_confirmations() {
    let src = without_line_comments(include_str!("../app_click.rs"));
    let start = src.find("pub(crate) fn on_click").expect("on_click 不见了");
    let cleanup = src[start..]
        .find("self.cleanup_confirm = true;")
        .expect("清理确认打开点不见了")
        + start;
    let prefix = &src[start..cleanup];
    assert!(
        prefix.contains("settings_row_accepts_pointer(self.busy, &items[idx])"),
        "动作行缺少 busy 守卫：灰掉的行仍能打开清理/截图/恢复确认，确认时结果被吞"
    );
}

/// 清理/截图清理/恢复确认框打开时，底层设置行与分类都被盖住；命中测试
/// 必须先看确认模态并返回 None，否则悬停高亮与手型会落在点不到的控件上。
#[test]
fn confirmation_modals_block_settings_hover_targets() {
    let src = without_line_comments(include_str!("../app_input.rs"));
    let start = src
        .find("pub(crate) fn control_at")
        .expect("control_at 不见了");
    let settings = src[start..]
        .find("V_SETTINGS => {")
        .expect("control_at 的 V_SETTINGS 分支不见了")
        + start;
    let nav = src[settings..]
        .find("for i in 0..SETTINGS_CATS.len()")
        .expect("设置页分类导航循环不见了")
        + settings;
    let block = &src[settings..nav];
    assert!(
        block.contains("confirm_modal_open("),
        "V_SETTINGS 命中测试没有先拦确认模态：框下的行仍会亮、仍出鼠标手型"
    );
}

/// 后台动作运行期间，设置页动作行画成灰色且点击被忽略；命中测试也必须把它当成
/// 不可命中的目标，不能还亮起整行、给出鼠标手型 —— 否则用户看到的是「点得到」
/// 的承诺，点下去却没有任何反应。
#[test]
fn busy_action_rows_are_not_hover_targets() {
    let src = without_line_comments(include_str!("../app_input.rs"));
    let start = src
        .find("pub(crate) fn control_at")
        .expect("control_at 不见了");
    let settings = src[start..]
        .find("V_SETTINGS => {")
        .expect("control_at 的 V_SETTINGS 分支不见了")
        + start;
    let end = src[settings..]
        .find("V_CLIPBOARD => {")
        .expect("V_SETTINGS 分支后面的 V_CLIPBOARD 不见了")
        + settings;
    let block = &src[settings..end];
    assert!(
        block.contains("settings_row_accepts_pointer(self.busy, &items[i])"),
        "V_SETTINGS 命中测试没有走 busy 动作行守卫：灰掉的行仍会高亮/出手型"
    );
}

/// busy 只拦动作行：其余设置行（布尔/枚举/滑条/导航）在后台动作期间照常可用。
#[test]
fn busy_only_blocks_action_rows_as_pointer_targets() {
    use crate::settings_page::{settings_row_accepts_pointer, Basic, SItem};
    assert!(
        !settings_row_accepts_pointer(true, &SItem::Action(0)),
        "后台动作运行时动作行不可悬停/点击"
    );
    assert!(
        settings_row_accepts_pointer(false, &SItem::Action(0)),
        "空闲时动作行正常可用"
    );
    for item in [
        SItem::Header("数据操作"),
        SItem::Basic(Basic::Autostart),
        SItem::Setting(0),
    ] {
        assert!(
            settings_row_accepts_pointer(true, &item),
            "busy 只拦动作行，别的设置行照常可点"
        );
    }
}

/// 三种确认框任意一个开着都算模态；都关着时设置页照常命中。
#[test]
fn any_confirmation_modal_counts_as_open() {
    use crate::app_input::confirm_modal_open;
    assert!(confirm_modal_open(true, false, false));
    assert!(confirm_modal_open(false, true, false));
    assert!(confirm_modal_open(false, false, true));
    assert!(
        !confirm_modal_open(false, false, false),
        "没有确认框时不能把整页命中都拦掉"
    );
}
