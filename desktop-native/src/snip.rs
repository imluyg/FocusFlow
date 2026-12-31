//! 截图：热键一按就**冻结整块虚拟屏**，在冻结下来的画面上拖选/点选，
//! 松手即存（`[hotkey] snip`）或就地标注后存盘 + 进剪贴板 + 贴图（`[hotkey] snip_annotate`）。
//!
//! 为什么必须先冻结再选区（而不是"选好之后再抓屏"）：
//! * 悬停才出现的东西（菜单、tooltip、右键菜单）在第二次抓屏时早就没了；
//! * 蒙版压着的画面与最终出图的画面必须同源，否则用户选的不是他拿到的那张；
//! * 出图从冻结缓冲里逐行裁，不再依赖"松手那一刻屏幕恰好没变"。
//!
//! 选区一旦定下（标注模式），覆盖层**不退**：八向手柄改大小、方向键挪 1 像素、
//! Shift+方向键改 1 像素、工具条贴在选区下方，画上去的每一笔实时压在真图上，
//! 撤销/重做都有。所有裁决（几何、压暗、马赛克、工具条排版、命名去重）都是纯函数，
//! 脱离窗口就能被用例断言。

use std::sync::Mutex;
use std::time::Instant;

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen,
    CreateRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, EndPaint, ExtCreatePen, GetClipBox,
    GetDC, GetStockObject, GetTextExtentPoint32W, InvalidateRect, LineTo, MoveToEx, Rectangle,
    ReleaseDC, SelectClipRgn, SelectObject, SetBkMode, SetDIBitsToDevice, SetTextColor, TextOutW,
    BITMAPINFO, BS_SOLID, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, FW_NORMAL, HBITMAP, HDC, HGDIOBJ, HPEN, LOGBRUSH, NULL_BRUSH,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_ENDCAP_ROUND, PS_GEOMETRIC, PS_JOIN_ROUND, PS_SOLID,
    SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::EM_LIMITTEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{floating, open_pin, tracing_note, WM_EDIT_DONE};

/// 蒙版压暗系数：选区外每个通道乘 `VEIL_MUL/255`。255 = 不压暗，0 = 全黑。
const VEIL_MUL: u32 = 140;
/// 马赛克一格多大（物理像素）。与旧 Webview 版同一把尺子。
const MOSAIC_CELL: i32 = 10;
/// 松手至少要拖出这么大才算"框了一个区域"，否则按"单击选窗口"那条手势处理。
const MIN_DRAG: i32 = 4;
/// 选区/一笔的最小尺寸。
const MIN_SEL: i32 = 2;
/// 未定选区时，屏幕坐标读数放在左上角，不跟随光标占用画面。
const COORD_Y: i32 = 12;
/// 八向手柄的命中边长（中心向四周各扩一半）。
const HANDLE_PX: i32 = 8;
/// 工具条一行的高、按钮间距、组间距、条内边距。
const BAR_ROW_H: i32 = 26;
const BAR_GAP: i32 = 6;
const BAR_GROUP_GAP: i32 = 14;
const BAR_PAD: i32 = 6;
/// 覆盖层**闲置**这么多毫秒就自己退（截图是"顺手按一次"的工具，忘了它整张桌面会一直被压住）。
/// 这是闲置闸：鼠标动一下、键按一下就重新计时，所以正在画的人不会被它掐掉。
const SNIP_TIMEOUT_MS: u32 = 180_000;
/// 绝对上限：标注这一条最多挂 10 分钟，松手即存那条最多 60 秒（旧 Webview 版同一对数）。
/// 有闲置闸就必须还有这一条，否则"手一直放着鼠标动"能把覆盖层挂一下午。
const SNIP_CEILING_ANNOTATE_MS: u64 = 600_000;
const SNIP_CEILING_QUICK_MS: u64 = 60_000;
/// 那个定时器 id（`0x534E` = 'SN'）。验收脚本按同一个数投一条 WM_TIMER 过来催它响。
const SNIP_TIMEOUT_TIMER: usize = 0x534E;
/// 覆盖层的窗口类名：验收夹具按它等窗口，改名要连着改脚本。
const OVERLAY_CLASS: &str = "FocusFlowSnipOverlay";
/// 选区边框与高亮用的橙色（旧 Webview 版同一色，#F79C5B）。
const ACCENT: u32 = rgb(247, 156, 91);
/// 工具条底色 / 按钮底色 / 按钮描边。
const BAR_BG: u32 = rgb(26, 20, 18);
const BTN_BG: u32 = rgb(53, 46, 46);
const BTN_EDGE: u32 = rgb(80, 69, 64);

/// RGB 拼成 GDI 的 COLORREF。
///
/// COLORREF 的布局是 `0x00BBGGRR`（最低字节是红），按 `#RRGGBB` 的直觉去写就会把红蓝对调 ——
/// 红色画出来是蓝色，而"这条线是橙色的"这种说法在代码里看不出来，只有像素能拆穿。
const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    (b << 16) | (g << 8) | r
}

/// 一条标注的画笔参数。颜色/粗细/字号必须**跟着每一笔存**，否则事后换调色板会把已画的笔迹染色。
#[derive(Clone, Copy, Debug)]
pub struct Style {
    /// GDI COLORREF（0x00BBGGRR）
    pub rgb: u32,
    /// 线宽（物理像素）
    pub w: i32,
    /// 字号（物理像素，用作 CreateFontW 的高度绝对值）
    pub font: i32,
}

/// 标注的形状。坐标是**选区本地坐标**（0..选区宽 / 0..选区高）：
/// 选区事后被搬动或改大小，笔迹跟着图走，落盘时也不必再换算。
#[derive(Clone, Debug)]
pub enum Shape {
    /// 空心方框 (x, y, w, h)
    Rect(i32, i32, i32, i32),
    /// 箭头 (x0, y0, x1, y1)
    Arrow(i32, i32, i32, i32),
    /// 画笔：一条折线
    Pen(Vec<(i32, i32)>),
    /// 色块：实心填充 (x, y, w, h)
    Block(i32, i32, i32, i32),
    /// 马赛克：对**原始底图**那一块做格子平均 (x, y, w, h)
    Mosaic(i32, i32, i32, i32),
    /// 文字 (x, y, 文本)
    Text(i32, i32, String),
}

#[derive(Clone, Debug)]
pub struct Mark {
    pub shape: Shape,
    pub style: Style,
}

/// 正在拖的是哪一种。`Mark` 是"在选区里落一笔"，不是新的选区。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Drag {
    /// 重新框一个选区
    New,
    /// 标注阶段在选区外按下：先只记起点，真的拖过 `MIN_DRAG` 才升成 `New`。
    /// 这样一次误点不会把已经画好的标注和整场截图一起清掉。
    NewPending,
    /// 八向手柄之一（0=左上 1=上 2=右上 3=右 4=右下 5=下 6=左下 7=左）
    Handle(u8),
    /// 标注工具正在画
    Mark,
    /// 搬第 N 笔（按下时已把当前状态压进撤销栈，所以一次拖动 = 一步撤销）
    Pick(usize),
    /// 拖第 N 笔的某个角手柄（0=左上 1=右上 2=右下 3=左下）改它的大小
    Endpoint(usize, u8),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    /// 还没有选区：悬停预览窗口边界，拖出即选区
    Select,
    /// 选区已定（标注模式）：手柄、工具条、落笔都在这一个阶段
    Adjust,
}

/// 拖动只在左键**仍按着**时继续：覆盖层没有 `WM_CANCELMODE` / `WM_CAPTURECHANGED`
/// 那一支，Alt+Tab、别的程序抢走捕获、或在覆盖层外面松开鼠标之后，`WM_MOUSEMOVE`
/// 照样会进来。不认这一条的话，选区/标注会跟着一个已经松开（甚至不在本窗口上）的
/// 指针继续变形 —— 再移回来时用户看到的是自己被"粘住"的框。
fn drag_without_button(drag: Option<(Drag, i32, i32)>, lbutton: bool) -> Option<(Drag, i32, i32)> {
    if lbutton {
        drag
    } else {
        None
    }
}

/// 标注阶段在选区外按下之后，鼠标要真的拉出这么大才算是"重新框选"。
/// 阈值与松手判定共用 `MIN_DRAG`：小于它的一下只是点击，不该清掉已画好的标注。
///
/// **两轴都要过**，与 [`release_outcome`] 同一把尺子：只按一轴移动会拉出零高度/零宽度的
/// 选区，那个形状松手时判不成 `Commit`（`Cancel` 或改成点中的窗口），而升级那一刻已经
/// 离开 Adjust —— 于是"横着抖了 5 像素"会把整场标注连同选区一起丢掉。
fn pending_new_should_promote(sx: i32, sy: i32, x: i32, y: i32) -> bool {
    (x - sx).abs() >= MIN_DRAG && (y - sy).abs() >= MIN_DRAG
}

/// 鼠标左键在拖动途中抬起（或捕获被别的窗口抢走）时收掉这一拖；
/// 若刚才是在标注阶段重选，把选区与阶段退回重选前，旧标注仍在原坐标系里。
/// 返回是否真的从有拖动态变成了无拖动（调用方据此决定重绘）。
fn apply_drag_without_button(s: &mut SnipState, lbutton: bool) -> bool {
    let had_drag = s.drag.is_some();
    s.drag = drag_without_button(s.drag, lbutton);
    if !had_drag || s.drag.is_some() {
        return false;
    }
    if let Some(prev) = s.reselect_from.take() {
        s.sel = prev;
        s.phase = Phase::Adjust;
        s.hover = None;
    }
    true
}

/// 新选区确认、进入标注前的状态复位。旧失败回执属于上一笔，必须一起清掉；
/// 否则重画时那句红字会一直挂在新区上，像是这次也失败了。
fn start_annotate_for_selection(s: &mut SnipState) {
    s.drag = None;
    s.pen_pts.clear();
    s.phase = Phase::Adjust;
    s.hover = None;
    s.marks.clear();
    s.undo_stack.clear();
    s.redo_stack.clear();
    s.selected = None;
    s.notice = None;
    s.reselect_from = None;
}

/// 覆盖层上"单击选窗口"看到的一条候选：Z 序里的一个顶层窗口，带上判得动的四件事。
#[derive(Clone, Debug)]
struct Candidate {
    visible: bool,
    /// DWM 判定为 cloaked（挂在其他虚拟桌面、挂起 UWP 等）：窗口标志仍是可见，
    /// 但屏幕上没有它，单击选窗必须跳过。
    cloaked: bool,
    /// left, top, right, bottom（屏幕坐标）
    rect: (i32, i32, i32, i32),
    /// 窗口类名：`Progman`/`WorkerW` 是桌面本身，单击它们不算"选中一个窗口"。
    class: String,
}

/// 工具条上的一颗按钮（覆盖层客户区坐标）。
#[derive(Clone, Debug)]
pub struct BarBtn {
    /// ASCII 的稳定 id：验收脚本按它找按钮，中文标签改了脚本也不会瞎。
    pub id: &'static str,
    pub label: &'static str,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 工具条定义（顺序 = 屏上顺序）。第四项 `true` = 与上一组之间多留一段间隔。
const BAR_SPECS: &[(&str, &str, i32, bool)] = &[
    ("pick", "选", 36, true),
    ("rect", "方框", 44, true),
    ("arrow", "箭头", 44, false),
    ("pen", "画笔", 44, false),
    ("mosaic", "马赛克", 56, false),
    ("block", "色块", 44, false),
    ("text", "文字", 44, false),
    ("c1", "红", 30, true),
    ("c2", "黄", 30, false),
    ("c3", "黑", 30, false),
    ("c4", "白", 30, false),
    ("w1", "细", 32, true),
    ("w2", "粗", 32, false),
    ("f1", "小", 32, true),
    ("f2", "中", 32, false),
    ("f3", "大", 32, false),
    ("undo", "撤销", 52, true),
    ("redo", "重做", 52, false),
    ("pin", "贴图", 52, false),
    ("save", "完成", 52, false),
    ("cancel", "取消", 52, false),
];

/// 调色板（与旧 Webview 版同一四色，默认红）。
const PALETTE: [(u32, &str); 4] = [
    (rgb(255, 45, 45), "c1"),
    (rgb(255, 212, 0), "c2"),
    (rgb(0, 0, 0), "c3"),
    (rgb(255, 255, 255), "c4"),
];
/// 线宽两档（细/粗）。
const WIDTHS: [(i32, &str); 2] = [(3, "w1"), (7, "w2")];
/// 字号三档（物理像素高）。
const FONTS: [(i32, &str); 3] = [(18, "f1"), (30, "f2"), (48, "f3")];
/// 工具 id -> `tool` 编号。
const TOOLS: [&str; 7] = ["rect", "arrow", "pen", "mosaic", "block", "text", "pick"];

/// 覆盖层的双缓冲：一块整屏尺寸的 32bpp DIB 段 + 只把它的位图选进去的内存 DC。
///
/// 为什么要它：以前每一帧先把压暗的整屏推上窗口、再把选区那份原图推第二遍，两遍都是
/// 全屏 `SetDIBitsToDevice`。第一遍画完到第二遍画完之间，那块屏在合成器眼里就是"暗的一帧"，
/// 拖框时人看到的正是这个闪；而每帧几毫秒的搬运又让选区跟不上手，看起来像放幻灯片。
/// 合成进内存、最后**一把** `BitBlt` 交给窗口：窗口每帧只被碰一次，且只画该变的那块。
/// 句柄与像素指针存整数：静态量要 `Send`（和本文件里 `overlay` / `text_edit` 同一个理由）。
#[derive(Clone, Copy)]
struct BackBuffer {
    mem: isize,
    dib: isize,
    old: isize,
    bits: usize,
    w: i32,
    h: i32,
}

impl BackBuffer {
    const fn empty() -> Self {
        BackBuffer {
            mem: 0,
            dib: 0,
            old: 0,
            bits: 0,
            w: 0,
            h: 0,
        }
    }
    /// 是不是这一块屏（拔屏/改分辨率后虚拟屏尺寸会变，旧的那块必须还掉重开）。
    fn fits(&self, w: i32, h: i32) -> bool {
        self.bits != 0 && self.w == w && self.h == h
    }
}

/// 一次截图的全部状态（同一时刻只允许一个覆盖层，所以是一个静态量）。
/// 上一次已经落成的那张图（按 PNG 内容识别），供 Enter 重试时复用。
///
/// "落盘成、剪贴板没成"时覆盖层故意留着让人再按一次；旧实现那一按会把同一张图
/// 再写一个 `_2` 文件 —— 剪贴板被别的程序占着时，重试几次就在 screenshots/ 里
/// 留下几张一模一样的截图。哈希不同（改了标注/选区）才写新的。
struct SavedRetry {
    png_hash: String,
    name: String,
    abs: std::path::PathBuf,
}

pub struct SnipState {
    /// 覆盖层在不在：`start` 用它挡住"热键连按"，`WM_DESTROY` 负责复位。
    active: bool,
    /// 这一次松手后进标注还是直接存。
    annotate: bool,
    /// 这一次松手即贴图（存盘 + 进剪贴板 + 钉到桌面），不进标注、也不显示工具条。
    pin: bool,
    phase: Phase,
    /// 覆盖层窗口在屏幕上的原点（= 建它那一刻的虚拟屏原点）：客户区坐标 + 它 = 屏幕坐标。
    origin: (i32, i32),
    /// 冻结下来的整块虚拟屏（BGRA、自上而下）与它的尺寸；压暗后的第二份用于蒙版。
    base: Vec<u8>,
    dim: Vec<u8>,
    base_w: i32,
    base_h: i32,
    /// 选区（覆盖层客户区坐标，与 base 的像素 1:1）。
    sel: (i32, i32, i32, i32),
    /// 上一次把工具条落点亮进日志时的那份选区（`None` = 这一场还没亮过）。
    ///
    /// 工具条贴在选区下面，选区一改它的落点就跟着改。日志是验收脚本唯一的瞄准依据
    /// （脚本注释写着"不自己抄一遍排版"），所以几何必须跟着选区一起更新：
    /// 原来只在选区确认那一次打，拖过角、按过方向键之后屏上的按钮已经换了地方，
    /// 而日志里还是旧的那一份 —— 按旧落点提交点到选区里，症状长得像"改完尺寸出不了图"。
    geom_sel: Option<(i32, i32, i32, i32)>,
    /// 正在拖：拖法 + 起点；`cur` 是当前点，`pen_pts` 是画笔已走过的点（选区本地坐标）。
    drag: Option<(Drag, i32, i32)>,
    /// 标注阶段拖出新选区时先记下原选区：捕获/按键中途丢失要退回它，
    /// 否则会停在 Select 且旧标注按新选区原点错位。
    reselect_from: Option<(i32, i32, i32, i32)>,
    cur: (i32, i32),
    pen_pts: Vec<(i32, i32)>,
    /// 悬停命中的窗口矩形（Select 阶段的亮区预览）。
    hover: Option<(i32, i32, i32, i32)>,
    /// 冻结那一刻的窗口清单（Z 序顶→底）。一次成图，鼠标移动不再 EnumWindows。
    hits: Vec<Candidate>,
    marks: Vec<Mark>,
    /// 撤销/重做按**快照**存：加一笔、搬一笔、删一笔都先压一份当前状态，
    /// 于是三条改动路共用同一个"退回去"的定义（原来只存"最后一笔"，搬/删没法撤销）。
    undo_stack: Vec<Vec<Mark>>,
    redo_stack: Vec<Vec<Mark>>,
    /// 被选中的那一笔（下标，只在"选择"工具下有意义）。
    selected: Option<usize>,
    /// 按下"搬/改角"时先记着这一笔，**真改到东西才存进撤销栈**（空点击不吃撤销步）。
    undo_pending: bool,
    /// 当前工具（[`TOOLS`] 下标）。
    tool: u8,
    color: u32,
    width: i32,
    font: i32,
    /// 文字标注的原生 EDIT 子窗口（存 isize：静态量要 Send）与落点（选区本地坐标）。
    text_edit: isize,
    text_at: (i32, i32),
    /// 当前覆盖层的句柄数值（静态量要 Send）：再按一次标注热键要靠它放弃在飞的这一次。
    overlay: isize,
    /// 拉起这次截图的主窗口（各处传进来的都是它）：出图结果那句话说给它挂进状态读数。
    owner: isize,
    /// 出图没成时写在屏上的那句原因（覆盖层为此**不退**，Enter 再试、Esc 放弃）。
    notice: Option<String>,
    /// 上一张已经落盘的图（同一场里按 PNG 内容复用，见 [`SavedRetry`]）。
    saved_retry: Option<SavedRetry>,
    /// 冻结时把悬浮窗藏了：退出时要按原样还回去。
    pill_was: bool,
    /// 自退时限的两把表：`started_at` 只对绝对上限，`last_input` 只对闲置闸。
    /// 定时器按 [`snip_tick`] 算出的间隔反复重挂，所以动一下鼠标就把闲置那一头续上。
    started_at: Option<Instant>,
    last_input: Option<Instant>,
    ceiling_ms: u64,
    /// 这一帧的双缓冲（见 [`BackBuffer`]）：建在第一次绘制，覆盖层关掉就还。
    back: BackBuffer,
    /// 上一帧画在蒙版**之上**的那一块（见 [`frame_content`]）。下一帧先把这一块恢复成
    /// 纯蒙版、再画新的这一帧碰过的块，于是每帧只搬这一小块像素，屏幕上也才不会
    /// 把上一帧的选区边框留在原地。
    frame_dirty: (i32, i32, i32, i32),
    /// 窗口表面有没有被完整交过一次。第一次上屏（或双缓冲换过一块）之前，表面里
    /// 是还没写过的东西，那一帧必须整屏交，不能只交一角。
    presented_all: bool,
    /// 上一帧合成时**实际搬了多少字节**（[`compose_into_region`] 的返回值）。
    /// 毫秒在这台机器上有 ±1.5 ms 的噪声，字节数没有：拖框探针逐拍读它，
    /// 于是"每帧只碰动过的那一块"在真实绘制路径上也是可判的，不只是纯函数可判。
    last_moved: usize,
}

const fn default_state() -> SnipState {
    SnipState {
        active: false,
        annotate: false,
        pin: false,
        phase: Phase::Select,
        origin: (0, 0),
        base: Vec::new(),
        dim: Vec::new(),
        base_w: 0,
        base_h: 0,
        sel: (0, 0, 0, 0),
        geom_sel: None,
        drag: None,
        reselect_from: None,
        cur: (0, 0),
        pen_pts: Vec::new(),
        hover: None,
        hits: Vec::new(),
        marks: Vec::new(),
        undo_stack: Vec::new(),
        redo_stack: Vec::new(),
        selected: None,
        undo_pending: false,
        tool: 0,
        color: PALETTE[0].0,
        width: WIDTHS[0].0,
        font: FONTS[1].0,
        text_edit: 0,
        text_at: (0, 0),
        overlay: 0,
        owner: 0,
        notice: None,
        saved_retry: None,
        pill_was: false,
        started_at: None,
        last_input: None,
        ceiling_ms: SNIP_CEILING_QUICK_MS,
        back: BackBuffer::empty(),
        frame_dirty: (0, 0, 0, 0),
        presented_all: false,
        last_moved: 0,
    }
}

static SNIP: Mutex<SnipState> = Mutex::new(default_state());
static SNIP_HITS: Mutex<Vec<Candidate>> = Mutex::new(Vec::new());

/// 覆盖层 UI 的缩放（千分比）。冻结图、选区与出图像素永远是 1:1 物理像素；
/// 只有工具条/手柄/读数/标注字号这些"画在人眼前"的尺寸按这个数放大。
///
/// 覆盖层只有一个、消息都跑在同一条线程上，所以这一格不需要锁；`start()` 按覆盖层
/// 窗口的 DPI 写入，`WM_DESTROY` 复位成 1.0。默认 1.0 让所有纯几何用例与 100% DPI
/// 的验收脚本保持原样。
static UI_SCALE_MILLI: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1000);

fn ui_scale() -> f32 {
    UI_SCALE_MILLI.load(std::sync::atomic::Ordering::Relaxed) as f32 / 1000.0
}

fn set_ui_scale(scale: f32) {
    let s = if scale.is_finite() {
        scale.clamp(1.0, 3.0)
    } else {
        1.0
    };
    UI_SCALE_MILLI.store(
        (s * 1000.0).round() as u32,
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// 把 DIP 常量换算成物理像素；只用于 UI 尺寸，不用于选区/像素坐标。
fn ui_at(v: i32, scale: f32) -> i32 {
    ((v as f32) * scale).round() as i32
}

fn ui(v: i32) -> i32 {
    ui_at(v, ui_scale())
}

// 纯几何 / 像素裁决在 `snip/geometry.rs`（子模块文件，`snip.rs` 仍是本体）。
mod geometry;
pub use geometry::*;

// GDI 绘制（后台缓冲/笔刷/字体/标记与工具条的画法）在 `snip/draw.rs`。
mod draw;
pub use draw::*;

// 出图与保存回执（合成、落盘、剪贴板/贴图回执、快速失败回退）在 `snip/commit.rs`。
mod commit;
pub use commit::*;

// 窗口清单 / 悬停命中（枚举窗口、DWM 边界、排除自己与桌面）在 `snip/candidates.rs`。
mod candidates;
use candidates::*;
// 覆盖层：窗口过程与鼠标/键盘交互、撤销（状态机的那一半）在 `snip/overlay.rs`。
mod overlay;
pub use overlay::*;
// ===== 对外入口 =====

/// 覆盖层已经开着的时候又按了一次热键，该怎么办。
///
/// 旧 Webview 版的口径：**再按一次标注热键 = 放弃在飞的这一次**（重开一次新的），
/// 而另一条热键（松手即存）重按只出声不重开 —— 它的语义是"我要立刻出一张"，
/// 在飞的选区被吃掉反而更糟。写成纯函数是因为"哪条键能打断"最容易写反。
pub fn repress_action(active: bool, pressed_annotate: bool) -> Repress {
    if !active {
        Repress::Open
    } else if pressed_annotate {
        Repress::AbandonAndOpen
    } else {
        Repress::Busy
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Repress {
    /// 没有在飞的会话，正常开
    Open,
    /// 有在飞的会话，但按的是标注键：先放弃它再开新的
    AbandonAndOpen,
    /// 有在飞的会话且不该打断
    Busy,
}

/// 覆盖层那把自退表怎么读：**闲置**与**绝对**两条一起判（旧 Webview 版就是这个双闸）。
///
/// 只有闲置闸，一个不时动一下鼠标的人能把覆盖层挂一整天；只有绝对闸，认真标注的人会被
/// 三分钟那一刀掐掉。两个都还剩 ⇒ 取更近的那一段重挂定时器，于是绝对那一条能按点落地，
/// 而闲置那一条每被续一次就从当下重新数。
pub fn snip_tick(idle_left: i64, absolute_left: i64) -> SnipTick {
    if absolute_left <= 0 {
        SnipTick::Absolute
    } else if idle_left <= 0 {
        SnipTick::Idle
    } else {
        SnipTick::Wait(idle_left.min(absolute_left) as u32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SnipTick {
    /// 还早，这么多毫秒之后再看一次
    Wait(u32),
    /// 闲置到点：没人碰它，自己退
    Idle,
    /// 绝对上限到点：哪怕正在动也要退
    Absolute,
}

/// 这一次会话的**绝对上限**给多少毫秒：标注模式 10 分钟、松手即存 60 秒。
/// 写成一个小函数是因为这两个数与闲置闸 180 秒的关系是硬的：
/// 标注的上限必须比闲置大（否则"续表"没意义），快速的必须比闲置小（否则第一枪不是它）。
pub fn snip_ceiling_ms(annotate: bool) -> u64 {
    if annotate {
        SNIP_CEILING_ANNOTATE_MS
    } else {
        SNIP_CEILING_QUICK_MS
    }
}

/// 打开截图覆盖层（托盘菜单/设置页按钮/截图热键/测试钩子都走这里）。
///
/// `annotate` = 松手后就地标注；`false` = 松手即存（PNG + 剪贴板），与旧版两条热键的分工一致。
pub fn start(owner: HWND, annotate: bool) {
    start_mode(owner, annotate, false);
}

/// 打开覆盖层并进入「并贴图」直达模式：框选（或单击选窗口）松手后立刻
/// 存盘 + 进剪贴板 + 钉到桌面，跳过工具条、不能标注。
pub fn start_pinned(owner: HWND) {
    start_mode(owner, false, true);
}

/// `start` / `start_pinned` 的共同实现。`pin` 表示松手即贴图（不进标注、不显示工具条）。
///
/// 顺序是这条路的要害：先藏悬浮窗 → 冻结整块虚拟屏 → 再建覆盖层。
/// 反过来做的话覆盖层自己会进冻结图（它是全屏 topmost），而卡片会留在截图里。
fn start_mode(owner: HWND, annotate: bool, pin: bool) {
    let (active, inflight) = SNIP
        .lock()
        .map(|s| (s.active, s.overlay))
        .unwrap_or((false, 0));
    match repress_action(active, annotate) {
        Repress::Open => {}
        Repress::Busy => {
            tracing_note("截图 snip-busy 已有一张在进行中");
            return;
        }
        Repress::AbandonAndOpen => {
            tracing_note("截图 snip-repress 再按一次标注热键：放弃在飞的这一次，重开");
            if inflight != 0 {
                unsafe {
                    let _ = DestroyWindow(HWND(inflight as *mut core::ffi::c_void));
                }
            }
        }
    }
    let (vx, vy) = virtual_origin();
    let (vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    if vw <= 0 || vh <= 0 {
        tracing_note("截图失败：拿不到虚拟屏尺寸");
        // 覆盖层没起来时屏上什么都没有：不发回执的话，这一按看起来就是"热键没反应"。
        crate::note_snip_result(
            owner,
            "截图没开起来：拿不到虚拟屏尺寸（屏幕信息读不出来）".to_string(),
        );
        return;
    }
    // 截图期间悬浮窗藏多久：默认整场都藏满（冻结图里本来就没有它，中途再让它冒出来
    // 只会多一次"真实桌面"的闪）。关掉 `[snip] hide_floating` = 回到旧观感。
    let keep_hidden = focusflow_core::config::instance().get_bool("snip", "hide_floating", true);
    let pill_was = floating::is_visible();
    if pill_was {
        crate::floating::set_visible(false);
        // 让隐藏真的落到合成器上，否则卡片还会带进这一帧。
        std::thread::sleep(std::time::Duration::from_millis(90));
    }
    let base = match grab_rect(vx, vy, vw, vh) {
        Ok(b) => b,
        Err(e) => {
            tracing_note(&format!("截图失败：冻结画面没成：{e}"));
            if pill_was {
                crate::floating::set_visible(true);
            }
            crate::note_snip_result(owner, format!("截图没开起来：冻结画面没成：{e}"));
            return;
        }
    };
    let dim = dim_bgra(&base);
    let hits = collect_candidates();
    // 关掉 `hide_floating` 时按旧观感走：冻结的这一帧已经抓稳，此刻就把卡片放回去。
    // 代价写在设置页那一行里 —— 覆盖层上屏那一瞬会闪一下真实桌面，所以默认不这么干。
    let mut restored_early = false;
    if pill_was && !keep_hidden {
        crate::floating::set_visible(true);
        restored_early = true;
    }
    // 默认那条路**不**把悬浮窗还回去：还了就等于在"冻结好的画面"与"覆盖层上屏"之间让用户
    // 看见一次真实桌面（那颗卡片跟着闪一下，而它根本不在冻结的那张图里）。
    // 它由 `WM_DESTROY` 按 `pill_was` 原样还，创建失败那条路自己也还。
    unsafe {
        let hinst = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
        let cls = HSTRING::from(OVERLAY_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(overlay_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        // 不再是分层窗口：自己把冻结图与蒙版画满全屏，才能"选区里看到的就是最终拿到的那一份"。
        let created = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            &cls,
            &HSTRING::from("FocusFlow 截图"),
            // 先建**不可见**的窗：带着 WS_VISIBLE 建，创建那一下就会收到一次 WM_PAINT，
            // 而那会儿整屏缓冲还没交进状态里 —— 屏上先是一整块深色，下一帧才是冻结的画面
            // （用户看到的"按下去闪一下黑"就是这一帧）。等状态填好再由下面的 ShowWindow 上屏。
            WINDOW_STYLE(WS_POPUP.0 | WS_CLIPCHILDREN.0),
            vx,
            vy,
            vw,
            vh,
            Some(owner),
            None,
            Some(hinst),
            None,
        );
        match created {
            Ok(ov) => {
                // 工具条/手柄/读数按这一块屏的 DPI 放大；冻结图与出图仍是 1:1 物理像素。
                // 覆盖层跨屏时 Windows 按窗口所在的那块屏给 DPI，先接受这个近似。
                let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(ov);
                set_ui_scale(if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 });
                if let Ok(mut s) = SNIP.lock() {
                    s.active = true;
                    s.annotate = annotate;
                    s.pin = pin;
                    s.phase = Phase::Select;
                    s.origin = (vx, vy);
                    s.base_w = vw;
                    s.base_h = vh;
                    s.sel = (0, 0, 0, 0);
                    s.geom_sel = None;
                    s.drag = None;
                    s.cur = (0, 0);
                    s.pen_pts.clear();
                    s.hover = None;
                    s.marks.clear();
                    s.undo_stack.clear();
                    s.redo_stack.clear();
                    s.selected = None;
                    s.undo_pending = false;
                    s.hits = hits;
                    s.overlay = ov.0 as isize;
                    s.owner = owner.0 as isize;
                    s.text_edit = 0;
                    s.saved_retry = None;
                    s.base = base;
                    s.dim = dim;
                    // 已经提前还回去的那一场不必再由退出路径还第二次。
                    s.pill_was = pill_was && !restored_early;
                    let now = Instant::now();
                    s.started_at = Some(now);
                    s.last_input = Some(now);
                    s.ceiling_ms = snip_ceiling_ms(annotate);
                    // 新的一场：表面里还是上一场的画面（或干脆没写过），第一帧必须整屏交；
                    // 上一帧碰过哪里也不能沿用上一场的账。
                    s.frame_dirty = (0, 0, 0, 0);
                    s.presented_all = false;
                }
                // 一开层就把光标下面那块屏的窗口亮出来：旧版是移一下鼠标才亮，
                // 但"按下热键时光标已经指在他要截的东西上"才是最常见的形状。
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    let anchor = (
                        (pt.x - vx).clamp(0, (vw - 1).max(0)),
                        (pt.y - vy).clamp(0, (vh - 1).max(0)),
                    );
                    let hv = SNIP
                        .lock()
                        .map(|s| {
                            hover_at(&s.hits, s.origin, s.base_w, s.base_h, pt.x - vx, pt.y - vy)
                        })
                        .ok()
                        .flatten();
                    if let Ok(mut s) = SNIP.lock() {
                        s.hover = hv;
                        s.cur = anchor;
                    }
                }
                let _ = ShowWindow(ov, SW_SHOW);
                let _ = SetForegroundWindow(ov);
                let _ = SetFocus(Some(ov));
                // 第一枪取两把表里更近的那一段：快速那条 60 秒就到顶，不该等到 180 秒才发现。
                let ceiling = SNIP.lock().map(|s| s.ceiling_ms).unwrap_or(0);
                let first = SNIP_TIMEOUT_MS.min(ceiling as u32);
                let _ = SetTimer(Some(ov), SNIP_TIMEOUT_TIMER, first, None);
                tracing_note(&format!("截图 snip-arm-timeout {SNIP_TIMEOUT_MS}"));
                tracing_note(&format!("截图 snip-arm-ceiling {ceiling} first {first}"));
                tracing_note("截图覆盖层已打开（拖选区域或单击选窗口，右键/Esc 取消）");
            }
            Err(_) => {
                tracing_note("截图覆盖层创建失败");
                if let Ok(mut s) = SNIP.lock() {
                    s.base = Vec::new();
                    s.dim = Vec::new();
                    s.active = false;
                    // 这一场没有活着覆盖层了：这个字段只许在"覆盖层还开着"期间为真，
                    // 否则下一场的退路会读到上一场留下的值。
                    s.pill_was = false;
                }
                // 还不还、还哪一颗，全部以**这一场**的局部变量为准。读 `s.pill_was` 等于
                // 拿上一场的账判这一场：正常退场时它已经清成 false，于是建窗失败之后
                // 悬浮窗永远不回来（设置页那句"显示"还开着，屏上却没有卡片）。
                if pill_was && !restored_early {
                    crate::floating::set_visible(true);
                }
                // 同上：建窗失败只在日志里，而按热键的人看不到日志。
                crate::note_snip_result(
                    owner,
                    "截图没开起来：覆盖层窗口建不出来（原因见 focusflow.log）".to_string(),
                );
            }
        }
    }
}

/// 测试钩子那条路：按固定区域抓屏、写 PNG、进剪贴板（与主流程共用 core 的输出实现）。
pub fn test_capture_to(rect: (i32, i32, i32, i32), out: &std::path::Path) {
    let (x, y, w, h) = rect;
    match grab_rect(x, y, w, h) {
        Ok(buf) => {
            let mut rgba = buf.clone();
            focusflow_core::capture::bgra_to_rgba(&mut rgba);
            match focusflow_core::capture::encode_png(&rgba, w as u32, h as u32) {
                Ok(png) => match std::fs::write(out, &png) {
                    Ok(()) => tracing_note(&format!("截图测试：已写 {}", out.display())),
                    Err(e) => tracing_note(&format!("截图测试写盘失败：{e}")),
                },
                Err(e) => tracing_note(&format!("截图测试编码失败：{e}")),
            }
            match focusflow_core::capture::win::write_image_to_clipboard(
                &buf,
                w as u32,
                h as u32,
                &[],
                None,
            ) {
                Ok(_) => tracing_note("截图测试：已进剪贴板"),
                Err(e) => tracing_note(&format!("截图测试：剪贴板失败 {e}")),
            }
        }
        Err(e) => tracing_note(&format!("截图测试失败：{e}")),
    }
}

#[cfg(test)]
unsafe fn commit_and_close(hwnd: HWND, pin: bool) {
    if let Some(dir) = render_probe::UX_COMMIT_DIR.with(|v| v.borrow().clone()) {
        commit_and_close_into(hwnd, pin, &dir, false);
    } else {
        let dir = focusflow_core::paths::screenshots_dir();
        commit_and_close_into(hwnd, pin, &dir, true);
    }
}

#[cfg(test)]
mod render_probe {
    use super::*;
    use windows::Win32::Graphics::Gdi::{BitBlt, CreateCompatibleBitmap, GetDIBits, SRCCOPY};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
    };

    std::thread_local! {
        // 只替换出图去向，真实鼠标仍走 overlay_proc -> bar_action -> 共享保存边界。
        pub(super) static UX_COMMIT_DIR: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
    }

    struct UxProbe {
        ov: HWND,
        home: POINT,
        foreground: HWND,
        dir: std::path::PathBuf,
    }

    impl Drop for UxProbe {
        fn drop(&mut self) {
            unsafe {
                // 只收本测试进程自己的窗口；红测 panic 也要释放桌面。
                let pins: Vec<_> = crate::PINS.lock().unwrap().iter().map(|p| p.hwnd).collect();
                for pin in pins {
                    let _ = DestroyWindow(HWND(pin as *mut core::ffi::c_void));
                }
                if IsWindow(Some(self.ov)).as_bool() {
                    let _ = DestroyWindow(self.ov);
                }
                UX_COMMIT_DIR.with(|v| *v.borrow_mut() = None);
                let _ = SetCursorPos(self.home.x, self.home.y);
                let _ = SetForegroundWindow(self.foreground);
                pump(100);
            }
        }
    }

    impl UxProbe {
        unsafe fn new(name: &str) -> Self {
            let root = std::path::PathBuf::from(
                std::env::var_os("SNIP_UX_ARTIFACT_DIR").expect("必须指定本轮 .scratch 工件目录"),
            );
            assert!(root.is_absolute() && root.is_dir());
            let dir = root.join(format!("{name}-{}", std::process::id()));
            std::fs::create_dir(&dir).expect("必须使用未占用的测试目录");
            assert!(crate::PINS.lock().unwrap().is_empty(), "本测试进程已有贴图");
            let mut probe = Self {
                ov: HWND::default(),
                home: POINT::default(),
                foreground: GetForegroundWindow(),
                dir,
            };
            GetCursorPos(&mut probe.home).unwrap();
            start(HWND::default(), true);
            probe.ov = HWND(SNIP.lock().unwrap().overlay as *mut core::ffi::c_void);
            assert!(IsWindow(Some(probe.ov)).as_bool());
            pump(300);
            {
                let mut s = SNIP.lock().unwrap();
                assert!(s.base_w > 900 && s.base_h > 600, "屏幕太小");
                s.base = [35, 65, 95, 255].repeat((s.base_w * s.base_h) as usize);
                s.dim = dim_bgra(&s.base);
                s.presented_all = false;
                s.hits.clear();
                s.hover = None;
                s.color = rgb(255, 45, 45);
                s.font = 24;
            }
            // 由真实产品手势触发首帧；不在测试里 Invalidate/UpdateWindow。
            post_mouse(probe.ov, WM_LBUTTONDOWN, 240, 200);
            post_mouse(probe.ov, WM_MOUSEMOVE, 640, 460);
            post_mouse(probe.ov, WM_LBUTTONUP, 640, 460);
            pump(300);
            assert_eq!(SNIP.lock().unwrap().sel, (240, 200, 640, 460));
            assert_eq!(SNIP.lock().unwrap().phase, Phase::Adjust);
            UX_COMMIT_DIR.with(|v| *v.borrow_mut() = Some(probe.dir.join("out")));
            probe
        }

        unsafe fn shot(&self, name: &str) -> Vec<u8> {
            let origin = SNIP.lock().unwrap().origin;
            let pixels = grab_rect(origin.0 + 240, origin.1 + 200, 400, 260).unwrap();
            std::fs::write(
                self.dir.join(format!("{name}.png")),
                png_bytes(&pixels, 400, 260).unwrap(),
            )
            .unwrap();
            pixels
        }

        unsafe fn block(&self) {
            click_bar(self.ov, "block");
            pump(100);
            post_mouse(self.ov, WM_LBUTTONDOWN, 260, 220);
            post_mouse(self.ov, WM_MOUSEMOVE, 360, 320);
            post_mouse(self.ov, WM_LBUTTONUP, 360, 320);
            pump(250);
            assert_eq!(SNIP.lock().map(|s| s.marks.len()).unwrap(), 1);
            assert_eq!(pixel3(&self.shot("drawn"), 400, 60, 60), [45, 45, 255]);
        }

        unsafe fn edit(&self) -> HWND {
            real_bar(self.ov, "text");
            real_click(self.ov, 270, 350);
            let ed = HWND(SNIP.lock().map(|s| s.text_edit).unwrap() as *mut core::ffi::c_void);
            assert!(IsWindow(Some(ed)).as_bool(), "真实点击未打开 EDIT");
            assert_eq!(windows::Win32::UI::Input::KeyboardAndMouse::GetFocus(), ed);
            ed
        }
    }

    unsafe fn real_click(ov: HWND, x: i32, y: i32) {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        assert_eq!(GetForegroundWindow(), ov, "输入前覆盖层必须是前台窗口");
        let origin = SNIP.lock().unwrap().origin;
        SetCursorPos(origin.0 + x, origin.1 + y).unwrap();
        pump(100);
        assert_eq!(
            WindowFromPoint(POINT {
                x: origin.0 + x,
                y: origin.1 + y
            }),
            ov,
            "真实点击必须命中覆盖层而非 EDIT 或别的窗口"
        );
        let inputs = [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP].map(|flags| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        });
        assert_eq!(SendInput(&inputs, std::mem::size_of::<INPUT>() as i32), 2);
        pump(250);
    }

    unsafe fn real_bar(ov: HWND, id: &str) {
        let btns = {
            let s = SNIP.lock().unwrap();
            bar_rects(s.sel, s.base_w, s.base_h).0
        };
        let b = btns.iter().find(|b| b.id == id).unwrap();
        real_click(ov, b.x + b.w / 2, b.y + b.h / 2);
    }

    unsafe fn real_key(vk: u16, ctrl: bool) {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        let key = |vk, flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        let mut inputs = Vec::new();
        if ctrl {
            inputs.push(key(VK_CONTROL.0, KEYBD_EVENT_FLAGS(0)));
        }
        inputs.push(key(vk, KEYBD_EVENT_FLAGS(0)));
        inputs.push(key(vk, KEYEVENTF_KEYUP));
        if ctrl {
            inputs.push(key(VK_CONTROL.0, KEYEVENTF_KEYUP));
        }
        assert_eq!(
            SendInput(&inputs, std::mem::size_of::<INPUT>() as i32),
            inputs.len() as u32
        );
        pump(300);
    }

    unsafe fn type_text(ed: HWND, text: &str) {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        assert_eq!(GetFocus(), ed);
        let inputs: Vec<_> = text
            .encode_utf16()
            .flat_map(|unit| {
                [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP].map(|flags| INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wScan: unit,
                            dwFlags: flags,
                            ..Default::default()
                        },
                    },
                })
            })
            .collect();
        for pair in inputs.chunks(2) {
            assert_eq!(SendInput(pair, std::mem::size_of::<INPUT>() as i32), 2);
            pump(60);
        }
        let deadline = Instant::now() + std::time::Duration::from_secs(3);
        while edit_text(ed) != text && Instant::now() < deadline {
            pump(50);
        }
        assert_eq!(edit_text(ed), text, "夹具必须先证实 EDIT 已收到完整输入");
        assert_eq!(GetFocus(), ed, "点击保存之前不能提前移走焦点");
        assert!(
            SNIP.lock().unwrap().marks.is_empty(),
            "点击前文字不能已落成 mark"
        );
    }

    unsafe fn edit_text(ed: HWND) -> String {
        let mut text = vec![0; GetWindowTextLengthW(ed) as usize + 1];
        let n = GetWindowTextW(ed, &mut text) as usize;
        String::from_utf16(&text[..n]).unwrap()
    }

    fn text_marks() -> Vec<String> {
        SNIP.lock()
            .unwrap()
            .marks
            .iter()
            .filter_map(|m| match &m.shape {
                Shape::Text(_, _, t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    #[ignore = "独占桌面；需 SNIP_UX_ARTIFACT_DIR"]
    fn ux_keyboard_undo_repaints_without_mouse_motion() {
        unsafe {
            let _serial = crate::probe_guard();
            let p = UxProbe::new("undo");
            p.block();
            let mut before = POINT::default();
            GetCursorPos(&mut before).unwrap();
            real_key(0x5A, true);
            assert!(SNIP.lock().unwrap().marks.is_empty(), "Ctrl+Z 未到达产品");
            let after = p.shot("undone");
            let mut cursor = POINT::default();
            GetCursorPos(&mut cursor).unwrap();
            assert_eq!((cursor.x, cursor.y), (before.x, before.y));
            assert_eq!(
                pixel3(&after, 400, 60, 60),
                [35, 65, 95],
                "撤销改了 marks 但屏幕仍是色块"
            );
            real_key(0x59, true);
            assert_eq!(pixel3(&p.shot("redone"), 400, 60, 60), [45, 45, 255]);
            real_key(0x08, false);
            assert_eq!(pixel3(&p.shot("backspace"), 400, 60, 60), [35, 65, 95]);
        }
    }

    #[test]
    #[ignore = "独占桌面；需 SNIP_UX_ARTIFACT_DIR"]
    fn ux_keyboard_redo_repaints_without_mouse_motion() {
        unsafe {
            let _serial = crate::probe_guard();
            let p = UxProbe::new("redo");
            p.block();
            click_bar(p.ov, "undo");
            pump(250);
            assert_eq!(pixel3(&p.shot("undone"), 400, 60, 60), [35, 65, 95]);
            let mut before = POINT::default();
            GetCursorPos(&mut before).unwrap();
            real_key(0x59, true);
            assert_eq!(
                SNIP.lock().map(|s| s.marks.len()).unwrap(),
                1,
                "Ctrl+Y 未到达产品"
            );
            let after = p.shot("redone");
            let mut cursor = POINT::default();
            GetCursorPos(&mut cursor).unwrap();
            assert_eq!((cursor.x, cursor.y), (before.x, before.y));
            assert_eq!(
                pixel3(&after, 400, 60, 60),
                [45, 45, 255],
                "重做改了 marks 但屏幕仍是底图"
            );
        }
    }

    #[test]
    #[ignore = "独占桌面；需 SNIP_UX_ARTIFACT_DIR"]
    fn ux_long_edit_preserves_utf16_boundary_and_tail() {
        unsafe {
            let _serial = crate::probe_guard();
            let p = UxProbe::new("long-edit");
            let ed = p.edit();
            let text = format!(
                "{}\u{20000}{}TAIL-MARKER",
                "甲".repeat(254),
                "乙".repeat(90)
            );
            let units: Vec<_> = text.encode_utf16().collect();
            assert!((0xD800..=0xDBFF).contains(&units[254]));
            assert!((0xDC00..=0xDFFF).contains(&units[255]));
            SetWindowTextW(ed, &HSTRING::from(&text)).unwrap();
            assert_eq!(edit_text(ed), text);
            real_key(0x0D, false);
            let got = text_marks();
            std::fs::write(p.dir.join("expected.txt"), &text).unwrap();
            std::fs::write(p.dir.join("actual.txt"), got.join("\n")).unwrap();
            assert_eq!(
                got,
                vec![text],
                "真实 EDIT 落笔丢失了跨旧边界的代理对或末尾"
            );
            assert!(!IsWindow(Some(ed)).as_bool());
        }
    }

    unsafe fn check_text_output(p: &UxProbe, pin: bool) {
        assert!(!IsWindow(Some(p.ov)).as_bool(), "成功保存后覆盖层应关闭");
        let files: Vec<_> = std::fs::read_dir(p.dir.join("out"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1);
        let (rgba, w, h) =
            focusflow_core::capture::decode_png_rgba(&std::fs::read(&files[0]).unwrap()).unwrap();
        assert_eq!((w, h), (400, 260));
        let red_pixels = (150..180)
            .flat_map(|y| (30..260).map(move |x| (y * 400 + x) * 4))
            .filter(|&i| rgba[i] > 180 && rgba[i + 1] < 100 && rgba[i + 2] < 100)
            .count();
        eprintln!("output={} text_red_pixels={red_pixels}", files[0].display());
        assert!(
            red_pixels > 20,
            "不按 Enter 直接点保存/贴图，文字没进入 PNG"
        );
        if pin {
            let pins = crate::PINS.lock().unwrap();
            assert_eq!(pins.len(), 1);
            let h = HWND(pins[0].hwnd as *mut core::ffi::c_void);
            drop(pins);
            let (screen, w, h) = print_window(h).unwrap();
            std::fs::write(p.dir.join("pin.png"), png_bytes(&screen, w, h).unwrap()).unwrap();
            let red = screen
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[2] > 180 && p[1] < 100 && p[0] < 100)
                .count();
            assert!(red > 20, "贴图窗口里也必须有文字像素");
        }
    }

    #[test]
    #[ignore = "独占桌面；真实输入点击，仅写临时目录，禁用剪贴板"]
    fn ux_live_edit_is_saved_by_real_toolbar_click() {
        unsafe {
            let _serial = crate::probe_guard();
            let p = UxProbe::new("save-text");
            let ed = p.edit();
            type_text(ed, "未提交文字");
            p.shot("editing");
            real_bar(p.ov, "save");
            check_text_output(&p, false);
        }
    }

    #[test]
    #[ignore = "独占桌面；真实输入点击，仅写临时目录，禁用剪贴板"]
    fn ux_live_edit_is_pinned_by_real_toolbar_click() {
        unsafe {
            let _serial = crate::probe_guard();
            let p = UxProbe::new("pin-text");
            let ed = p.edit();
            type_text(ed, "未提交文字");
            p.shot("editing");
            real_bar(p.ov, "pin");
            check_text_output(&p, true);
        }
    }

    #[test]
    #[ignore = "独占桌面；真实输入点击，仅写临时目录，禁用剪贴板"]
    fn ux_failed_save_commits_once_and_retry_keeps_text() {
        unsafe {
            let _serial = crate::probe_guard();
            let p = UxProbe::new("retry-text");
            let blocked = p.dir.join("blocked");
            std::fs::write(&blocked, b"not a directory").unwrap();
            UX_COMMIT_DIR.with(|v| *v.borrow_mut() = Some(blocked));
            let ed = p.edit();
            type_text(ed, "未提交文字");
            p.shot("editing");
            real_bar(p.ov, "save");
            assert!(IsWindow(Some(p.ov)).as_bool());
            assert!(SNIP.lock().unwrap().notice.is_some());
            assert_eq!(
                SNIP.lock().map(|s| s.text_edit).unwrap(),
                0,
                "失败也应同步落字并清 EDIT 身份"
            );
            assert_eq!(text_marks(), vec!["未提交文字"]);
            // 重放被销毁 EDIT 的异步回执：必须无效，不能重复落笔。
            PostMessageW(Some(p.ov), WM_EDIT_DONE, WPARAM(1), LPARAM(ed.0 as isize)).unwrap();
            pump(100);
            assert_eq!(text_marks(), vec!["未提交文字"]);
            assert_eq!(SNIP.lock().map(|s| s.undo_stack.len()).unwrap(), 1);
            real_click(p.ov, 300, 400);
            let next = SNIP.lock().map(|s| s.text_edit).unwrap();
            assert_ne!(next, 0);
            assert_ne!(next, ed.0 as isize, "夹具需要不同 EDIT 身份");
            let next_hwnd = HWND(next as *mut core::ffi::c_void);
            SetWindowTextW(next_hwnd, &HSTRING::from("DISCARD")).unwrap();
            for code in [1, 2] {
                PostMessageW(
                    Some(p.ov),
                    WM_EDIT_DONE,
                    WPARAM(code),
                    LPARAM(ed.0 as isize),
                )
                .unwrap();
            }
            pump(100);
            assert_eq!(
                SNIP.lock().map(|s| s.text_edit).unwrap(),
                next,
                "旧回执误收了新框"
            );
            assert_eq!(edit_text(next_hwnd), "DISCARD");
            assert_eq!(text_marks(), vec!["未提交文字"]);
            real_key(0x1B, false);
            assert_eq!(text_marks(), vec!["未提交文字"]);
            assert_eq!(SNIP.lock().map(|s| s.undo_stack.len()).unwrap(), 1);
            UX_COMMIT_DIR.with(|v| *v.borrow_mut() = Some(p.dir.join("out")));
            real_bar(p.ov, "save");
            check_text_output(&p, false);
        }
    }

    #[test]
    #[ignore = "独占桌面；需 SNIP_UX_ARTIFACT_DIR"]
    fn ux_escape_discards_only_current_text() {
        unsafe {
            let _serial = crate::probe_guard();
            let p = UxProbe::new("escape-text");
            let first = p.edit();
            type_text(first, "保留");
            real_key(0x0D, false);
            assert_eq!(text_marks(), vec!["保留"]);
            real_click(p.ov, 300, 400);
            let ed = HWND(SNIP.lock().map(|s| s.text_edit).unwrap() as *mut core::ffi::c_void);
            SetWindowTextW(ed, &HSTRING::from("DISCARD")).unwrap();
            real_key(0x1B, false);
            assert!(IsWindow(Some(p.ov)).as_bool());
            assert_eq!(SNIP.lock().map(|s| s.text_edit).unwrap(), 0);
            assert_eq!(text_marks(), vec!["保留"]);
        }
    }

    /// 把消息跑掉一段**有界**时间：测试不许因为一条没来的消息挂在那儿。
    unsafe fn pump(ms: u32) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms as u64);
        while std::time::Instant::now() < deadline {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// 投一条合成鼠标消息，同时把**真实光标**也停在同一个点上。
    ///
    /// 覆盖层铺满整块虚拟屏，机器上任何一次真实光标移动（别的程序、隔壁测试收尾时
    /// `SetCursorPos` 归位那一下）都会变成一条真 `WM_MOUSEMOVE` 打进这个线程的队列，
    /// 把刚设好的 hover 或刚起步的拖动增量改掉——探针就这样无规律跳红（实测连跑三次红三次，
    /// 单独跑则全绿）。让真光标始终跟着合成手势走，多出来的那条消息坐标相同，
    /// 对拖动来说是 `s.cur == (x,y)` 的幂等，对悬停来说是同一个候选，就不再改状态。
    unsafe fn post_mouse(hwnd: HWND, msg: u32, x: i32, y: i32) {
        let origin = SNIP.lock().map(|s| s.origin).unwrap_or((0, 0));
        let _ = SetCursorPos(origin.0 + x, origin.1 + y);
        let lp = (((y & 0xFFFF) as isize) << 16) | ((x & 0xFFFF) as isize);
        // wParam 与验收脚本同一约定（`accept-snip.ps1::Post-Mouse` 一直发 1）：
        // MK_LBUTTON。合成的移动没有真实按键状态，而拖动现在只认这一位 ——
        // 发 0 等于让每一次合成拖动在第一帧就被判成"已经松手"。
        let buttons = if msg == WM_MOUSEMOVE {
            WPARAM(1)
        } else {
            WPARAM(0)
        };
        let _ = PostMessageW(Some(hwnd), msg, buttons, LPARAM(lp));
    }

    /// 窗口自己长什么样：从窗口 DC 直接 BitBlt 一块 32bpp 位图读回像素。
    ///
    /// 用 `PrintWindow` 反而拿不到：那条 API 在 windows-rs 0.61 挂在 `Storage::Xps` 下，
    /// 而覆盖层是普通 GDI 窗口（不是分层/合成窗口），窗口 DC 里就是它画上去的那些像素。
    unsafe fn print_window(hwnd: HWND) -> Option<(Vec<u8>, i32, i32)> {
        let mut rc = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rc);
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w <= 0 || h <= 0 {
            return None;
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        let wd = GetDC(Some(hwnd));
        let ok = BitBlt(mem, 0, 0, w, h, Some(wd), 0, 0, SRCCOPY).is_ok();
        ReleaseDC(Some(hwnd), wd);
        let mut info = BITMAPINFO {
            bmiHeader: focusflow_core::capture::win::dib_header(w as u32, h as u32),
            ..Default::default()
        };
        let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
        let lines = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(buf.as_mut_ptr() as *mut _),
            &mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !ok || lines == 0 {
            return None;
        }
        Some((buf, w, h))
    }

    /// 客户区坐标 -> 截图里的偏移（截图含窗口边框；这个窗口是 WS_POPUP 无边框，
    /// 但 DWM 给的位置与客户区原点仍可能差一截 —— 所以偏移由**调用处实测**得到）。
    fn at(shot: &[u8], sw: i32, x: i32, y: i32) -> [u8; 3] {
        let i = ((y as usize) * sw as usize + x as usize) * 4;
        [shot[i], shot[i + 1], shot[i + 2]]
    }

    /// 点工具条上的一颗：落点仍由产品自己算（`bar_rects`），测试不抄第二把尺子。
    unsafe fn click_bar(ov: HWND, id: &str) {
        let (btns, _) = SNIP
            .lock()
            .map(|s| bar_rects(s.sel, s.base_w, s.base_h))
            .ok()
            .unwrap_or_default();
        let b = btns.iter().find(|x| x.id == id).expect("工具条缺按钮");
        post_mouse(ov, WM_MOUSEMOVE, b.x + b.w / 2, b.y + b.h / 2);
        post_mouse(ov, WM_LBUTTONDOWN, b.x + b.w / 2, b.y + b.h / 2);
        post_mouse(ov, WM_LBUTTONUP, b.x + b.w / 2, b.y + b.h / 2);
    }

    /// 逐像素唯一的合成画面（BGRA）。随便往哪个方向错开一格，颜色就对不上。
    fn synth(w: i32, h: i32) -> Vec<u8> {
        let mut v = vec![0u8; (w.max(0) * h.max(0)) as usize * 4];
        for y in 0..h {
            for x in 0..w {
                let i = ((y as usize) * w as usize + x as usize) * 4;
                v[i] = ((x as u32 * 3 + y as u32 * 5) % 251) as u8;
                v[i + 1] = ((x as u32 * 7 + y as u32) % 249) as u8;
                v[i + 2] = ((x as u32 + y as u32 * 11) % 253) as u8;
                v[i + 3] = 255;
            }
        }
        v
    }

    fn pixel3(buf: &[u8], stride: i32, x: i32, y: i32) -> [u8; 3] {
        let i = ((y as usize) * stride as usize + x as usize) * 4;
        [buf[i], buf[i + 1], buf[i + 2]]
    }

    /// 屏幕上**真的**呈现了这一帧吗：再从显示器抓一次整屏回来对，而不是只读窗口自己的表面。
    ///
    /// 为什么要多这一把：双缓冲是把像素交给窗口的合成表面，`alpha` 那一字节要是还留着
    /// 抓屏时的那个 0，从窗口 DC 读回来照样"对"，屏幕上却可能是块黑 ——
    /// 只有再抓一次屏才看得见这件事。所以夹具特意把 alpha 抹成 0（真实抓屏就是如此），
    /// 把"补成不透明"这一步留给产品自己做。
    #[test]
    #[ignore = "会真的在屏幕上盖一层全屏覆盖层"]
    fn the_overlay_presents_those_pixels_on_the_screen() {
        unsafe {
            let _serial = crate::probe_guard();
            let owner = HWND(std::ptr::null_mut());
            start(owner, false);
            pump(400);
            let ov = SNIP
                .lock()
                .map(|s| HWND(s.overlay as *mut core::ffi::c_void))
                .expect("SNIP 取不到");
            assert_ne!(ov.0, std::ptr::null_mut(), "覆盖层没建出来");
            let (bw, bh, origin) = SNIP.lock().map(|s| (s.base_w, s.base_h, s.origin)).unwrap();
            assert!(bw > 700 && bh > 240, "这块屏容不下这条判据：{bw}x{bh}");
            let mut base = synth(bw, bh);
            for px in base.as_chunks_mut::<4>().0 {
                px[3] = 0;
            }
            let dim = dim_bgra(&base);
            if let Ok(mut s) = SNIP.lock() {
                s.base = base.clone();
                s.dim = dim.clone();
                // 夹具把两份缓冲换掉了：产品的契约是"换新缓冲的那一场第一帧必须整屏交"
                // （`start()` 就是这么挂的），这里照同一条契约挂，否则范围外那些格子的表面
                // 里还是上一场抓到的真桌面，判据量的就不是这一帧合成的那一份。
                s.presented_all = false;
                s.phase = Phase::Select;
                s.drag = Some((Drag::New, 200, 160));
                s.sel = (200, 160, 600, 400);
                s.hover = None;
                s.hits.clear();
                s.cur = (10, 10);
                s.marks.clear();
            }
            let _ = InvalidateRect(Some(ov), None, false);
            pump(300);
            let shot = grab_rect(origin.0, origin.1, bw, bh).expect("整屏抓回来没成");
            assert_eq!(shot.len(), base.len(), "抓回来的不是同一块屏");
            let want_in = pixel3(&base, bw, 400, 300);
            assert_ne!(
                want_in,
                [0, 0, 0],
                "夹具这一格本来就是黑的，这条判据没有观察量"
            );
            assert_eq!(
                pixel3(&shot, bw, 400, 300),
                want_in,
                "选区里屏幕上不是原图那一份（一片黑 = 交出去时 alpha 没补上）"
            );
            let want_out = pixel3(&dim, bw, bw - 30, bh - 30);
            assert_eq!(
                pixel3(&shot, bw, bw - 30, bh - 30),
                want_out,
                "选区外屏幕上不是蒙版那一份"
            );
            let _ = DestroyWindow(ov);
            pump(200);
        }
    }

    /// 覆盖层**真的画出来了**吗：选区里的像素要等于手里那份冻结图，选区外要等于压暗的那份，
    /// 八个手柄与选区边框、工具条底色都要在它们该在的位置上。
    ///
    /// 为什么要这条：GUI 验收套件要起第二个进程，而那份进程抢不到单实例互斥体就会直接退 ——
    /// 用户自己的 app 在跑的时候，那是唯一还能看见屏上形状的办法。
    /// 它同时钉住"裁的位置对不对"这一族（旧账：覆盖层带 caption 时整图偏左上 8×1）。
    ///
    /// 会在全屏盖一层 topmost 窗口约一秒，所以默认不跑：
    /// `cargo test -p focusflow-native --bins -- --ignored the_overlay`
    #[test]
    #[ignore = "会真的在屏幕上盖一层全屏覆盖层"]
    fn the_overlay_paints_the_frozen_pixels_inside_and_the_veil_outside() {
        unsafe {
            let _serial = crate::probe_guard();
            // 这条探针会替用户搬光标（见 post_mouse 为什么要对齐真实坐标），收尾搬回去
            let mut home = POINT::default();
            let _ = GetCursorPos(&mut home);
            let (vxo, vyo) = (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
            );
            let _ = SetCursorPos(vxo + 400, vyo + 250);
            pump(80);
            let mut seeded = POINT::default();
            let _ = GetCursorPos(&mut seeded);
            let owner = HWND(std::ptr::null_mut());
            start(owner, true);
            pump(400);
            let ov = SNIP
                .lock()
                .map(|s| HWND(s.overlay as *mut core::ffi::c_void))
                .expect("SNIP 取不到");
            assert_ne!(ov.0, std::ptr::null_mut(), "覆盖层没建出来");
            let (base_w, base_h, origin, anchor) = SNIP
                .lock()
                .map(|s| (s.base_w, s.base_h, s.origin, s.cur))
                .unwrap();
            assert!(
                base_w > 700 && base_h > 240,
                "这块屏容不下这条判据：{base_w}x{base_h}"
            );
            let mut shown = POINT::default();
            let _ = GetCursorPos(&mut shown);
            assert!(
                (anchor.0 - shown.x + origin.0).abs() <= 8
                    && (anchor.1 - shown.y + origin.1).abs() <= 8,
                "开层时坐标读数没指向真实光标（开层后 {shown:?}，落点 {seeded:?}，锚点 {anchor:?}，原点 {origin:?}）"
            );
            // 这条会话是标注版：绝对上限得真挂成 600 秒。`snip-arm-ceiling` 那句报的就是它，
            // 而验收套件超时那一轮正是按这个数字挑的 annotate 模式。
            assert_eq!(
                SNIP.lock().map(|s| s.ceiling_ms).unwrap_or(0),
                600_000,
                "标注会话的上限没按 600 秒挂"
            );
            // 拿真实桌面当对照会被"纯色区域"喂成假绿：那种地方像素本来就处处相同，
            // 裁错 8 格也照样相等（实测把 crop 整体偏移 +8,+1 时这条探针没反应）。
            // 所以先把冻结缓冲换成**逐像素唯一**的合成图案，任何偏移都会改变判据。
            let base = synth(base_w, base_h);
            let dim = dim_bgra(&base);
            if let Ok(mut s) = SNIP.lock() {
                s.base = base.clone();
                s.dim = dim.clone();
                // 换了缓冲就得整屏重交一次（`start()` 对新的一场也是这么挂的）：
                // 范围外那些格子的表面里此刻还是上一场抓到的真桌面。
                s.presented_all = false;
                // 那条提示腿要靠"背景是压暗的一份"才数得出白字：start() 已经按真实光标算出
                // 一个 hover（常常就是整块屏那层窗口），亮区盖住哪里，哪里就不再是压暗值。
                // 悬停那一条下面会自己把候选与 hover 重新设回来。
                s.hits.clear();
                s.hover = None;
            }
            let _ = InvalidateRect(Some(ov), None, false);
            pump(200);

            // 屏上坐标读数：Select 阶段左上角必须有跟随真实光标的屏幕坐标。
            // 数像素而不是数颜色种类——压暗层本来就是一片接近黑的深色。
            let shot_hint = print_window(ov).expect("带提示的那一张没拿到");
            // 对照腿：屏幕右上角同一高度那条带里必须一个白字都没有。
            // 没有这一头，"数到白像素"可能数的根本不是提示——实测 hover 没清干净时
            // 整块屏都走亮区，白像素 226 个照样"通过"，就是这条对照腿把它揭出来的。
            let mut control_px = 0;
            for y in 14..34 {
                for x in (shot_hint.1 - 340)..(shot_hint.1 - 40) {
                    let p = pixel3(&shot_hint.0, shot_hint.1, x, y);
                    if p[0] > 170 && p[1] > 170 && p[2] > 170 {
                        control_px += 1;
                    }
                }
            }
            assert_eq!(control_px, 0, "右上角那条带不该有白字：亮区没被选区夹住");
            let usage_y = COORD_Y + CHIP_MAX_H + 8;
            let mut usage_px = 0;
            for y in usage_y + 2..usage_y + 32 {
                for x in 26..360 {
                    let p = pixel3(&shot_hint.0, shot_hint.1, x, y);
                    if p[0] > 170 && p[1] > 170 && p[2] > 170 {
                        usage_px += 1;
                    }
                }
            }
            assert!(
                usage_px > 20,
                "左上角那行用法提示没画出来（白像素 {usage_px}）"
            );

            // 未定选区时只显示坐标和用法，原先跟随光标的方块位置必须保持压暗原图。
            let (cx, cy) = (500i32, 300i32);
            if let Ok(mut s) = SNIP.lock() {
                s.cur = (cx, cy);
                s.hover = None;
                s.hits.clear();
            }
            let _ = InvalidateRect(Some(ov), None, false);
            pump(200);
            let shot_l = print_window(ov).expect("未定选区的画面没拿到");
            for (x, y) in [(cx, cy), (cx + 18, cy + 18), (cx + 60, cy + 60)] {
                assert_eq!(
                    pixel3(&shot_l.0, shot_l.1, x, y),
                    pixel3(&dim, base_w, x, y),
                    "光标右下不再该有放大镜遮住画面（{x},{y}）"
                );
            }

            // 悬停预览：塞一条"别人进程"的候选进去，鼠标移到它身上就该亮。
            // 走的是产品自己的 `hover_at`（不是直接把亮区写进状态），所以命中/换算/夹边都被判到。
            let origin = SNIP.lock().map(|s| s.origin).unwrap();
            let hot = (300, 250, 700, 450);
            if let Ok(mut s) = SNIP.lock() {
                s.hits = vec![Candidate {
                    visible: true,
                    cloaked: false,
                    class: "Notepad".to_string(),
                    rect: (
                        origin.0 + hot.0,
                        origin.1 + hot.1,
                        origin.0 + hot.2,
                        origin.1 + hot.3,
                    ),
                }];
            }
            post_mouse(ov, WM_MOUSEMOVE, 500, 350);
            pump(200);
            let hov = SNIP.lock().map(|s| s.hover).unwrap();
            assert_eq!(hov, Some(hot), "悬停没命中那条候选");
            let shot0 = print_window(ov).expect("悬停态截图没拿到");
            assert_eq!(
                pixel3(&shot0.0, shot0.1, 500, 350),
                pixel3(&base, base_w, 500, 350),
                "悬停命中的那块没亮"
            );
            assert_eq!(
                pixel3(&shot0.0, shot0.1, 100, 100),
                pixel3(&dim, base_w, 100, 100),
                "悬停时选区外也该是压暗的那一份"
            );

            // 拖一个选区（客户区坐标 = 虚拟屏坐标 - 虚拟屏原点）
            post_mouse(ov, WM_LBUTTONDOWN, 240, 200);
            post_mouse(ov, WM_MOUSEMOVE, 640, 460);
            post_mouse(ov, WM_LBUTTONUP, 640, 460);
            pump(500);

            let (sel, phase) = SNIP.lock().map(|s| (s.sel, s.phase)).unwrap();
            assert_eq!(phase, Phase::Adjust, "松手后没进标注阶段");
            let shot = print_window(ov).expect("PrintWindow 没拿到像素");
            let (sh, sw, sh_h) = shot;
            assert!(sw > 0 && sh_h > 0);
            // 这个窗口是 WS_POPUP 无边框，PrintWindow 拿到的就是客户区本身 ⇒ 不需要偏移换算；
            // 真要出现偏移，下面那条 assert 的报错里会直接指出差多少（旧账是整图偏左上 8×1）。
            let inside = at(&sh, sw, (sel.0 + sel.2) / 2, (sel.1 + sel.3) / 2);
            let want_in = {
                let x = (sel.0 + sel.2) / 2;
                let y = (sel.1 + sel.3) / 2;
                let i = ((y as usize) * base_w as usize + x as usize) * 4;
                [base[i], base[i + 1], base[i + 2]]
            };
            assert_eq!(inside, want_in, "选区里画的不该是原图还是什么？");
            let outside = at(&sh, sw, 12, 12);
            let want_out = {
                let i = (12usize * base_w as usize + 12usize) * 4;
                [dim[i], dim[i + 1], dim[i + 2]]
            };
            assert_eq!(outside, want_out, "选区外画的是压暗后的那一份");
            // 手柄：八个中心都该是实心白
            let mut bright = 0;
            let mut seen = Vec::new();
            let mut whites = 0i32;
            let mut oranges = 0i32;
            for yy in (sel.1 - 30)..(sel.3 + 30) {
                for xx in (sel.0 - 30)..(sel.2 + 30) {
                    if xx < 0 || yy < 0 || xx >= sw || yy >= sh_h {
                        continue;
                    }
                    let p = at(&sh, sw, xx, yy);
                    if p == [255, 255, 255] {
                        whites += 1;
                    }
                    if (p[0] as i32 - 91).abs() <= 6
                        && (p[1] as i32 - 156).abs() <= 6
                        && (p[2] as i32 - 247).abs() <= 6
                    {
                        oranges += 1;
                    }
                }
            }
            for (hx, hy) in handle_points(sel) {
                let p = at(&sh, sw, hx, hy);
                if p.iter().all(|v| *v > 150) {
                    bright += 1;
                }
                seen.push(format!("({hx},{hy})={p:?}"));
            }
            assert_eq!(bright, 8, "八个手柄没全画出来（只看到 {bright} 个）: {seen:?} sel={sel:?} 整幅里白色={whites:?} 橙色={oranges:?}");
            // 四条框都要真画出来：右边与下边最容易整条丢掉（它们落在被裁掉的那一半上）
            let want_edge = [
                ((ACCENT >> 16) & 0xFF) as u8,
                ((ACCENT >> 8) & 0xFF) as u8,
                (ACCENT & 0xFF) as u8,
            ];
            for (x, y, label) in [
                (sel.0, sel.1 + 20, "左"),
                (sel.2 - 1, sel.1 + 20, "右"),
                (sel.0 + 20, sel.1, "上"),
                (sel.0 + 20, sel.3 - 1, "下"),
            ] {
                let p = at(&sh, sw, x, y);
                let near = (p[0] as i32 - want_edge[0] as i32).abs() <= 8
                    && (p[1] as i32 - want_edge[1] as i32).abs() <= 8
                    && (p[2] as i32 - want_edge[2] as i32).abs() <= 8;
                assert!(near, "选区的{label}边没画出来：{p:?} 应为 {want_edge:?}");
            }
            // 工具条：整条底色在它该在的地方（选区下方放不下就翻上方）
            let (btns, bar) = bar_rects(sel, base_w, SNIP.lock().map(|s| s.base_h).unwrap_or(0));
            let p = at(&sh, sw, bar.0 + 1, bar.1 + 1);
            let want = [
                ((BAR_BG >> 16) & 0xFF) as u8,
                ((BAR_BG >> 8) & 0xFF) as u8,
                (BAR_BG & 0xFF) as u8,
            ];
            assert_eq!(p, want, "工具条没画在 ({},{})", bar.0, bar.1);
            // 按钮本身有内容：中心不许还是条底色
            let b = &btns[0];
            let q = at(&sh, sw, b.x + b.w / 2, b.y + b.h / 2);
            assert_ne!(q, want, "按钮区还是工具条底色：一颗都没画");
            // 实时预览这一路（draw_live）也要看得见：按工具条上的"色块"，在选区里拖一笔，
            // 屏上那一块就必须是色块的颜色 —— 与落盘后的像素判据互补（一个证屏上，一个证文件）。
            let (btns2, _) = bar_rects(sel, base_w, SNIP.lock().map(|s| s.base_h).unwrap_or(0));
            let block = btns2
                .iter()
                .find(|b| b.id == "block")
                .expect("工具条没有色块按钮");
            post_mouse(
                ov,
                WM_MOUSEMOVE,
                block.x + block.w / 2,
                block.y + block.h / 2,
            );
            post_mouse(
                ov,
                WM_LBUTTONDOWN,
                block.x + block.w / 2,
                block.y + block.h / 2,
            );
            post_mouse(
                ov,
                WM_LBUTTONUP,
                block.x + block.w / 2,
                block.y + block.h / 2,
            );
            pump(200);
            post_mouse(ov, WM_LBUTTONDOWN, sel.0 + 20, sel.1 + 20);
            post_mouse(ov, WM_MOUSEMOVE, sel.0 + 120, sel.1 + 120);
            post_mouse(ov, WM_LBUTTONUP, sel.0 + 120, sel.1 + 120);
            pump(300);
            let shot2 = print_window(ov).expect("第二张截图没拿到");
            let (sh2, sw2, _) = shot2;
            let red = [
                ((PALETTE[0].0 >> 16) & 0xFF) as u8,
                ((PALETTE[0].0 >> 8) & 0xFF) as u8,
                (PALETTE[0].0 & 0xFF) as u8,
            ];
            for (x, y) in [(sel.0 + 60, sel.1 + 60), (sel.0 + 100, sel.1 + 100)] {
                let p = at(&sh2, sw2, x, y);
                assert_eq!(p, red, "拖出来的色块没实时显示在 ({x},{y})");
            }
            // 一笔都没落的地方仍然是原图：预览不许糊满整块选区
            let keep = at(&sh2, sw2, sel.0 + 300, sel.1 + 200);
            let i = (((sel.1 + 200) as usize) * base_w as usize + (sel.0 + 300) as usize) * 4;
            assert_eq!(
                keep,
                [base[i], base[i + 1], base[i + 2]],
                "色块外的像素被改了"
            );

            // 所见即所得的另一半：把这一刻的选区+标注合成、编码、落盘（写进**临时目录**，
            // 不碰真实 data/screenshots，也不碰用户剪贴板），再把 PNG 解回来对像素。
            // 这条盯的是"文件里那张 == 屏上那一批像素"：色块那块必须红，块外必须还是原图。
            let (baked, outw, outh) = baked_selection()
                .expect("烘焙查询不该报错")
                .expect("没有可出的图");
            assert_eq!(
                (outw, outh),
                (sel.2 - sel.0, sel.3 - sel.1),
                "出图尺寸不等于选区"
            );
            let png = png_bytes(&baked, outw, outh).expect("编码失败");
            let tmp = std::env::temp_dir().join(format!("ff_snip_probe_{}_1", std::process::id()));
            let _ = std::fs::remove_dir_all(&tmp);
            let path = write_png_named(&tmp, &png, outw, outh).expect("写盘失败");
            let nm = path.file_name().unwrap().to_string_lossy().to_string();
            assert!(
                nm.starts_with("snip_") && nm.contains(&format!("{outw}x{outh}")),
                "文件名要带宽高：{nm}"
            );
            let (rgba, dw, dh) = focusflow_core::capture::decode_png_rgba(&png).unwrap();
            assert_eq!((dw as i32, dh as i32), (outw, outh));
            let px = |x: i32, y: i32| {
                let i = ((y as usize) * dw as usize + x as usize) * 4;
                [rgba[i], rgba[i + 1], rgba[i + 2]]
            };
            assert_eq!(px(60, 60), [255, 45, 45], "色块那块没进文件");
            assert_eq!(px(100, 100), [255, 45, 45], "色块那块没进文件");
            // 块外（局部 300,200）必须等于冻结缓冲里同一屏幕坐标那一个像素：
            // 对不上就是"裁的位置不对"或"标注画到别处去了"。
            let gx = (sel.0 + 300) as usize;
            let gy = (sel.1 + 200) as usize;
            let i = (gy * base_w as usize + gx) * 4;
            assert_eq!(
                px(300, 200),
                [base[i + 2], base[i + 1], base[i]],
                "块外的像素被改了，或裁的坐标算错了一格"
            );
            let _ = std::fs::remove_dir_all(&tmp);

            // 选框后的手柄、标注、落盘与贴图由各自独立用例覆盖；这里只验证放大镜删除没有破坏预览和出图。

            let _ = SetCursorPos(home.x, home.y);
        }
    }

    /// 一帧多少毫秒：「截图时像 PPT」那把尺子，只做读数不改判据。
    ///
    /// 每帧前把整窗标脏 —— `paint` 画的是 `BeginPaint` 交下来的裁剪区，不标脏就等于
    /// 量在空区域上（改前改后都会假快）。分两个场景：拖框中的那一帧、拖完后带工具条的那一帧；
    /// 再单列一项「快照把整屏两份缓冲抄一遍」占多少。
    /// 默认不跑（真会盖一层全屏）：
    /// `cargo test -p focusflow-native --bins --release -- --ignored paint_cost --nocapture`
    #[test]
    #[ignore = "会真的在屏幕上盖一层全屏覆盖层"]
    fn paint_cost_per_frame_is_printed() {
        unsafe {
            let _serial = crate::probe_guard();
            let mut home = POINT::default();
            let _ = GetCursorPos(&mut home);
            let owner = HWND(std::ptr::null_mut());
            start(owner, true);
            pump(400);
            let ov = SNIP
                .lock()
                .map(|s| HWND(s.overlay as *mut core::ffi::c_void))
                .expect("SNIP 取不到");
            assert_ne!(ov.0, std::ptr::null_mut(), "覆盖层没建出来");
            let (bw, bh) = SNIP.lock().map(|s| (s.base_w, s.base_h)).unwrap();
            let base = synth(bw, bh);
            let dim = dim_bgra(&base);
            let n = 20i32;
            let frame = |adjust: bool, republish: bool, tag: &str| {
                if let Ok(mut s) = SNIP.lock() {
                    s.base = base.clone();
                    s.dim = dim.clone();
                    s.phase = if adjust { Phase::Adjust } else { Phase::Select };
                    s.drag = if adjust {
                        None
                    } else {
                        Some((Drag::New, 200, 160))
                    };
                    s.sel = (200, 160, 200 + 640, 160 + 360);
                    s.hover = None;
                    s.hits.clear();
                    s.cur = (500, 300);
                    s.marks.clear();
                    // 拖角/方向键每帧选区都变，工具条几何就每帧重新亮一次（那是二十行日志）
                    if republish {
                        s.geom_sel = None;
                    }
                }
                let _ = InvalidateRect(Some(ov), None, false);
                paint(ov);
                let t0 = std::time::Instant::now();
                for _ in 0..n {
                    if republish {
                        if let Ok(mut s) = SNIP.lock() {
                            s.geom_sel = None;
                        }
                    }
                    let _ = InvalidateRect(Some(ov), None, false);
                    paint(ov);
                }
                println!(
                    "PAINT_MS {tag} = {:.2} (screen {bw}x{bh})",
                    t0.elapsed().as_micros() as f64 / 1000.0 / n as f64
                );
            };
            frame(false, false, "select-drag");
            frame(true, false, "adjust-bar");
            frame(true, true, "adjust-bar-republish");
            if let Ok(mut s) = SNIP.lock() {
                s.base = base.clone();
                s.dim = dim.clone();
            }
            let t1 = std::time::Instant::now();
            for _ in 0..n {
                if let Ok(s) = SNIP.lock() {
                    let keep = (s.base.clone(), s.dim.clone());
                    std::hint::black_box(&keep);
                }
            }
            println!(
                "SNAPSHOT_CLONE_MS = {:.2}",
                t1.elapsed().as_micros() as f64 / 1000.0 / n as f64
            );
            // 端到端：把 40 次"移动 + 重画"投进真消息循环，跑到队列空且没有待画区域。
            // 这一把量的是拖框时人真正等到的那个数（画一帧之外还有派发与合成）。
            if let Ok(mut s) = SNIP.lock() {
                s.phase = Phase::Select;
                s.drag = Some((Drag::New, 300, 200));
                s.sel = (300, 200, 301, 201);
                s.hits.clear();
                s.hover = None;
            }
            let t2 = std::time::Instant::now();
            for i in 0..40i32 {
                let (x, y) = (300 + i * 4, 200 + i * 2);
                let lp = (((y & 0xFFFF) as isize) << 16) | ((x & 0xFFFF) as isize);
                let _ = PostMessageW(Some(ov), WM_MOUSEMOVE, WPARAM(0), LPARAM(lp));
            }
            // 跑到"连着三次抽不出消息"才算完：`PeekMessageW` 只在更新区非空时才交出
            // WM_PAINT，所以队列空 = 最后一次移动真的画完了（`GetUpdateRect` 在本 crate
            // 开的那组 windows feature 里没有，不为一把尺子去加 feature）。
            let mut spins = 0u32;
            let mut empty = 0u32;
            let mut paints = 0u32;
            loop {
                spins += 1;
                let mut got = false;
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    got = true;
                    if msg.message == WM_PAINT && msg.hwnd == ov {
                        paints += 1;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                empty = if got { 0 } else { empty + 1 };
                if empty >= 3 || spins > 3000 {
                    break;
                }
            }
            let ms = t2.elapsed().as_micros() as f64 / 1000.0;
            println!(
                "DRAG_40_MOVES_MS = {ms:.1} 每次移动 {:.2} ms 覆盖层实际重画 {paints} 次",
                ms / 40.0
            );
            // 拆开一帧：合成（整屏 memcpy + 选区那几行）与交出（整屏 BitBlt）各占多少，
            // 剩下的才是工具条/放大镜/读数这些 GDI 零碎。下一刀该砍谁，看这两个数。
            let sel_leg = (200i32, 160i32, 200 + 640, 160 + 360);
            let (mem, bits) = SNIP
                .lock()
                .map(|s| (HDC(s.back.mem as *mut core::ffi::c_void), s.back.bits))
                .unwrap_or((HDC(std::ptr::null_mut()), 0usize));
            assert_ne!(bits, 0, "双缓冲没建出来，这两把表量不到东西");
            let len = (bw as usize) * (bh as usize) * 4;
            let t3 = std::time::Instant::now();
            for _ in 0..n {
                compose_into_region(
                    std::slice::from_raw_parts_mut(bits as *mut u8, len),
                    &base,
                    &dim,
                    Some(sel_leg),
                    (0, 0, bw, bh),
                    bw,
                    bh,
                );
            }
            println!(
                "COMPOSE_FULL_MS = {:.2} 整屏 {} MB",
                t3.elapsed().as_micros() as f64 / 1000.0 / n as f64,
                len / (1024 * 1024)
            );
            let region_leg = pad_rect(sel_leg, 12);
            let t5 = std::time::Instant::now();
            for _ in 0..n {
                compose_into_region(
                    std::slice::from_raw_parts_mut(bits as *mut u8, len),
                    &base,
                    &dim,
                    Some(sel_leg),
                    region_leg,
                    bw,
                    bh,
                );
            }
            println!(
                "COMPOSE_REGION_MS = {:.2} 只碰选区那一块 {}x{}",
                t5.elapsed().as_micros() as f64 / 1000.0 / n as f64,
                region_leg.2 - region_leg.0,
                region_leg.3 - region_leg.1
            );
            let wd = GetDC(Some(ov));
            let t4 = std::time::Instant::now();
            for _ in 0..n {
                let _ = BitBlt(wd, 0, 0, bw, bh, Some(mem), 0, 0, SRCCOPY);
            }
            println!(
                "PRESENT_FULL_MS = {:.2} 整屏交给窗口",
                t4.elapsed().as_micros() as f64 / 1000.0 / n as f64
            );
            let t6 = std::time::Instant::now();
            for _ in 0..n {
                let _ = BitBlt(
                    wd,
                    region_leg.0,
                    region_leg.1,
                    region_leg.2 - region_leg.0,
                    region_leg.3 - region_leg.1,
                    Some(mem),
                    region_leg.0,
                    region_leg.1,
                    SRCCOPY,
                );
            }
            println!(
                "PRESENT_REGION_MS = {:.2} 只交那一块",
                t6.elapsed().as_micros() as f64 / 1000.0 / n as f64
            );
            ReleaseDC(Some(ov), wd);
            // 剩下的零碎：两条读数、一条工具条，以及一把"什么都不画"的空帧。
            let leg = |ms: std::time::Duration| ms.as_micros() as f64 / 1000.0 / n as f64;
            let t = std::time::Instant::now();
            for _ in 0..n {
                draw_chip(mem, 300, 300, "屏幕 1920,1080", rgb(120, 255, 224));
            }
            println!("CHIP_MS = {:.2} 一次读数", leg(t.elapsed()));
            let mut geom: Option<(i32, i32, i32, i32)> = Some(sel_leg);
            let t = std::time::Instant::now();
            for _ in 0..n {
                draw_bar(
                    mem,
                    sel_leg,
                    bw,
                    bh,
                    (0, PALETTE[0].0, WIDTHS[0].0, FONTS[1].0),
                    &mut geom,
                );
            }
            println!("BAR_MS = {:.2} 一条工具条", leg(t.elapsed()));
            let mut ps2 = PAINTSTRUCT::default();
            let t = std::time::Instant::now();
            for _ in 0..n {
                let _ = InvalidateRect(Some(ov), None, false);
                let hdc2 = BeginPaint(ov, &mut ps2);
                let _ = EndPaint(ov, &ps2);
                std::hint::black_box(hdc2);
            }
            println!(
                "EMPTY_FRAME_MS = {:.2} 空帧（只走 invalidate/begin/end）",
                leg(t.elapsed())
            );
            let _ = DestroyWindow(ov);
            pump(200);
            let _ = SetCursorPos(home.x, home.y);
        }
    }

    /// 选区搬走之后，屏幕上**不许**留着它原来那一份亮区。
    ///
    /// 这一条是"帧与帧之间怎么接力"的验收：每帧只搬动过的那一块，于是"上一帧碰过哪里"
    /// 算少一像素，症状就是把上一帧的选区留在原地发亮（比慢更难发现，因为它是残影不是卡顿）。
    #[test]
    #[ignore = "会真的在屏幕上盖一层全屏覆盖层"]
    fn the_overlay_leaves_no_trace_where_the_selection_was() {
        unsafe {
            let _serial = crate::probe_guard();
            let owner = HWND(std::ptr::null_mut());
            start(owner, false);
            pump(400);
            let ov = SNIP
                .lock()
                .map(|s| HWND(s.overlay as *mut core::ffi::c_void))
                .expect("SNIP 取不到");
            assert_ne!(ov.0, std::ptr::null_mut(), "覆盖层没建出来");
            let (bw, bh, origin) = SNIP.lock().map(|s| (s.base_w, s.base_h, s.origin)).unwrap();
            assert!(bw > 900 && bh > 800, "这块屏容不下这条判据：{bw}x{bh}");
            let mut base = synth(bw, bh);
            for px in base.as_chunks_mut::<4>().0 {
                px[3] = 0;
            }
            let dim = dim_bgra(&base);
            let old_sel = (60, 60, 360, 260);
            let new_sel = (bw - 360, bh - 360, bw - 60, bh - 60);
            let set_sel = |r: (i32, i32, i32, i32)| {
                if let Ok(mut s) = SNIP.lock() {
                    s.base = base.clone();
                    s.dim = dim.clone();
                    s.phase = Phase::Select;
                    s.drag = Some((Drag::New, r.0, r.1));
                    s.sel = r;
                    s.hover = None;
                    s.hits.clear();
                    s.cur = (400, 400);
                    s.marks.clear();
                }
                let _ = InvalidateRect(Some(ov), None, false);
                pump(300);
            };
            set_sel(old_sel);
            set_sel(new_sel);
            let shot = grab_rect(origin.0, origin.1, bw, bh).expect("整屏抓回来没成");
            // 老选区的内侧：这一格在两次选区之外
            for (x, y) in [(100, 150), (200, 200), (300, 100)] {
                assert_eq!(
                    pixel3(&shot, bw, x, y),
                    pixel3(&dim, bw, x, y),
                    "老选区 ({x},{y}) 还留着上一帧的亮区：接力范围算小了"
                );
            }
            // 新选区的内侧仍是原图，且不是黑的
            let want = pixel3(&base, bw, new_sel.0 + 80, new_sel.1 + 80);
            assert_ne!(
                want,
                [0, 0, 0],
                "夹具这一格本来就是黑的，这条判据没有观察量"
            );
            assert_eq!(
                pixel3(&shot, bw, new_sel.0 + 80, new_sel.1 + 80),
                want,
                "新选区内侧不是原图那一份"
            );
            let _ = DestroyWindow(ov);
            pump(200);
        }
    }

    /// 拖框的每一拍，屏幕上是不是**一直**有亮区：数"只有蒙版的一帧"。
    ///
    /// 「一直在闪烁」是能数的东西：旧写法每帧把整屏推两遍（先蒙版、后亮区），
    /// 合成器在两遍之间取走的那一屏就只有蒙版。这一把按 8 毫秒一拍（= 125Hz 鼠标）
    /// 拖 60 拍，每拍等它真画完再从显示器抓回**选区中心那一格**：
    /// 抓到蒙版那一份 = 一帧闪；同时数画的次数，画的比拍少就是丢帧（"像 PPT"那一半）。
    /// 采样点取在上一拍与这一拍两块亮区的交叠里，这样"抓到的是上一帧"不会算成闪。
    ///
    /// A/B 现量（同一把尺子、这台机器、这块屏）：改前那份字节 60 拍里 **10 帧**只交出了
    /// 蒙版（画 60 次，一拍没丢），改后 **0 帧**。"一直在闪烁"于是是一件能数出来的事；
    /// 丢帧不是它的原因——两边都是 60/60。
    ///
    /// 试过但**没有区分力**的比法，别再照它写判据：同一条拖框里改抓"固定一点的 RGB 是这一拍
    /// 的还是上一拍的"（滞后几帧），在改前与改后都是 48 拍满格 —— 抓屏看到的永远是
    /// 刚画完那一帧，它既看不见"两遍推送之间被取走的暗帧"，也看不见应用侧变慢。
    /// 判闪烁只有"该亮的那一格此刻亮不亮"这一条比法量得到。
    ///
    /// 默认不跑（真会盖一层全屏并连续抓屏）：
    /// `cargo test -p focusflow-native --bins --release -- --ignored paced_drag --nocapture`
    #[test]
    #[ignore = "会真的在屏幕上盖一层全屏覆盖层并连续抓屏"]
    fn paced_drag_never_presents_a_veil_only_frame() {
        unsafe {
            let _serial = crate::probe_guard();
            let mut home = POINT::default();
            let _ = GetCursorPos(&mut home);
            let owner = HWND(std::ptr::null_mut());
            start(owner, false);
            pump(400);
            let ov = SNIP
                .lock()
                .map(|s| HWND(s.overlay as *mut core::ffi::c_void))
                .expect("SNIP 取不到");
            assert_ne!(ov.0, std::ptr::null_mut(), "覆盖层没建出来");
            let (bw, bh, origin) = SNIP.lock().map(|s| (s.base_w, s.base_h, s.origin)).unwrap();
            assert!(bw > 900 && bh > 700, "这块屏容不下这条判据：{bw}x{bh}");
            let mut base = synth(bw, bh);
            for px in base.as_chunks_mut::<4>().0 {
                px[3] = 0;
            }
            let dim = dim_bgra(&base);
            if let Ok(mut s) = SNIP.lock() {
                s.base = base.clone();
                s.dim = dim.clone();
                // 换了缓冲就得整屏重交一次（`start()` 对新的一场也是这么挂的）
                s.presented_all = false;
                s.phase = Phase::Select;
                s.hover = None;
                s.hits.clear();
                s.marks.clear();
            }
            let moves = 60u32;
            let mut paints = 0u32;
            let mut veil = 0u32;
            let mut other = 0u32;
            let mut moved_max = 0usize;
            let mut miss = 0u32;
            for i in 0..(moves as i32) {
                let (x, y) = (200 + i * 8, 120 + i * 6);
                if x + 300 > bw || y + 200 > bh {
                    miss += 1;
                    continue;
                }
                if let Ok(mut s) = SNIP.lock() {
                    s.drag = Some((Drag::New, x, y));
                    s.sel = (x, y, x + 300, y + 200);
                    s.cur = (x, y);
                }
                let _ = InvalidateRect(Some(ov), None, false);
                loop {
                    let mut msg = MSG::default();
                    let mut got = false;
                    for _ in 0..200 {
                        if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                            got = true;
                            if msg.message == WM_PAINT && msg.hwnd == ov {
                                paints += 1;
                            }
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        } else {
                            break;
                        }
                    }
                    if !got {
                        break;
                    }
                }
                // 这一帧实际搬了多少字节（paint 里记下的）：判的是真实绘制路径，
                // 不只是纯函数——区域一旦退化回整屏，这里就叫。
                // 第一帧按设计就是整屏（新的一场表面里还没东西），不参与这个最大值。
                if i > 1 {
                    let mv = SNIP.lock().map(|s| s.last_moved).unwrap_or(0);
                    if mv > moved_max {
                        moved_max = mv;
                    }
                }
                // 选区中心那一格：它同时在上一拍与这一拍的亮区里
                let (sx, sy) = (x + 150, y + 100);
                let shot = grab_rect(origin.0 + sx, origin.1 + sy, 1, 1).expect("抓一格没成");
                let got = [shot[0], shot[1], shot[2]];
                if got == pixel3(&dim, bw, sx, sy) {
                    veil += 1;
                } else if got != pixel3(&base, bw, sx, sy) {
                    other += 1;
                }
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
            println!(
                "PACED_DRAG 拍数={} 画={} 只有蒙版的一帧={veil} 既非蒙版也非原图={other} 容不下={miss}",
                moves - miss,
                paints
            );
            let screen = (bw as usize) * (bh as usize) * 4;
            println!(
                "DRAG_BYTES 拖框中某一帧最多搬 {} KB / 一整屏 {} KB",
                moved_max / 1024,
                screen / 1024
            );
            assert!(
                moved_max < screen,
                "拖框途中有一帧搬的字节不少于一整屏（{} KB）：区域退化回全屏搬运",
                screen / 1024
            );
            assert_eq!(
                veil, 0,
                "拖框途中屏幕被交出去 {veil} 次「只有蒙版、没有亮区」的一帧 = 用户看到的闪"
            );
            assert!(
                paints >= moves - miss,
                "每拍都该有一次重画：画了 {paints} 次 / {} 拍（画的少就是丢帧）",
                moves - miss
            );
            let _ = DestroyWindow(ov);
            pump(200);
            let _ = SetCursorPos(home.x, home.y);
        }
    }

    /// 松手到出图那一段要在 UI 线程上挂多久：整块屏那么大的一张，合成 → 编码 → 落盘。
    /// 这段时间里覆盖层还压着屏幕，所以它就是"松手之后卡的那一下"。
    /// 只做读数：`cargo test -p focusflow-native --bins --release -- --ignored commit_path --nocapture`
    #[test]
    #[ignore = "要真的往临时目录写一张整屏大的 PNG"]
    fn the_commit_path_holds_the_overlay_for_this_long() {
        {
            let _serial = crate::probe_guard();
            let (bw, bh) = (1920i32, 1080i32);
            let base = synth(bw, bh);
            let dim = dim_bgra(&base);
            let dir = std::env::temp_dir().join(format!("ff-commit-{:x}", std::process::id()));
            if let Ok(mut s) = SNIP.lock() {
                s.base = base;
                s.dim = dim;
                s.active = true;
                s.base_w = bw;
                s.base_h = bh;
                s.origin = (0, 0);
                s.sel = (0, 0, bw, bh);
                s.marks.clear();
            }
            let t0 = Instant::now();
            let (buf, w, h) = baked_selection()
                .expect("烘焙查询不该报错")
                .expect("整屏选区该能出图");
            let bake = t0.elapsed();
            let t1 = Instant::now();
            let png = png_bytes(&buf, w, h).expect("编码没成");
            let enc = t1.elapsed();
            let t2 = Instant::now();
            let path = write_png_named(&dir, &png, w, h).expect("落盘没成");
            let write = t2.elapsed();
            assert!(path.is_file(), "文件没真的落下：{}", path.display());
            println!(
                "COMMIT_MS 合成={:.1} 编码={:.1} 落盘={:.1} 合计={:.1}（PNG {} KB，{}x{}）",
                bake.as_micros() as f64 / 1000.0,
                enc.as_micros() as f64 / 1000.0,
                write.as_micros() as f64 / 1000.0,
                (bake + enc + write).as_micros() as f64 / 1000.0,
                png.len() / 1024,
                w,
                h
            );
            let _ = std::fs::remove_dir_all(&dir);
            // 这条读数腿改了静态状态，退回去别把"有一场在飞"留给下一条探针
            if let Ok(mut s) = SNIP.lock() {
                s.active = false;
                s.sel = (0, 0, 0, 0);
                s.base = Vec::new();
                s.dim = Vec::new();
                s.base_w = 0;
                s.base_h = 0;
            }
        }
    }

    /// 按下热键到那一帧真的上屏要等多久（"按下去到画面出来"那一段）。
    ///
    /// 分两段报：`start()` 本身（藏卡片、抓屏、压暗、窗口清单、建窗）与**第一帧画完并交出**
    /// —— 覆盖层是在第一把 `BitBlt` 之后才把屏幕换掉的，所以第二段才是人等到的那个数。
    /// 再把 `start()` 里那三件重活单独量出来，看该往哪儿动。
    /// 只做读数：`cargo test -p focusflow-native --bins --release -- --ignored the_overlay_takes --nocapture`
    #[test]
    #[ignore = "会真的在屏幕上盖一层全屏覆盖层"]
    fn the_overlay_takes_this_long_to_appear() {
        unsafe {
            let _serial = crate::probe_guard();
            let (vx, vy) = (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
            );
            let (vw, vh) = (
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            );
            let t = Instant::now();
            let grabbed = grab_rect(vx, vy, vw, vh).expect("抓屏没成");
            let grab = t.elapsed();
            let t = Instant::now();
            let veiled = dim_bgra(&grabbed);
            assert_eq!(veiled.len(), grabbed.len(), "压暗那份少了一截");
            let dim = t.elapsed();
            let t = Instant::now();
            let hits = collect_candidates();
            let listed = t.elapsed();
            let owner = HWND(std::ptr::null_mut());
            let t0 = Instant::now();
            start(owner, false);
            let armed = t0.elapsed();
            let mut paints = 0u32;
            let mut spins = 0u32;
            while paints < 1 && spins < 3000 {
                spins += 1;
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_PAINT {
                        paints += 1;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            println!(
                "OPEN_MS 抓屏={:.1} 压暗={:.1} 窗口清单={:.1}（{} 条） start()={:.1} 到第一帧交出={:.1}（画 {paints} 次，{}x{}）",
                grab.as_micros() as f64 / 1000.0,
                dim.as_micros() as f64 / 1000.0,
                listed.as_micros() as f64 / 1000.0,
                hits.len(),
                armed.as_micros() as f64 / 1000.0,
                t0.elapsed().as_micros() as f64 / 1000.0,
                vw,
                vh
            );
            assert_eq!(paints, 1, "覆盖层建出来了却一次都没重画");
            // 第一帧交出之后抓一格，只当读数：旧写法带 WS_VISIBLE 建窗，创建那一下先画的
            // 是"还没冻住时那块兜底的深色"（0x141414）。**这条抓不到那一次闪** ——
            // 等这一刻去抓，正确的第二帧早就画上去了；能把回归钉住的是
            // `overlay_is_created_hidden_and_populated_first` 那条接线守卫。
            // 也不比"该等于蒙版那一份"：从预抓屏到这一刻之间桌面上那一格本来就可以自己变。
            let dim_at = pixel3(&veiled, vw, 40, 40);
            let got = grab_rect(vx + 40, vy + 40, 1, 1).expect("抓一格没成");
            println!(
                "OPEN_FIRST_FRAME 抓到的 RGB=[{}, {}, {}] 预抓屏压暗后 RGB={:?}",
                got[0], got[1], got[2], dim_at
            );
            let ov = SNIP
                .lock()
                .map(|s| HWND(s.overlay as *mut core::ffi::c_void))
                .unwrap_or(HWND(std::ptr::null_mut()));
            if !ov.0.is_null() {
                let _ = DestroyWindow(ov);
            }
            pump(200);
        }
    }
    /// 抓屏换成了"DIB 段落位"这条走法，旧的 `BitBlt + GetDIBits` 在这里当**对照实现**：
    /// 两份结果必须逐字节相同，才允许换。
    ///
    /// 比的对象不是"整块桌面"（那玩意儿会在两次抓取之间自己变，判据就成了看运气），
    /// 而是**自己建的一扇纯色窗**：内容静止由我自己保证，两次抓取比的才是两条代码路径本身。
    /// 另有一条"不能两份都是全黑"的对照腿，免得读到一个空缓冲还当通过。
    /// 最后把整屏两把的时间打出来给人看这一刀值不值 —— 时间不做判据（噪声 ±1.5 ms）。
    #[test]
    #[ignore = "要真的建一扇 topmost 窗并抓屏三遍"]
    fn grab_path_matches_the_old_getdibits_route() {
        unsafe {
            use windows::Win32::Graphics::Gdi::{CreateCompatibleBitmap, GetDIBits};
            let _serial = crate::probe_guard();
            unsafe extern "system" fn oracle_proc(
                h: HWND,
                msg: u32,
                wp: WPARAM,
                lp: LPARAM,
            ) -> windows::Win32::Foundation::LRESULT {
                if msg == WM_PAINT {
                    let mut ps = PAINTSTRUCT::default();
                    let dc = BeginPaint(h, &mut ps);
                    let brush = CreateSolidBrush(COLORREF(0x0000_FF00));
                    let old = SelectObject(dc, brush.into());
                    let _ = Rectangle(dc, 0, 0, 200, 120);
                    SelectObject(dc, old);
                    let _ = DeleteObject(brush.into());
                    let _ = EndPaint(h, &ps);
                    LRESULT(0)
                } else {
                    DefWindowProcW(h, msg, wp, lp)
                }
            }
            let name = w!("FocusFlowGrabOracle");
            let hinst = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(oracle_proc),
                hInstance: hinst,
                lpszClassName: PCWSTR(name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
            let (vx, vy) = virtual_origin();
            let h = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                name,
                name,
                WINDOW_STYLE(WS_POPUP.0 | WS_VISIBLE.0),
                vx + 300,
                vy + 200,
                200,
                120,
                None,
                None,
                Some(hinst),
                None,
            )
            .expect("对照用的纯色窗建不出来");
            pump(300);

            // 旧写法（对照实现）：BitBlt 到兼容位图，再 GetDIBits 搬第二遍
            let old_way = |x: i32, y: i32, w: i32, hh: i32| -> Vec<u8> {
                let screen = GetDC(None);
                let mem = CreateCompatibleDC(Some(screen));
                let bmp = CreateCompatibleBitmap(screen, w, hh);
                let old = SelectObject(mem, bmp.into());
                let _ = BitBlt(mem, 0, 0, w, hh, Some(screen), x, y, SRCCOPY);
                let mut info = BITMAPINFO {
                    bmiHeader: focusflow_core::capture::win::dib_header(w as u32, hh as u32),
                    ..Default::default()
                };
                let mut buf = vec![0u8; (w as usize) * (hh as usize) * 4];
                GetDIBits(
                    mem,
                    bmp,
                    0,
                    hh as u32,
                    Some(buf.as_mut_ptr() as *mut _),
                    &mut info,
                    DIB_RGB_COLORS,
                );
                SelectObject(mem, old);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(mem);
                ReleaseDC(None, screen);
                buf
            };
            let a = old_way(vx + 300, vy + 200, 200, 120);
            let b = grab_rect(vx + 300, vy + 200, 200, 120).expect("新走法抓屏没成");
            let i = a.iter().zip(b.iter()).position(|(p, q)| p != q);
            // 对照腿：两条路都得真读到那扇绿窗，否则"两份一样"可以是两份全黑
            assert_ne!(
                pixel3(&a, 200, 100, 60),
                [0, 0, 0],
                "旧写法那一份中心是黑的：根本没读到屏幕内容"
            );
            assert_eq!(
                pixel3(&b, 200, 100, 60),
                pixel3(&a, 200, 100, 60),
                "新写法读到的中心与旧写法不一样"
            );
            match i {
                Some(k) => panic!(
                    "两份抓屏从第 {} 字节起不一样：旧 {:02x} 新 {:02x}",
                    k, a[k], b[k]
                ),
                None => assert_eq!(a, b),
            }
            let _ = DestroyWindow(h);
            // 整屏那一把的时间：只报数，不当判据
            let (vw, vh) = (
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            );
            let t = Instant::now();
            let _ = old_way(vx, vy, vw, vh);
            let t_old = t.elapsed();
            let t = Instant::now();
            let _ = grab_rect(vx, vy, vw, vh).expect("整屏抓屏没成");
            let t_new = t.elapsed();
            println!(
                "GRAB_PATH 逐字节相同（对照 200x120 纯色窗）；整屏 {}x{}：旧={:.1} ms 新={:.1} ms",
                vw,
                vh,
                t_old.as_micros() as f64 / 1000.0,
                t_new.as_micros() as f64 / 1000.0
            );
        }
    }
    /// 同一把尺子伸到**标注阶段**：那一阶段每帧要把已有的十几笔全部重画一遍，
    /// 是最可能"画到一半被取走"的场合 —— 闪烁的判据之前只量过拖框那一段，不够。
    ///
    /// 40 拍里画笔的落点在选择区内走，每拍画完之后抓一格（选区内、避开所有笔画与工具条）：
    /// 读到压暗那一份就是一帧"只有蒙版"。顺带把每帧实际搬运的字节峰值报出来。
    #[test]
    #[ignore = "会真的在屏幕上盖一层全屏覆盖层并连续抓屏"]
    fn annotating_many_marks_never_presents_a_veil_only_frame() {
        unsafe {
            let _serial = crate::probe_guard();
            let owner = HWND(std::ptr::null_mut());
            start(owner, true);
            pump(400);
            let ov = SNIP
                .lock()
                .map(|s| HWND(s.overlay as *mut core::ffi::c_void))
                .expect("SNIP 取不到");
            assert_ne!(ov.0, std::ptr::null_mut(), "覆盖层没建出来");
            let (bw, bh, origin) = SNIP.lock().map(|s| (s.base_w, s.base_h, s.origin)).unwrap();
            assert!(bw > 900 && bh > 800, "这块屏容不下这条判据：{bw}x{bh}");
            let mut base = synth(bw, bh);
            for px in base.as_chunks_mut::<4>().0 {
                px[3] = 0;
            }
            let dim = dim_bgra(&base);
            let sel = (100, 100, 800, 600);
            // 十二笔都挤在选区左上，采样点留在右下那一角，免得把"被笔画盖住"当成异常
            let marks: Vec<Mark> = (0..12)
                .map(|i| {
                    let y = 20 + i * 24;
                    Mark {
                        shape: Shape::Rect(10, y, 230, 14),
                        style: Style {
                            rgb: rgb(255, 40, 40),
                            w: 4,
                            font: 30,
                        },
                    }
                })
                .collect();
            let (px, py) = (740i32, 560i32);
            if let Ok(mut s) = SNIP.lock() {
                s.base = base.clone();
                s.dim = dim.clone();
                s.presented_all = false;
                s.phase = Phase::Adjust;
                s.sel = sel;
                s.drag = None;
                s.hover = None;
                s.hits.clear();
                s.marks = marks;
                s.cur = (px, py);
                s.tool = 2;
            }
            let mut veil = 0u32;
            let mut other = 0u32;
            let mut paints = 0u32;
            let mut moved_max = 0usize;
            for i in 0..40i32 {
                let (cx, cy) = (620 + i * 3, 420 + i * 2);
                if let Ok(mut s) = SNIP.lock() {
                    s.drag = Some((Drag::Mark, 600, 400));
                    s.cur = (cx, cy);
                    let p = (cx - sel.0, cy - sel.1);
                    if s.pen_pts.last() != Some(&p) {
                        s.pen_pts.push(p);
                    }
                }
                let _ = InvalidateRect(Some(ov), None, false);
                let mut spins = 0u32;
                let mut empty = 0u32;
                while empty < 3 && spins < 2000 {
                    spins += 1;
                    let mut got_msg = false;
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        got_msg = true;
                        if msg.message == WM_PAINT && msg.hwnd == ov {
                            paints += 1;
                        }
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    empty = if got_msg { 0 } else { empty + 1 };
                }
                if i > 1 {
                    let mv = SNIP.lock().map(|s| s.last_moved).unwrap_or(0);
                    if mv > moved_max {
                        moved_max = mv;
                    }
                }
                let shot = grab_rect(origin.0 + px, origin.1 + py, 1, 1).expect("抓一格没成");
                let got = [shot[0], shot[1], shot[2]];
                if got == pixel3(&dim, bw, px, py) {
                    veil += 1;
                } else if got != pixel3(&base, bw, px, py) {
                    other += 1;
                }
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
            println!(
                "ANNOT_DRAG 拍数=40 画={paints} 只有蒙版的一帧={veil} 既非蒙版也非原图={other} 每帧字节峰值={} KB",
                moved_max / 1024
            );
            assert_eq!(
                veil, 0,
                "标注阶段屏幕上被交出 {veil} 次「只有蒙版」的一帧：十几笔重画时被取走"
            );
            assert_eq!(
                other, 0,
                "有 {other} 拍那一格既不是原图也不是蒙版：采样点被画到的东西挡住了，判据要挪位置"
            );
            let _ = DestroyWindow(ov);
            pump(200);
        }
    }
    /// **这块屏之外的尺寸下，一帧到底多少钱**：改前 vs 改后，用同一批零件现量，
    /// 不再拿 1080p 的读数按比例外推。
    ///
    /// 旧写法每帧付三样：整屏两份缓冲各抄一遍（clone）、压暗的整屏推一次、亮区再把整屏
    /// 推一次（两次全屏 `SetDIBitsToDevice`）。新写法付两样：区域合成 + 区域交出。
    /// 推送落在一块同尺寸的内存 DC 上量（真实目标是窗口 DC，两者同为 DWM 侧重定向表面，
    /// 量级可信但不会一分不差）；clone 与合成就在同样的字节量上跑。
    /// 只做读数：`cargo test -p focusflow-native --bins --release -- --ignored frame_cost_at_sizes --nocapture`
    #[test]
    #[ignore = "要一次分配 4K 尺寸的三份 31 MB 缓冲"]
    fn frame_cost_at_sizes_other_than_this_screen() {
        for (w, h) in [(3840i32, 2160i32), (5120i32, 1440i32)] {
            unsafe {
                let need = (w as usize) * (h as usize) * 4;
                let base = vec![7u8; need];
                let dim = vec![3u8; need];
                let sel = (200, 160, 200 + 640, 160 + 360);
                let region = pad_rect(sel, 12);
                let n = 10i32;
                // 改前零件一：整屏两份缓冲各抄一遍
                let t = Instant::now();
                for _ in 0..n {
                    let a = base.clone();
                    let b = dim.clone();
                    std::hint::black_box((&a, &b));
                }
                let clone = t.elapsed().as_micros() as f64 / 1000.0 / n as f64;
                // 改前零件二/三 + 改后：同一块同尺寸内存 DC 上的推送与区域交出
                let screen = GetDC(None);
                let mem = CreateCompatibleDC(Some(screen));
                let info = BITMAPINFO {
                    bmiHeader: focusflow_core::capture::win::dib_header(w as u32, h as u32),
                    ..Default::default()
                };
                let mut pv: *mut core::ffi::c_void = std::ptr::null_mut();
                let dib = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut pv, None, 0)
                    .expect("建对照用的 DIB 段没成");
                let old = SelectObject(mem, dib.into());
                let mut dst = vec![0u8; need];
                let t = Instant::now();
                for _ in 0..n {
                    blit_bgra(mem, &dim, w, h, 0, 0);
                    blit_bgra(mem, &base, w, h, 0, 0);
                }
                let push2 = t.elapsed().as_micros() as f64 / 1000.0 / n as f64;
                let t = Instant::now();
                for _ in 0..n {
                    let _ = compose_into_region(&mut dst, &base, &dim, Some(sel), region, w, h);
                    let _ = BitBlt(
                        mem,
                        region.0,
                        region.1,
                        region.2 - region.0,
                        region.3 - region.1,
                        Some(mem),
                        region.0,
                        region.1,
                        SRCCOPY,
                    );
                }
                let now = t.elapsed().as_micros() as f64 / 1000.0 / n as f64;
                SelectObject(mem, old);
                let _ = DeleteObject(dib.into());
                let _ = DeleteDC(mem);
                ReleaseDC(None, screen);
                println!(
                "FRAME_COST {w}x{h}（一屏 {} MB）：改前={} ms（抄屏 {:.2} + 两次整屏推 {:.2}），改后={:.2} ms",
                need / (1024 * 1024),
                clone + push2,
                clone,
                push2,
                now
            );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 截图这块的生产码：`snip.rs` 本体 + `snip/` 下的子模块（几何 / 绘制）。
    ///
    /// 每份文件在自己的 `#[cfg(test)]` 之前切一刀再拼 —— 扫描口径与拆分成单文件时完全一致。
    /// 新拆一个文件时这里必须跟着加，否则扫源码的用例看的是半份生产码。
    fn prod_src() -> String {
        let mut out = String::new();
        for f in [
            include_str!("snip.rs"),
            include_str!("snip/geometry.rs"),
            include_str!("snip/draw.rs"),
            include_str!("snip/commit.rs"),
            include_str!("snip/candidates.rs"),
            include_str!("snip/overlay.rs"),
        ] {
            let s = f.replace("\r\n", "\n");
            let cut = s.find("#[cfg(test)]").unwrap_or(s.len());
            out.push_str(&s[..cut]);
            out.push('\n');
        }
        out
    }

    /// 重新框选拖动时旧标注不能按新框原点错位重画；待定态与其它拖动态仍要显示。
    /// 状态里的 marks 不能清（捕获丢失要退回旧选区与旧标注），只隐藏绘制。
    #[test]
    fn reselecting_a_region_hides_old_marks_only_while_dragging_the_new_box() {
        assert!(marks_visible(None), "没在拖新框时必须照常显示标注");
        assert!(
            marks_visible(Some((Drag::NewPending, 10, 10))),
            "选区外刚按下、还没过门槛时旧选区与旧标注原样显示"
        );
        assert!(
            !marks_visible(Some((Drag::New, 10, 10))),
            "已经开始拖新框，旧标注按新框原点画会错位，必须隐藏"
        );
        assert!(
            marks_visible(Some((Drag::Handle(0), 10, 10)))
                && marks_visible(Some((Drag::Pick(0), 10, 10)))
                && marks_visible(Some((Drag::Endpoint(0, 0), 10, 10)))
                && marks_visible(Some((Drag::Mark, 10, 10))),
            "改选区手柄、搬/改/画一笔都还在旧选区坐标里，旧标注必须继续显示"
        );
        let flat: String = prod_src().chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            flat.contains("letmarks:&[Mark]=ifmarks_visible(drag){&snip.marks}else{&[]};"),
            "paint 必须真的用 marks_visible 决定画不画旧标注，不能只在几何函数里正确"
        );
    }

    fn cand(visible: bool, rect: (i32, i32, i32, i32)) -> Candidate {
        cand_class(visible, rect, "Notepad")
    }

    fn cand_class(visible: bool, rect: (i32, i32, i32, i32), class: &str) -> Candidate {
        Candidate {
            visible,
            cloaked: false,
            rect,
            class: class.to_string(),
        }
    }

    fn cand_cloaked(rect: (i32, i32, i32, i32)) -> Candidate {
        Candidate {
            visible: true,
            cloaked: true,
            rect,
            class: "Notepad".to_string(),
        }
    }

    /// 范围版合成：`clip` 之外的像素一个都不许动（那是上一帧已经交出去、这一帧没改的部分）。
    #[test]
    fn compose_into_region_touches_only_the_requested_band() {
        let (w, h) = (4i32, 4i32);
        let base = tiny_screen(w, h);
        let dim = dim_bgra(&base);
        // 目的地先填成"上一帧"的样子：整幅都是原图那一份
        let mut dst = base.clone();
        compose_into_region(&mut dst, &base, &dim, None, (0, 1, 4, 3), w, h);
        for y in 0..h {
            for x in 0..w {
                let i = ((y as usize) * (w as usize) + x as usize) * 4;
                if !(1..3).contains(&y) {
                    assert_eq!(&dst[i..i + 3], &base[i..i + 3], "范围外 ({x},{y}) 被动了");
                } else {
                    assert_eq!(&dst[i..i + 3], &dim[i..i + 3], "范围内 ({x},{y}) 没铺蒙版");
                }
            }
        }
        // clip 与亮区不相交时，亮区一格都不抄（这一帧那块根本没变）
        let mut dst2 = dim.clone();
        dst2[..4].copy_from_slice(&[9u8, 9, 9, 9]);
        compose_into_region(
            &mut dst2,
            &base,
            &dim,
            Some((0, 0, 1, 1)),
            (2, 2, 4, 4),
            w,
            h,
        );
        assert_eq!(&dst2[..4], &[9u8, 9, 9, 9], "亮区在范围外也抄了");
    }

    /// 并集不能被那个 `(0,0,0,0)` 吃掉，否则"上一帧碰过哪里"永远算不出来。
    #[test]
    fn union_rect_hands_the_result_to_the_non_empty_side() {
        assert_eq!(union_rect((0, 0, 0, 0), (5, 6, 7, 8)), (5, 6, 7, 8));
        assert_eq!(union_rect((5, 6, 7, 8), (0, 0, 0, 0)), (5, 6, 7, 8));
        assert_eq!(union_rect((0, 0, 4, 4), (2, 2, 9, 9)), (0, 0, 9, 9));
        // 夹到屏内：负到屏幕外等于范围算不到那几格
        assert_eq!(clamp_rect((-6, -2, 3, 9), 4, 4), (0, 0, 3, 4));
    }

    /// 帧接力的范围必须盖得住绘制真正会碰的每一块：少一块就是屏幕上的一格残影。
    #[test]
    fn frame_content_covers_everything_the_overlay_draws_on_top_of_the_veil() {
        let mut s = default_state();
        s.base_w = 1920;
        s.base_h = 1080;
        s.phase = Phase::Adjust;
        s.sel = (300, 300, 900, 700);
        s.cur = (1000, 900);
        let r = frame_content(&s);
        assert!(
            (r.0..r.2).contains(&300) && (r.1..r.3).contains(&300) && r.2 >= 900 && r.3 >= 700,
            "选区本体没被盖住：{r:?}"
        );
        // 尺寸读数那一行贴在选区上沿外面
        assert!(r.1 <= 300 - 24, "尺寸读数那一行不在范围内：{r:?}");
        let (_, bar) = bar_rects(s.sel, s.base_w, s.base_h);
        assert!(
            r.0 <= bar.0 && r.1 <= bar.1 && r.2 >= bar.0 + bar.2 && r.3 >= bar.1 + bar.3,
            "工具条不在范围内：{r:?} vs {bar:?}"
        );
        s.phase = Phase::Select;
        s.drag = None;
        let r2 = frame_content(&s);
        assert!(
            r2.1 <= COORD_Y && r2.3 >= COORD_Y + 2 * CHIP_MAX_H + 8,
            "坐标与用法两行不在范围内：{r2:?}"
        );
        // 出图没成那句：贴顶与画在里侧两种落点都要盖住
        s.notice = Some("满了".to_string());
        let r3 = frame_content(&s);
        assert!(
            r3.1 <= s.sel.1 - 48 && r3.3 >= s.sel.1 + 26,
            "那句原因没被盖住：{r3:?}"
        );
    }

    /// 帧接力给读数留的范围，必须盖得住 `chip_origin` 把盒子挤回屏内之后的**真正落点**。
    ///
    /// 扫锚点 × 盒高，而不是只挑一格：这一族的症状是"光标/选区挪开之后屏幕上留着上一帧
    /// 那句读数"，而它只在锚点越过 `可见高 - 盒高` 那一格之后才出现，点验容易漏。
    #[test]
    fn chip_band_covers_every_place_chip_origin_can_land_a_chip() {
        let (w, h) = (1920i32, 1080i32);
        for ch in [10i32, CHIP_FONT_H + CHIP_PAD_V, CHIP_MAX_H] {
            for y in (-30..h + 60).step_by(7) {
                let (_, ty) = chip_origin(0, y, 20, ch, (w, h));
                let r = chip_band(y, w, h);
                assert!(
                    r.1 <= ty && r.3 >= ty + ch,
                    "锚点 {y}、盒高 {ch} 的落点 {ty}..{} 没被盖住：{r:?}",
                    ty + ch
                );
            }
        }
        // 对照组：锚点在屏幕中间时不许无理由把屏幕底边也圈进来（那等于每帧多搬一条全宽横带）
        assert!(
            chip_band(12, w, h).3 < h - 100,
            "范围无理由吃掉底边：{}",
            chip_band(12, w, h).3
        );
    }

    /// 开层那一下不闪黑，靠的是两条**顺序**：先建不可见的窗、先把整屏缓冲填进状态、
    /// 再上屏；以及冻结之后不**无条件**把悬浮窗还回去（默认口径 = 整场都藏，还了就等于
    /// 让用户看见一次真实桌面）。设置页那一行 `[snip] hide_floating` 关掉时才按旧观感提前还，
    /// 这条用例钉的就是"提前还只许走那个开关"。
    ///
    /// 为什么只能钉源码顺序：症状是一帧的瞬变，等测试去抓屏时正确的第二帧早画上去了，
    /// "抓第一帧"那条读数对回归是瞎的 ⇒ 断言必须比的是调用的先后与形态。
    #[test]
    fn overlay_is_created_hidden_and_populated_first() {
        let src = prod_src();
        let cut = src.len();
        let flat: String = src[..cut].chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(
            flat.matches("WS_POPUP.0|WS_VISIBLE.0").count(),
            0,
            "覆盖层又带着 WS_VISIBLE 建了：创建那一下先画的是没冻住时的兜底深色"
        );
        assert_eq!(
            flat.matches("WINDOW_STYLE(WS_POPUP.0|WS_CLIPCHILDREN.0)")
                .count(),
            1,
            "覆盖层的建窗样式不再是『不可见的弹出窗』"
        );
        let filled = flat
            .find("s.base=base;")
            .expect("start() 里那份整屏缓冲的赋值不见了");
        let shown = flat
            .find("ShowWindow(ov,SW_SHOW)")
            .expect("覆盖层不再显式上屏了");
        assert!(
            filled < shown,
            "上屏排在了填整屏缓冲前面：第一帧会画成那块兜底深色"
        );
        let listed = flat
            .find("lethits=collect_candidates();")
            .expect("冻结之后的窗口清单那一步不见了");
        let created = flat
            .find("RegisterClassExW(&wc)")
            .expect("覆盖层的类注册不见了");
        // 冻结之后、建窗之前只许有**按设置**的那一次还原：`[snip] hide_floating` 关掉时
        // 才还（那是用户点名要的旧观感）；无条件还就是上一轮修掉的那一次闪。
        assert_eq!(
            flat[listed..created]
                .matches("floating::set_visible(true)")
                .count(),
            1,
            "冻结之后、建窗之前还原悬浮窗的分支数量变了"
        );
        assert!(
            flat[listed..created].contains(
                "ifpill_was&&!keep_hidden{crate::floating::set_visible(true);restored_early=true;}"
            ),
            "冻结之后那次还原必须挂在 `hide_floating` 开关上，不许无条件还回去"
        );
        assert!(
            flat.contains("get_bool(\"snip\",\"hide_floating\",true)"),
            "`hide_floating` 没在开层这一路读出来（或默认值漂了）"
        );
    }

    #[test]
    fn the_overlay_no_longer_draws_a_cursor_following_magnifier() {
        let src = prod_src();
        let cut = src.len();
        assert!(
            !src[..cut].contains("loupe")
                && !src[..cut].contains("LOUPE")
                && !src[..cut].contains("像素放大镜"),
            "放大镜的绘制或配置接线又回到了生产代码"
        );
    }

    /// 建窗失败那条退路要按**这一场**的局部变量还悬浮窗，不许读静态状态里的 `pill_was`。
    ///
    /// 症状：按下截图热键、覆盖层没建起来，那颗卡片就再也不出现——要等下一次开关或重启。
    /// 当时写的是 `if s.pill_was { … }`，而 `s.pill_was` 是上一场留下的值（正常退场时
    /// 已经清成 false），于是"这一场把卡片藏过"在退路上被念成"这一场没藏过"。
    /// 旁边那句注释（"创建失败那条路自己也还"）说的是想要的行为，不是当时的代码。
    ///
    /// 为什么钉源码而不是造一条验收腿：`CreateWindowExW` 从外面没有稳定的失败打法
    /// （拿它当控制点要的是"建不出来"，而机器上它建得出来）⇒ 只能钉调用形态。
    #[test]
    fn a_failed_overlay_gives_the_floating_card_back() {
        let src = prod_src();
        let cut = src.len();
        let flat: String = src[..cut].chars().filter(|c| !c.is_whitespace()).collect();
        let arm = flat
            .find("Err(_)=>{tracing_note(\"截图覆盖层创建失败\")")
            .expect("建窗失败那条退路不见了");
        let body: String = flat[arm..].chars().take(400).collect();
        assert!(
            body.contains("ifpill_was&&!restored_early{crate::floating::set_visible(true);"),
            "建窗失败之后还原悬浮窗不再按这一场的局部变量了"
        );
        assert!(
            !body.contains("if s.pill_was{") && !body.contains("ifs.pill_was{"),
            "退路又拿静态状态里上一场留下的 s.pill_was 决定要不要还卡片"
        );
        // 覆盖层活着时的那条退路读 s.pill_was 是对的（这一场自己写进去的），别一起改掉。
        assert!(
            flat.contains("s.pill_was=false;let_=floating::set_visible(true);"),
            "覆盖层退场那一条还原不见了：建窗失败这条修完，别把对的那条也搬走"
        );
    }

    /// 特征判据：**隐藏态预画在本机落不到窗口表面上**，所以别用「先画满、再出现」这套做法。
    ///
    /// 为什么会留这条：我一度以为覆盖层与贴图窗出现时"黑一下"可以先消掉 —— 隐藏时先
    /// `InvalidateRect` 再 `UpdateWindow` 画满、之后才 `ShowWindow`。实测建一扇 40x30 的
    /// 隐藏窗，WM_PAINT 里涂满纯红，预画之后从窗口 DC 读回中心那一格，读回来的**不是**那抹红
    ///（本机是黑的），说明这次绘制没落在人将会看见的那块表面上，预画是空转，那两处调用已退回。
    ///
    /// 真正管用的是顺序：状态填齐了再 ShowWindow，让第一帧就是完整的那一份。
    /// 这一条由 `overlay_is_created_hidden_and_populated_first` 钉住。
    ///
    /// 哪天 Windows 改了行为、这一格真读回红了，这条会红，那时"预画"才值得重新考虑。
    #[test]
    fn painting_a_hidden_window_does_not_fill_the_surface_seen_when_shown() {
        unsafe {
            use windows::Win32::Graphics::Gdi::{
                CreateCompatibleBitmap, CreateCompatibleDC, GetDIBits, SelectObject as SelObj,
                UpdateWindow,
            };
            unsafe extern "system" fn proc(
                h: HWND,
                msg: u32,
                wp: WPARAM,
                lp: LPARAM,
            ) -> windows::Win32::Foundation::LRESULT {
                if msg == WM_PAINT {
                    let mut ps = PAINTSTRUCT::default();
                    let dc = BeginPaint(h, &mut ps);
                    let brush = CreateSolidBrush(COLORREF(0x0000_00FF));
                    let old = SelectObject(dc, brush.into());
                    let _ = Rectangle(dc, 0, 0, 40, 30);
                    SelectObject(dc, old);
                    let _ = DeleteObject(brush.into());
                    let _ = EndPaint(h, &ps);
                    LRESULT(0)
                } else {
                    DefWindowProcW(h, msg, wp, lp)
                }
            }
            let name = w!("FocusFlowHiddenPaintTest");
            let hinst = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: hinst,
                lpszClassName: PCWSTR(name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
            let h = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                name,
                name,
                WINDOW_STYLE(WS_POPUP.0),
                0,
                0,
                40,
                30,
                None,
                None,
                Some(hinst),
                None,
            )
            .expect("隐藏测试窗建不出来");
            let _ = InvalidateRect(Some(h), None, false);
            let _ = UpdateWindow(h);
            let dc = GetDC(Some(h));
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let bmp = CreateCompatibleBitmap(screen, 1, 1);
            let old = SelObj(mem, bmp.into());
            // 先从那扇隐藏窗的 DC 把中心那一格搬进内存位图，再读回来
            let copied = BitBlt(mem, 0, 0, 1, 1, Some(dc), 20, 15, SRCCOPY).is_ok();
            let mut info = BITMAPINFO {
                bmiHeader: focusflow_core::capture::win::dib_header(1, 1),
                ..Default::default()
            };
            let mut buf = [0u8; 4];
            let lines = GetDIBits(
                mem,
                bmp,
                0,
                1,
                Some(buf.as_mut_ptr() as *mut _),
                &mut info,
                DIB_RGB_COLORS,
            );
            let _ = SelObj(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            ReleaseDC(Some(h), dc);
            ReleaseDC(None, screen);
            let _ = DestroyWindow(h);
            assert!(copied, "从那扇隐藏窗的 DC 搬一格都没成");
            assert_eq!(lines, 1, "读回表面没成");
            assert_ne!(
                (buf[0], buf[1], buf[2]),
                (255, 0, 0),
                "隐藏态预画竟然落上了表面（读回来正是那抹红）⇒ 「先画满再出现」值得重新采用，\
                 请把覆盖层与贴图窗那两处预画加回来"
            );
        }
    }

    /// 一帧搬多少字节：**判字节数，不判毫秒**（这台机器上计时有 ±1.5 ms 的噪声）。
    ///
    /// 为什么盯多屏那种尺寸：5120x1440 一屏就是 28 MB，"每帧把整屏推两遍"在那个尺寸上
    /// 才是真的会把拖框拖成幻灯片；区域版必须只搬亮区与读数那一圈。区域哪天退化回整屏，
    /// 这条就叫，不需要靠肉眼去看流畅不流畅。
    #[test]
    fn a_frame_moves_the_region_bytes_not_the_whole_screen() {
        let (w, h) = (5120i32, 1440i32);
        let need = (w as usize) * (h as usize) * 4;
        let base = vec![7u8; need];
        let dim = vec![3u8; need];
        let mut dst = vec![0u8; need];
        let sel = (200, 160, 200 + 640, 160 + 360);
        let moved = compose_into_region(&mut dst, &base, &dim, Some(sel), pad_rect(sel, 12), w, h);
        assert!(
            moved * 8 <= need,
            "一屏 {} MB，这一帧却搬了 {} KB ⇒ 区域退化回整屏",
            need / (1024 * 1024),
            moved / 1024
        );
        // 对照腿：新的一场第一帧（整屏那一把）就该搬整屏 + 亮区，这条闩不能是恒真
        let full = compose_into_region(&mut dst, &base, &dim, Some(sel), (0, 0, w, h), w, h);
        assert_eq!(
            full,
            need + (sel.2 - sel.0) as usize * (sel.3 - sel.1) as usize * 4,
            "整屏那一把搬的字节不对"
        );
    }

    /// 范围越出屏外（多屏时选区贴着虚拟屏边角、读数被夹回屏内）：夹进屏内，
    /// 范围外的一个字节都不许动 —— 那里放的是上一帧已经交出去的画面。
    #[test]
    fn an_off_screen_clip_is_clamped_and_writes_nothing_outside() {
        let (w, h) = (8i32, 8i32);
        let base = tiny_screen(w, h);
        let dim = dim_bgra(&base);
        let before = base.clone();
        let mut dst = base.clone();
        let moved = compose_into_region(&mut dst, &base, &dim, None, (-6, -6, 2, 3), w, h);
        assert!(moved > 0, "夹完就没动了：这一条没有观察量");
        for y in 0..h {
            for x in 0..w {
                let i = ((y as usize) * (w as usize) + x as usize) * 4;
                if x < 2 && y < 3 {
                    assert_eq!(
                        &dst[i..i + 3],
                        &dim[i..i + 3],
                        "夹完的范围内 ({x},{y}) 没铺上"
                    );
                } else {
                    assert_eq!(&dst[i..i + 3], &before[i..i + 3], "范围外 ({x},{y}) 被写了");
                }
            }
        }
    }

    /// 多屏/4K 尺寸下一帧搬字节要多久（只做读数，别当判据）：整屏那一把 vs 区域那一把。
    /// `cargo test -p focusflow-native --bins --release -- --ignored compose_bench --nocapture`
    #[test]
    #[ignore = "一次要分配三份 28 MB 缓冲"]
    fn compose_bench_at_multi_monitor_sizes() {
        for (w, h) in [(1920i32, 1080i32), (3840i32, 2160i32), (5120i32, 1440i32)] {
            let need = (w as usize) * (h as usize) * 4;
            let base = vec![7u8; need];
            let dim = vec![3u8; need];
            let mut dst = vec![0u8; need];
            let sel = (200, 160, 200 + 640, 160 + 360);
            let region = pad_rect(sel, 12);
            let _ = compose_into_region(&mut dst, &base, &dim, Some(sel), region, w, h);
            let t = Instant::now();
            for _ in 0..20 {
                let _ = compose_into_region(&mut dst, &base, &dim, Some(sel), region, w, h);
            }
            let reg = t.elapsed().as_micros() as f64 / 1000.0 / 20.0;
            let t = Instant::now();
            for _ in 0..20 {
                let _ = compose_into_region(&mut dst, &base, &dim, Some(sel), (0, 0, w, h), w, h);
            }
            let all = t.elapsed().as_micros() as f64 / 1000.0 / 20.0;
            println!(
                "COMPOSE_BENCH {w}x{h} 一屏 {} MB 整屏={:.2} ms 区域={:.2} ms",
                need / (1024 * 1024),
                all,
                reg
            );
        }
    }

    const SCREEN: (i32, i32, i32, i32) = (0, 0, 1920, 1080);

    /// 一块通道值都在 5..255 的小屏：任何一格压暗后都与原值不同，
    /// 于是"抄错区域/抄错行"一定改变判据，不会被纯色区域喂成假绿。
    fn tiny_screen(w: i32, h: i32) -> Vec<u8> {
        let mut v = vec![0u8; (w * h) as usize * 4];
        for (i, b) in v.iter_mut().enumerate() {
            *b = if i % 4 == 3 {
                0
            } else {
                ((i * 5) % 251 + 5) as u8
            };
        }
        v
    }

    /// 双缓冲那一帧的底：选区里是原图那一份、选区外是压暗那一份，两处同一批像素。
    #[test]
    fn compose_into_lays_the_veil_outside_and_the_original_inside() {
        let (w, h) = (4i32, 2i32);
        let base = tiny_screen(w, h);
        let dim = dim_bgra(&base);
        let mut dst = vec![0u8; base.len()];
        compose_into_region(
            &mut dst,
            &base,
            &dim,
            Some((1, 0, 3, 2)),
            (0, 0, w, h),
            w,
            h,
        );
        for y in 0..h {
            for x in 0..w {
                let i = ((y as usize) * (w as usize) + x as usize) * 4;
                let inside = (1..3).contains(&x) && (0..2).contains(&y);
                if inside {
                    assert_eq!(
                        &dst[i..i + 3],
                        &base[i..i + 3],
                        "选区里 ({x},{y}) 不是原图那一份"
                    );
                    assert_eq!(
                        dst[i + 3],
                        255,
                        "选区里 ({x},{y}) 的 alpha 没钉住：屏幕上会透出黑"
                    );
                    assert_ne!(&dst[i..i + 3], &dim[i..i + 3], "夹具退化：亮区与蒙版同值");
                } else {
                    assert_eq!(
                        &dst[i..i + 4],
                        &dim[i..i + 4],
                        "选区外 ({x},{y}) 不是压暗那一份"
                    );
                }
            }
        }
    }

    /// 还没定选区（只有悬停命中，甚至什么都没有）时，整帧就是压暗那一份。
    #[test]
    fn compose_into_without_a_bright_rect_is_the_plain_veil() {
        let (w, h) = (3i32, 3i32);
        let base = tiny_screen(w, h);
        let dim = dim_bgra(&base);
        let mut dst = vec![0u8; base.len()];
        compose_into_region(&mut dst, &base, &dim, None, (0, 0, w, h), w, h);
        assert_eq!(dst, dim);
        let mut dst2 = vec![0u8; base.len()];
        compose_into_region(
            &mut dst2,
            &base,
            &dim,
            Some((0, 0, 0, 5)),
            (0, 0, w, h),
            w,
            h,
        );
        assert_eq!(dst2, dim, "零宽零高的亮区不该动笔");
    }

    /// 亮区越出屏幕（拖到边缘、或悬浮在虚拟屏之外）：只抄在界内的那几行，不许越界写。
    #[test]
    fn compose_into_clamps_a_selection_that_runs_off_the_frozen_screen() {
        let (w, h) = (4i32, 4i32);
        let base = tiny_screen(w, h);
        let dim = dim_bgra(&base);
        let mut dst = dim.clone();
        compose_into_region(
            &mut dst,
            &base,
            &dim,
            Some((-6, -2, 3, 9)),
            (0, 0, w, h),
            w,
            h,
        );
        for y in 0..h {
            for x in 0..w {
                let i = ((y as usize) * (w as usize) + x as usize) * 4;
                let inside = (0..3).contains(&x) && (0..4).contains(&y);
                let want = if inside {
                    &base[i..i + 3]
                } else {
                    &dim[i..i + 3]
                };
                assert_eq!(&dst[i..i + 3], want, "越界选区在 ({x},{y}) 抄错");
            }
        }
        // 目的地不够一屏时整帧不动笔：半途写脏别人的内存比这一帧没更新糟得多
        let mut short = vec![0u8; base.len() - 1];
        compose_into_region(
            &mut short,
            &base,
            &dim,
            Some((0, 0, 4, 4)),
            (0, 0, w, h),
            w,
            h,
        );
        assert!(short.iter().all(|b| *b == 0), "缓冲不够还动了笔");
    }

    /// 接线：这一帧的底必须由 `compose_into` 合成进双缓冲、窗口每帧只被 `BitBlt` 交一次。
    ///
    /// 纯函数判得再对，绘制路径不走它等于没修（旧写法是每帧两次全屏 `SetDIBitsToDevice`
    /// 直接把窗口刷成"先暗后亮"的两帧）。判据按调用形态比，不比函数名。
    #[test]
    fn paint_composites_into_the_backbuffer_and_presents_once() {
        let src = prod_src();
        let cut = src.len();
        let flat: String = src[..cut].chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(
            flat.matches("=compose_into_region(").count(),
            1,
            "paint 该有一次合成，实际 {} 次",
            flat.matches("=compose_into_region(").count()
        );
        assert_eq!(
            flat.matches("BitBlt(window_dc,").count(),
            1,
            "交给窗口的整帧只该有一次，实际 {} 次",
            flat.matches("BitBlt(window_dc,").count()
        );
        // 双缓冲两头都要接上：paint 里拿，覆盖层销毁时还（一屏就是八 MB 以上）
        assert_eq!(
            flat.matches("back_acquire(&mutsnip.back,bw,bh)").count(),
            1,
            "paint 不再从状态里拿双缓冲了"
        );
        assert_eq!(
            flat.matches("back_release(&muts.back)").count(),
            1,
            "WM_DESTROY 不再还双缓冲了"
        );
    }

    /// 光标同时压着两层时取 Z 序里靠前的那个（`EnumWindows` 就是从最上面往下枚举）。
    #[test]
    fn takes_the_topmost_candidate_covering_the_point() {
        let list = [
            cand(true, (100, 100, 300, 260)),
            cand(true, (50, 50, 600, 600)),
        ];
        assert_eq!(
            window_hit(&list, SCREEN, 150, 150),
            Some((100, 100, 300, 260))
        );
    }

    /// 桌面不是窗口：单击壁纸在快速模式里不能被当成"选中整个桌面"。
    ///
    /// 旧行为是 `Progman`/`WorkerW` 也进候选，于是热键→点一下桌面想取消，结果
    /// 存了一张整屏图、剪贴板也被盖掉。
    #[test]
    fn desktop_shell_windows_are_never_picked() {
        // 桌面在最上面，下面压着真正的应用窗口 ⇒ 必须跳过桌面选应用。
        let list = [
            cand_class(true, (0, 0, 1920, 1080), "Progman"),
            cand(true, (400, 400, 700, 500)),
        ];
        assert_eq!(
            window_hit(&list, SCREEN, 450, 450),
            Some((400, 400, 700, 500)),
            "桌面类没被跳过，抢走了应用窗口"
        );
        // 只有桌面 ⇒ 没有可选的窗口，交给 `release_outcome` 走 Cancel。
        assert_eq!(
            window_hit(
                &[cand_class(true, (0, 0, 1920, 1080), "WorkerW")],
                SCREEN,
                500,
                500
            ),
            None
        );
        assert_eq!(
            release_outcome((5, 5, 6, 6), None),
            Release::Cancel,
            "点空桌面必须取消，不能存一张整屏图"
        );
    }

    /// 覆盖层自己必须排掉（全屏、最上面，不排掉每次都挑中蒙版），但同一个进程的主窗口要能选中：
    /// FocusFlow 摆在自己屏幕上时单击它应截它，而不是越过它去选下面别的程序窗口。
    #[test]
    fn skips_only_the_overlay_and_can_pick_another_window_of_our_process() {
        let list = [
            cand_class(true, (0, 0, 1920, 1080), OVERLAY_CLASS),
            cand(true, (400, 400, 700, 500)),
            cand(true, (450, 450, 900, 800)),
        ];
        assert_eq!(
            window_hit(&list, SCREEN, 450, 450),
            Some((400, 400, 700, 500)),
            "覆盖层要跳过，但同进程的主窗口不能被一起跳过（否则选到 Z 序下层别的窗口）"
        );
        assert_eq!(
            window_hit(&list[..1], SCREEN, 450, 450),
            None,
            "候选里只有覆盖层时没有可选的窗口"
        );
        assert_eq!(
            window_hit(
                &[
                    cand_class(true, (0, 0, 100, 100), OVERLAY_CLASS),
                    cand(true, (400, 400, 700, 500))
                ],
                SCREEN,
                450,
                450
            ),
            Some((400, 400, 700, 500))
        );
    }

    /// 不可见的候选排掉：最小化或隐藏的窗口标志位还挂在那儿，截它只会截到一张旧画面。
    /// 两层都要罩住光标，否则"跳过不可见"这条根本没被走到——点在第二层外面时连排掉都不必发生。
    #[test]
    fn skips_invisible_candidates() {
        let list = [
            cand(false, (0, 0, 1920, 1080)),
            cand(true, (10, 10, 20, 20)),
        ];
        assert_eq!(window_hit(&list, SCREEN, 15, 15), Some((10, 10, 20, 20)));
    }

    /// 其他虚拟桌面/挂起的 UWP 窗口 `IsWindowVisible` 仍是 true，但 DWM 把它 cloaked 了，
    /// 屏幕上根本没有它；单击时必须跳过，否则会选中一张看不见的窗口（截图里是下层桌面）。
    #[test]
    fn skips_dwm_cloaked_candidates() {
        let list = [
            cand_cloaked((0, 0, 1920, 1080)),
            cand(true, (10, 10, 20, 20)),
        ];
        assert_eq!(window_hit(&list, SCREEN, 15, 15), Some((10, 10, 20, 20)));
    }

    /// 退化矩形（宽或高不足 2 像素）不算一层，接着往下找；全是退化的就什么都没选中。
    #[test]
    fn skips_degenerate_rects() {
        let list = [cand(true, (0, 0, 1, 900)), cand(true, (0, 0, 30, 30))];
        assert_eq!(window_hit(&list, SCREEN, 5, 5), Some((0, 0, 30, 30)));
        assert_eq!(
            window_hit(&[cand(true, (0, 0, 1, 900))], SCREEN, 0, 0),
            None
        );
    }

    /// 探出虚拟屏幕的那一圈根本没有像素可截，要夹回屏幕；夹完仍有面积才算选中。
    #[test]
    fn clamps_a_window_sticking_out_of_the_virtual_screen() {
        let list = [cand(true, (1900, 1060, 2400, 1400))];
        assert_eq!(
            window_hit(&list, SCREEN, 1905, 1070),
            Some((1900, 1060, 1920, 1080))
        );
    }

    /// 副屏常在负原点：夹的左边是虚拟屏幕那条负边，不是 0。
    #[test]
    fn clamps_against_a_negative_screen_origin() {
        let wide = (-1280, 0, 1280, 1024);
        let list = [cand(true, (-1300, 100, -1000, 400))];
        assert_eq!(
            window_hit(&list, wide, -1200, 200),
            Some((-1280, 100, -1000, 400))
        );
    }

    /// 点在空白处（没有一层罩住它）返回 None：覆盖层就此取消，什么都不截、什么都不存。
    #[test]
    fn nothing_is_picked_when_no_candidate_covers_the_point() {
        let list = [cand(true, (100, 100, 200, 200))];
        assert_eq!(window_hit(&list, SCREEN, 900, 900), None);
    }

    #[test]
    fn negative_origin_screen_offsets_are_understood_in_client_coords() {
        // 候选是屏幕坐标，亮区要画在覆盖层自己的客户区坐标上：差一个 origin。
        let wide = (-1280, 0, 1920, 1080);
        let list = [cand(true, (-1000, 100, -700, 400))];
        assert_eq!(
            window_hit(&list, wide, -900, 200),
            Some((-1000, 100, -700, 400))
        );
        // 屏幕坐标 -900 => 覆盖层（原点 -1280）客户区 380
        let client = hover_at(&list, (-1280, 0), 3200, 1080, 380, 200);
        assert_eq!(client, Some((280, 100, 580, 400)));
    }

    #[test]
    fn norm_rect_folds_every_drag_direction() {
        assert_eq!(norm_rect(10, 20, 30, 40), (10, 20, 30, 40));
        assert_eq!(norm_rect(30, 40, 10, 20), (10, 20, 30, 40));
        assert_eq!(norm_rect(-5, 7, 3, -2), (-5, -2, 3, 7));
    }

    #[test]
    fn handles_sit_on_corners_and_edge_midpoints() {
        let pts = handle_points((100, 100, 200, 300));
        assert_eq!(
            pts,
            [
                (100, 100),
                (150, 100),
                (200, 100),
                (200, 200),
                (200, 300),
                (150, 300),
                (100, 300),
                (100, 200)
            ]
        );
        assert_eq!(hit_handle((100, 100, 200, 300), 201, 99), Some(2));
        assert_eq!(hit_handle((100, 100, 200, 300), 150, 300), Some(5));
        assert_eq!(hit_handle((100, 100, 200, 300), 150, 200), None);
    }

    #[test]
    fn each_handle_moves_only_its_own_edges() {
        let base = (100, 100, 300, 300);
        assert_eq!(resize_rect(base, 0, 80, 90, 1920, 1080), (80, 90, 300, 300));
        assert_eq!(
            resize_rect(base, 1, 200, 90, 1920, 1080),
            (100, 90, 300, 300)
        );
        assert_eq!(
            resize_rect(base, 2, 350, 120, 1920, 1080),
            (100, 120, 350, 300)
        );
        assert_eq!(
            resize_rect(base, 3, 350, 200, 1920, 1080),
            (100, 100, 350, 300)
        );
        assert_eq!(
            resize_rect(base, 4, 350, 350, 1920, 1080),
            (100, 100, 350, 350)
        );
        assert_eq!(
            resize_rect(base, 5, 200, 350, 1920, 1080),
            (100, 100, 300, 350)
        );
        assert_eq!(
            resize_rect(base, 6, 80, 350, 1920, 1080),
            (80, 100, 300, 350)
        );
        assert_eq!(
            resize_rect(base, 7, 80, 200, 1920, 1080),
            (80, 100, 300, 300)
        );
    }

    #[test]
    fn dragging_a_handle_past_the_opposite_edge_stops_at_the_minimum() {
        let base = (100, 100, 300, 300);
        // 左上角被拖到右下角之外：只能收到最小尺寸，不许翻面（翻面 = 宽高负号 = 裁出 0 像素）
        assert_eq!(
            resize_rect(base, 0, 500, 500, 1920, 1080),
            (298, 298, 300, 300)
        );
        assert_eq!(
            resize_rect(base, 4, 20, 20, 1920, 1080),
            (100, 100, 102, 102)
        );
    }

    #[test]
    fn handles_clamp_to_the_screen() {
        let base = (1900, 1060, 1920, 1080);
        assert_eq!(
            resize_rect(base, 4, 2100, 2100, 1920, 1080),
            (1900, 1060, 1920, 1080)
        );
    }

    #[test]
    fn moving_keeps_the_size_and_never_leaves_the_screen() {
        let base = (100, 100, 300, 300);
        assert_eq!(move_rect(base, 50, -20, 1920, 1080), (150, 80, 350, 280));
        assert_eq!(move_rect(base, -5000, -5000, 1920, 1080), (0, 0, 200, 200));
        assert_eq!(
            move_rect(base, 5000, 5000, 1920, 1080),
            (1720, 880, 1920, 1080)
        );
    }

    #[test]
    fn shift_arrow_grows_only_the_bottom_right() {
        let base = (100, 100, 300, 300);
        assert_eq!(grow_rect(base, 1, 1, 1920, 1080), (100, 100, 301, 301));
        assert_eq!(grow_rect(base, -1, -1, 1920, 1080), (100, 100, 299, 299));
    }

    #[test]
    fn the_veil_darkens_every_channel_and_keeps_the_pixel_opaque() {
        let src = vec![255, 128, 0, 0, 0, 0, 0, 0];
        let dim = dim_bgra(&src);
        // 255 * 140 / 255 = 140；128 * 140 / 255 = 70；0 还是 0
        assert_eq!(dim[..4], [140, 70, 0, 255]);
        assert_eq!(dim[4..], [0, 0, 0, 255]);
        // 判据对"忘了压暗"敏感：原样拷贝会在这里红
        assert_ne!(dim[0], src[0]);
    }

    #[test]
    fn mosaic_averages_each_cell_over_the_whole_cell() {
        // 4x1 图，两格（cell=2）：第一格 (0,1)=(10,30)、第二格 (50,70)
        let src: Vec<u8> = vec![10, 10, 10, 0, 30, 30, 30, 0, 50, 50, 50, 0, 70, 70, 70, 0];
        let out = mosaic_block(&src, 4, 1, 0, 0, 4, 1, 2, (0, 0));
        assert_eq!(&out[0..4], &[20, 20, 20, 255]);
        assert_eq!(&out[0..4], &out[4..8]);
        assert_eq!(&out[8..12], &[60, 60, 60, 255]);
        assert_eq!(&out[8..12], &out[12..16]);
    }

    #[test]
    fn mosaic_cells_are_anchored_to_the_image_not_to_the_block() {
        // 同一张 4x1 图，从 x=1 开始要 2 像素。绝对格网是 0..2 / 2..4：
        // 块里第一列只摊到图上的 x=1（值 30），第二列只摊到 x=2（值 50）。
        // 若格子改成"从块头重新数"，第一列会变成 (30+50)/2=40 —— 两块的接缝就会对不齐。
        let src: Vec<u8> = vec![10, 10, 10, 0, 30, 30, 30, 0, 50, 50, 50, 0, 70, 70, 70, 0];
        let out = mosaic_block(&src, 4, 1, 1, 0, 2, 1, 2, (0, 0));
        assert_eq!(&out[0..4], &[30, 30, 30, 255]);
        assert_eq!(&out[4..8], &[50, 50, 50, 255]);
    }

    /// 预览与落盘必须是同一份马赛克：格网只认「保存下来那张图」的原点。
    ///
    /// 现量形状（旧写法）：预览把整屏冻结图当源，格网于是锚在屏幕上，而文件里锚在选区上。
    /// 选区起点 (4,3) 在 cell=3 下不整格 ⇒ 两处把同一批像素分成不同的组，屏幕上看到的
    /// 马赛克不是存下来那个（打码这种"要看清遮住了什么"的动作尤其吃这一条）。
    #[test]
    fn the_preview_mosaic_and_the_baked_mosaic_are_the_same_pixels() {
        let (bw, bh, cell) = (10, 10, 3);
        let base: Vec<u8> = (0..(bw * bh))
            .flat_map(|v| [v as u8, v as u8, v as u8, 255])
            .collect();
        // 选区左上角就是「保存下来那张图」的原点
        let (sl, st, sw, sh) = (4, 3, 6, 6);
        let crop = crop_rect(&base, bw, sl, st, sw, sh).expect("裁出选区");
        let baked = mosaic_block(&crop, sw, sh, 0, 0, sw, sh, cell, (0, 0));
        let previewed = mosaic_block(&base, bw, bh, sl, st, sw, sh, cell, (sl, st));
        assert_eq!(
            previewed, baked,
            "选区起点不整格时预览与文件分组不同 ⇒ 所见非所得"
        );
        // 夹具前提：这个形状要分辨得出锚点（拿屏幕原点当锚必须给出一份不同的图）
        let anchored_to_screen = mosaic_block(&base, bw, bh, sl, st, sw, sh, cell, (0, 0));
        assert_ne!(
            anchored_to_screen, baked,
            "夹具无区分性：换锚点也看不出差别，那条相等断言就成了恒绿"
        );
    }

    /// 接线守卫：上面那条只证明 `mosaic_block` 认锚，这一条证明**两个调用点各交了什么锚**：
    #[test]
    fn both_mosaic_paths_pass_their_own_image_origin() {
        // 预览交选区左上角（它的源是整屏），烤图交自己的原点（它的源就是那张图）。
        // 判据按"调用形态"比，不比函数名；先把空白归一化，fmt 怎么重排都顶得住。
        let src = prod_src();
        let cut = src.len();
        let flat: String = src[..cut].chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(
            flat.matches("=mosaic_block(").count(),
            2,
            "生产段该有且只有两处马赛克调用，实际 {} —— 新调用点没被这条钉住",
            flat.matches("=mosaic_block(").count()
        );
        let preview =
            "mosaic_block(base,base_w,base_h,rc.0+*x,rc.1+*y,*mw,*mh,MOSAIC_CELL,(rc.0,rc.1)";
        let baked = "mosaic_block(img,w,h,*x,*y,*mw,*mh,MOSAIC_CELL,(0,0)";
        assert!(flat.contains(preview), "预览那处不再把锚点交回选区左上角");
        assert!(flat.contains(baked), "烤图那处不再把源图自己的原点当锚点");
    }

    /// 读数条整条盒子必须留在可见区里（右沿与底沿各夹一次）。
    #[test]
    fn a_chip_is_kept_inside_the_visible_box() {
        assert_eq!(chip_origin(100, 100, 50, 20, (1000, 800)), (100, 100));
        // 右沿：盒子宽 300 而可见区只有 320 ⇒ 左上角最多到 20
        assert_eq!(chip_origin(200, 10, 300, 20, (320, 200)), (20, 10));
        // 底沿：盒子高 30 而窗口只有 40 ⇒ 顶边最多到 10（旧写法画到 35+30 出屏）
        assert_eq!(chip_origin(5, 35, 100, 30, (400, 40)), (5, 10));
        // 盒子两个方向都比可见区大时停在原点：负到屏幕外等于整条读不到
        assert_eq!(chip_origin(50, 50, 900, 400, (400, 300)), (0, 0));
        // 接线：`draw_chip` 必须真的把量出来的盒子尺寸与可见区交给这把夹子——
        // 纯函数判得再对，没人调它等于没修。
        let src = prod_src();
        let cut = src.len();
        let flat: String = src[..cut].chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            flat.contains("let(x,y)=chip_origin(x,y,cw,ch,(vis.right,vis.bottom))"),
            "draw_chip 不再走这把夹子了"
        );
    }

    #[test]
    fn mosaic_clamps_to_the_image_and_fills_the_rest_with_zero() {
        let src: Vec<u8> = vec![10, 10, 10, 0, 30, 30, 30, 0];
        let out = mosaic_block(&src, 2, 1, 1, 0, 3, 1, 2, (0, 0));
        // 块里第一列还在图里（取到 x=1），后两列图里根本没有 => 留 0，不许拿越界字节平均
        assert_eq!(&out[0..4], &[30, 30, 30, 255]);
        assert_eq!(&out[4..8], &[0, 0, 0, 0]);
        assert_eq!(&out[8..12], &[0, 0, 0, 0]);
    }

    #[test]
    fn crop_takes_rows_and_refuses_out_of_bounds() {
        // 4x2 图，行首分别是 0、1、2、3 / 4、5、6、7
        let src: Vec<u8> = (0..32u8).collect();
        let c = crop_rect(&src, 4, 1, 0, 2, 2).unwrap();
        assert_eq!(c.len(), 16);
        assert_eq!(&c[0..4], &[4, 5, 6, 7]);
        assert_eq!(&c[4..8], &[8, 9, 10, 11]);
        assert_eq!(&c[8..12], &[20, 21, 22, 23]);
        assert!(crop_rect(&src, 4, 3, 0, 2, 2).is_none());
        assert!(crop_rect(&src, 4, 0, 1, 4, 2).is_none());
        assert!(crop_rect(&src, 4, 0, 0, 0, 2).is_none());
    }

    #[test]
    fn the_bar_wraps_instead_of_running_off_screen() {
        let (wide, w, h) = bar_flow(2000);
        assert_eq!(wide.len(), BAR_SPECS.len());
        assert_eq!(h, BAR_ROW_H);
        assert!(w > 0);
        let (narrow, nw, nh) = bar_flow(200);
        assert!(nw <= 200, "换行后不该比可用宽度还宽：{nw}");
        assert!(nh > BAR_ROW_H, "装不下就得摊成多行");
        // 每一行内的按钮不许重叠，且都落在 [0, max_w]
        for b in &narrow {
            assert!(b.x >= 0 && b.x + b.w <= 200 + 1, "{:?} 越出可用宽度", b.id);
        }
        let mut rows: std::collections::HashMap<i32, (i32, i32)> = std::collections::HashMap::new();
        for b in &narrow {
            let e = rows.entry(b.y).or_insert((i32::MAX, i32::MIN));
            e.0 = e.0.min(b.x);
            e.1 = e.1.max(b.x + b.w);
            assert!(e.1 <= 200);
        }
        assert!(rows.len() > 1);
    }

    #[test]
    fn the_bar_flips_above_the_selection_when_there_is_no_room_below() {
        let sel = (100, 900, 400, 1000);
        let (x, y) = bar_placement(sel, 1920, 1080, 600, 70);
        assert_eq!(y, 1000 + 6);
        assert_eq!(x, 100);
        let sel2 = (100, 950, 400, 1076);
        let (_, y2) = bar_placement(sel2, 1920, 1080, 600, 70);
        assert_eq!(y2, 950 - 70 - 6);
        // 上下都没位置（一条 100 高的屏 + 顶到上沿的选区）：贴 4 像素，不许跑到负坐标
        let sel3 = (100, 0, 400, 90);
        let (_, y3) = bar_placement(sel3, 1920, 100, 600, 70);
        assert_eq!(y3, 4);
        // 横向夹回屏幕
        let (x4, _) = bar_placement((1700, 300, 1900, 500), 1920, 1080, 600, 70);
        assert_eq!(x4, 1920 - 4 - 600);
    }

    /// DIP→物理像素的换算：四舍五入到整像素，1.0 时一个数都不许变。
    #[test]
    fn ui_scale_rounds_dip_to_physical_pixels() {
        assert_eq!(ui_at(26, 1.0), 26);
        assert_eq!(ui_at(8, 1.25), 10);
        assert_eq!(ui_at(26, 1.5), 39);
        assert_eq!(ui_at(3, 1.5), 5);
        assert_eq!(ui_at(240, 2.0), 480);
    }

    /// 150% DPI：工具条、手柄与读数带都得跟着放大，而不是只把字放大。
    #[test]
    fn a_150_percent_overlay_scales_toolbar_handles_and_readouts() {
        let (btns1, _) = bar_rects_at((200, 200, 800, 600), 1920, 1080, 1.0);
        let (btns15, bar15) = bar_rects_at((200, 200, 800, 600), 1920, 1080, 1.5);
        assert_eq!(btns1[0].w, 36, "100% 时按钮宽度不该变");
        assert_eq!(btns1[0].h, 26, "100% 时按钮高度不该变");
        assert_eq!(btns15[0].w, 54, "150% 时按钮宽度应随 DPI 放大");
        assert_eq!(btns15[0].h, 39, "150% 时按钮高度应随 DPI 放大");
        assert!(
            bar15.0 + bar15.2 <= 1920 && bar15.1 + bar15.3 <= 1080,
            "放大后的工具条跑出屏幕: {bar15:?}"
        );

        // 100% 时 x=206 已在角手柄外；150% 时命中框放大到 ±6，必须命中。
        let rc = (100, 100, 200, 300);
        assert_eq!(hit_handle_at(rc, 206, 100, 1.0), None);
        assert_eq!(hit_handle_at(rc, 206, 100, 1.5), Some(2));

        let band1 = chip_band_at(100, 500, 500, 1.0);
        let band15 = chip_band_at(100, 500, 500, 1.5);
        assert!(
            band15.3 - band15.1 > band1.3 - band1.1,
            "读数带的预留高度没有随 DPI 放大"
        );
    }

    #[test]
    fn bar_buttons_land_where_the_placement_says() {
        let sel = (200, 200, 500, 400);
        let (btns, bar) = bar_rects(sel, 1920, 1080);
        assert_eq!(btns.len(), BAR_SPECS.len());
        for b in &btns {
            assert!(
                b.x >= bar.0 && b.x + b.w <= bar.0 + bar.2 + 1,
                "{:?} 越出条外",
                b.id
            );
            assert!(b.y >= bar.1 && b.y + b.h <= bar.1 + bar.3 + 1);
        }
        // id 是验收脚本的抓手：改名之前先确认它们都在
        for id in [
            "rect", "mosaic", "block", "c1", "w2", "f3", "undo", "redo", "pin", "save", "cancel",
        ] {
            assert!(btns.iter().any(|b| b.id == id), "工具条少了 {id}");
        }
    }

    #[test]
    fn two_snips_in_the_same_second_do_not_overwrite_each_other() {
        let listing = vec!["snip_20261028_120000_300x200.png".to_string()];
        assert_eq!(
            out_name("20261028_120000", 300, 200, &[]),
            "snip_20261028_120000_300x200.png"
        );
        assert_eq!(
            out_name("20261028_120000", 300, 200, &listing),
            "snip_20261028_120000_300x200_2.png"
        );
        // 尺寸不同的两张本来就不撞名，不该被加后缀
        assert_eq!(
            out_name("20261028_120000", 640, 480, &listing),
            "snip_20261028_120000_640x480.png"
        );
    }

    /// 清单读不到的那一次，也不许把已经在盘上的那一张截断盖掉。
    ///
    /// 上面那条用例判的是"名字怎么挑"，前提永远是**清单读得到**；而写盘那一步从前只信清单：
    /// `read_dir(...).unwrap_or_default()` 把"读不到"折成"目录里是空的"，同名的先例就看不见，
    /// 下一句 `fs::write` 是 truncate ⇒ 上一张截图整个被盖掉，日志与回执还写着
    /// 「截图已保存：<同一个路径>」。这一档真把 `read_dir` 弄失败在本机不稳定，
    /// 所以名字挑选抽成 `write_png_listing`，清单来源做成可注入的参数。
    ///
    /// 四条腿：①清单读不到（`None`）时新那张落到别的名字上、**旧那张的内容一字未动**；
    /// ②清单谎报"空"时结论一样，且与①不撞名；③清单如实为空时仍用那个最朴素的名字
    /// （不许无缘无故多挪一层后缀）；④占满上限时报错，且不回过去盖任何东西。
    #[test]
    fn a_shot_never_truncates_the_one_already_on_disk() {
        // 夹具落系统临时目录、名字带进程号与纳秒：受限/低完整性进程（门禁里的测试
        // 进程就是这样）写不进仓库里由普通进程建出来的目录，那与这条用例要证明的
        // 「不覆盖已有截图」无关，却会让它在门禁里假红。临时目录两侧都能写，唯一
        // 名字也免掉并行用例互相清理。
        let dir = std::env::temp_dir().join(format!(
            "ff_snip_no_truncate_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("建得出夹具目录");
        let ts = "20261103_023000";
        let base = dir.join(format!("snip_{ts}_300x200.png"));
        std::fs::write(&base, b"the earlier shot").expect("先摆一张在同名位置");

        let png = b"the new shot";
        let got = write_png_listing(&dir, png, 300, 200, ts, None).expect("该落到别的名字上");
        assert_ne!(
            got,
            base,
            "同名那张已经在这儿了，不许回头盖它: {}",
            got.display()
        );
        assert_eq!(
            std::fs::read(&base).unwrap(),
            b"the earlier shot",
            "上一张截图被这一张截断改掉了"
        );
        assert_eq!(
            std::fs::read(&got).unwrap(),
            png.to_vec(),
            "新这张自己得真写进去: {}",
            got.display()
        );

        let got2 = write_png_listing(&dir, png, 300, 200, ts, Some(Vec::new()))
            .expect("清单谎报为空时也该找得到空位");
        assert_ne!(got2, base, "同前：不许盖先例: {}", got2.display());
        assert_ne!(got2, got, "两次落盘也不许撞同一个名字");

        // ③ 清单如实为空 ⇒ 还是那个最朴素的名字
        let fresh = dir.join("fresh");
        let ok = write_png_listing(&fresh, png, 640, 480, ts, Some(Vec::new())).expect("写得出去");
        assert_eq!(
            ok.file_name().map(|n| n.to_string_lossy().into_owned()),
            Some(format!("snip_{ts}_640x480.png")),
            "没有先例时不许无缘无故多挪一层后缀"
        );

        // ④ 占满上限：报错，而不是回头去盖
        let crowded = dir.join("crowded");
        std::fs::create_dir_all(&crowded).expect("建得出拥挤目录");
        std::fs::write(crowded.join(format!("snip_{ts}_10x10.png")), b"keep me").unwrap();
        for n in 2..=SNIP_NAME_TRIES as u32 {
            std::fs::write(crowded.join(format!("snip_{ts}_10x10_{n}.png")), b"keep me").unwrap();
        }
        let err = write_png_listing(&crowded, png, 10, 10, ts, None)
            .expect_err("名字占满就该报错，不许没完没了地试");
        assert!(
            err.contains("没落盘") && err.contains("没有盖掉"),
            "报错要说清这张没写成、也没动别人的: {err}"
        );
        assert_eq!(
            std::fs::read(crowded.join(format!("snip_{ts}_10x10.png"))).unwrap(),
            b"keep me",
            "撞满上限那一次也不许回头截断第一张"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 两个清理边界：①写 PNG 中途失败不能把 create_new 占出的半截文件留在截图目录；
    /// ②重选/重入标注必须先收掉旧文字框并清 text_edit，空框不能停到新选区里，
    /// 之后输入也不能沿用旧 text_at 写到新选区外；换框失败也不能留悬空句柄。
    #[test]
    fn snip_failed_writes_and_reselection_leave_no_stale_artifacts() {
        let commit = include_str!("snip/commit.rs");
        let branch = &commit[commit.find("Ok(mut f) =>").expect("写 PNG 分支不见了")..];
        let branch = &branch[..branch.find("Err(e) if e.kind()").unwrap_or(branch.len())];
        assert!(
            branch.contains("if let Err(e) = f.write_all(png)")
                && branch.contains("drop(f);")
                && branch.contains("std::fs::remove_file(&path)"),
            "写盘失败必须先关文件再移除刚占出的目标，不能留半截 snip_*.png"
        );

        let overlay = include_str!("snip/overlay.rs");
        let finish = &overlay[overlay
            .find("pub(super) unsafe fn finish_selection")
            .expect("finish_selection 不见了")..];
        let to_clear = finish
            .find("start_annotate_for_selection(&mut s);")
            .expect("进入标注后应走统一的选区复位（清旧 marks/回执）");
        let discard_before = finish[..to_clear]
            .find("discard_text_edit_before_reselect();")
            .expect("重入标注前没有收掉旧文字框");
        let annotate_guard = finish[..to_clear]
            .rfind("if !annotate {")
            .expect("quick 分支不见了");
        assert!(
            discard_before > annotate_guard,
            "只有真正进入标注并更换选区时才收旧框，quick/pin 不受影响"
        );
        let root = include_str!("snip.rs");
        let reset = &root[root
            .find("fn start_annotate_for_selection")
            .expect("选区复位的 helper 不见了")..];
        let reset = &reset[..reset.find("\n}\n").expect("选区复位 helper 没收尾")];
        assert!(
            reset.contains("s.marks.clear();") && reset.contains("s.notice = None;"),
            "进入标注后要清旧 marks，并清掉上一笔的失败回执"
        );
        let helper = &overlay[overlay
            .find("pub(super) unsafe fn discard_text_edit_before_reselect")
            .expect("旧框丢弃 helper 不见了")..];
        let helper = &helper[..helper
            .find("pub(super) fn text_edit_box")
            .expect("helper 没收尾")];
        assert!(
            helper.contains("finish_text_edit(HWND(old as *mut core::ffi::c_void), (0, 0), false)")
                && helper.contains("s.text_edit = 0;"),
            "重选必须销毁旧框（不保留旧区文字）并清掉 text_edit"
        );
        let open = &overlay[overlay
            .find("pub(super) unsafe fn open_text_edit")
            .expect("open_text_edit 不见了")..];
        let open_to_create = open
            .find("let created = CreateWindowExW")
            .expect("CreateWindowExW 不见了");
        assert!(
            open[..open_to_create].contains("s.text_edit = 0;"),
            "旧框销毁后、建新框前必须先清旧句柄，建框失败也不能留悬空 EDIT"
        );
    }

    /// 切工具/点工具条前必须收掉还挂着的文字框：空框直接丢，有字按失焦提交。
    /// 否则空 EDIT 会带着焦点留在屏上，Ctrl+Z / Delete 被它吃掉，切工具也不生效。
    #[test]
    fn clicking_outside_a_text_edit_finishes_it_before_the_toolbar_action() {
        let overlay = include_str!("snip/overlay.rs");
        let down = &overlay[overlay
            .find("WM_LBUTTONDOWN =>")
            .expect("WM_LBUTTONDOWN 分支不见了")..];
        let finish_at = down
            .find("finish_open_text_edit(hwnd);")
            .expect("点父窗口前没先收文字框");
        let press_at = down.find("let press = SNIP").expect("Press 判定不见了");
        assert!(
            finish_at < press_at,
            "必须先收掉文字框，再判这次点击落在工具条/画布哪个动作上"
        );
        let helper = &overlay[overlay
            .find("pub(super) unsafe fn finish_open_text_edit")
            .expect("finish_open_text_edit 不见了")..];
        let helper = &helper[..helper
            .find("pub(super) fn text_edit_box")
            .expect("finish_open_text_edit 没收尾")];
        assert!(
            helper.contains("GetWindowTextLengthW(h) > 0")
                && helper.contains("finish_text_edit(h, at, keep)")
                && helper.contains("s.text_edit = 0;")
                && helper.contains("SetFocus(Some(overlay))"),
            "收尾 helper 必须按有没有字决定保留、清 text_edit 并把焦点还给覆盖层"
        );
    }

    /// 拖一笔成什么形状；空串 = 这一笔不落。选区固定成 200x200 在 (100,100)。
    fn dragged(tool: u8, a: (i32, i32), b: (i32, i32), pts: &[(i32, i32)]) -> String {
        let sel = (100, 100, 300, 300);
        shape_from_drag(tool, a, b, pts, sel)
            .map(shape_id)
            .unwrap_or_default()
    }

    #[test]
    fn a_drag_becomes_the_shape_the_tool_promises() {
        assert_eq!(dragged(0, (110, 110), (210, 190), &[]), "rect:10,10,100,80");
        // 反向拖出来的也要是正宽高
        assert_eq!(dragged(0, (210, 190), (110, 110), &[]), "rect:10,10,100,80");
        assert_eq!(
            dragged(1, (110, 110), (210, 190), &[]),
            "arrow:10,10,110,90"
        );
        assert_eq!(
            dragged(3, (110, 110), (210, 190), &[]),
            "mosaic:10,10,100,80"
        );
        assert_eq!(
            dragged(4, (110, 110), (210, 190), &[]),
            "block:10,10,100,80"
        );
        // 太短的一笔不落（单击在标注里不是"画一个 0 宽方框"）
        assert_eq!(dragged(0, (110, 110), (111, 111), &[]), "");
        // 拖出选区外的部分被裁进来，不留下越界的笔
        assert_eq!(dragged(0, (0, 0), (400, 400), &[]), "rect:0,0,200,200");
        // 箭头/画笔拖出选区也要裁进来：GDI 会把越界部分裁掉，箭头部丢了就成无头线段，
        // mark_bbox 越界还会让 move_mark 的位移算错。
        assert_eq!(
            dragged(1, (150, 150), (500, 150), &[]),
            "arrow:50,50,200,50"
        );
        assert_eq!(dragged(1, (50, 50), (150, 150), &[]), "arrow:0,0,50,50");
        // 从选区边框线上起笔朝外拖：夹取后两端点重合，不许落一笔零长度、看不见的箭头
        // （旧实现用夹取前的距离判定，会留下 arrow:200,50,200,50 并占一次撤销）。
        assert_eq!(dragged(1, (300, 150), (400, 150), &[]), "");
        assert_eq!(dragged(1, (150, 300), (150, 400), &[]), "");
        assert_eq!(
            dragged(2, (100, 100), (103, 104), &[(1, 2), (3, 4)]),
            "pen:2"
        );
        assert_eq!(dragged(2, (100, 100), (103, 104), &[]), "");
        // 文字工具不在这里成笔（由 EDIT 提交）
        assert_eq!(dragged(5, (110, 110), (210, 190), &[]), "");
    }

    #[test]
    fn arrow_and_pen_points_stay_inside_the_selection() {
        let sel = (100, 100, 300, 300);
        match shape_from_drag(1, (150, 150), (500, 150), &[], sel) {
            Some(Shape::Arrow(x0, y0, x1, y1)) => {
                assert_eq!(
                    (x0, y0, x1, y1),
                    (50, 50, 200, 50),
                    "箭头两端点夹进选区本地 200x200"
                );
            }
            other => panic!("应得到夹进选区的箭头: {other:?}"),
        }
        match shape_from_drag(
            2,
            (100, 100),
            (103, 104),
            &[(-5, 2), (3, 400), (150, 150)],
            sel,
        ) {
            Some(Shape::Pen(pts)) => assert_eq!(
                pts,
                vec![(0, 2), (3, 200), (150, 150)],
                "画笔每个点都夹进 [0,200]x[0,200]"
            ),
            other => panic!("应得到夹进选区的画笔: {other:?}"),
        }
    }

    /// 选区搬动/改大小后笔迹必须跟着同一块底图像素走：本地坐标反向平移，
    /// 撤销/重做快照一并平移；只改右/下边（原点不变）时什么都不动。
    #[test]
    fn moving_the_selection_keeps_marks_anchored_to_the_same_base_pixels() {
        let style = Style {
            rgb: 0,
            w: 1,
            font: 12,
        };
        let block = |x: i32, y: i32| Mark {
            shape: Shape::Block(x, y, 20, 20),
            style,
        };
        let mut marks = vec![block(10, 10)];
        let mut undo_stack = vec![vec![block(10, 10)], vec![block(12, 10)]];
        let mut redo_stack = vec![vec![block(11, 10)]];
        // 选区右移 1、下移 2：本地坐标左移 1、上移 2，底图上那块仍盖在原来的像素上。
        reanchor_marks(
            &mut marks,
            &mut undo_stack,
            &mut redo_stack,
            (100, 100, 300, 300),
            (101, 102, 301, 302),
        );
        let pos = |m: &Mark| match &m.shape {
            Shape::Block(x, y, ..) => (*x, *y),
            other => panic!("应是色块: {other:?}"),
        };
        assert_eq!(pos(&marks[0]), (9, 8));
        assert_eq!(pos(&undo_stack[0][0]), (9, 8), "撤销快照也要换到新坐标系");
        assert_eq!(pos(&undo_stack[1][0]), (11, 8));
        assert_eq!(pos(&redo_stack[0][0]), (10, 8), "重做快照也要换到新坐标系");

        // 只改右/下边（grow_rect 这类）原点不变：笔迹原样不动。
        reanchor_marks(
            &mut marks,
            &mut undo_stack,
            &mut redo_stack,
            (101, 102, 301, 302),
            (101, 102, 330, 340),
        );
        assert_eq!(pos(&marks[0]), (9, 8));
        assert_eq!(pos(&undo_stack[1][0]), (11, 8));

        // 其它形状按同一平移量整体挪：箭头两端、画笔每个点、文字锚点。
        let mut arrow = Mark {
            shape: Shape::Arrow(1, 2, 3, 4),
            style,
        };
        shift_mark(&mut arrow, 5, -6);
        assert!(matches!(arrow.shape, Shape::Arrow(6, -4, 8, -2)));
        let mut pen = Mark {
            shape: Shape::Pen(vec![(1, 2), (3, 4)]),
            style,
        };
        shift_mark(&mut pen, 5, -6);
        assert!(matches!(&pen.shape, Shape::Pen(p) if p == &vec![(6, -4), (8, -2)]));
        let mut txt = Mark {
            shape: Shape::Text(5, 6, "字".to_string()),
            style,
        };
        shift_mark(&mut txt, 5, -6);
        assert!(matches!(&txt.shape, Shape::Text(10, 0, t) if t == "字"));
    }

    fn shape_id(s: Shape) -> String {
        match s {
            Shape::Rect(x, y, w, h) => format!("rect:{x},{y},{w},{h}"),
            Shape::Arrow(x0, y0, x1, y1) => format!("arrow:{x0},{y0},{x1},{y1}"),
            Shape::Pen(p) => format!("pen:{}", p.len()),
            Shape::Block(x, y, w, h) => format!("block:{x},{y},{w},{h}"),
            Shape::Mosaic(x, y, w, h) => format!("mosaic:{x},{y},{w},{h}"),
            Shape::Text(x, y, t) => format!("text:{x},{y},{t}"),
        }
    }

    #[test]
    fn a_baked_block_replaces_only_the_pixels_under_it() {
        // 4x4 全 10 的一张图，中间盖一块红色（BGR 序里的 (0,45,255)）
        let img = vec![10u8; 4 * 4 * 4];
        let red = rgb(255, 45, 45);
        let marks = vec![Mark {
            shape: Shape::Block(1, 1, 2, 2),
            style: Style {
                rgb: red,
                w: 3,
                font: 30,
            },
        }];
        let out = render_marks(&img, 4, 4, &marks).expect("块状标注烘焙不该失败");
        let at = |x: i32, y: i32| {
            let i = ((y * 4 + x) as usize) * 4;
            [out[i], out[i + 1], out[i + 2]]
        };
        // 缓冲是 BGRA：内存里的字节序就是 B, G, R
        let want = [
            ((red >> 16) & 0xFF) as u8,
            ((red >> 8) & 0xFF) as u8,
            (red & 0xFF) as u8,
        ];
        assert_eq!(at(1, 1), want);
        assert_eq!(at(2, 2), want);
        // 块外面一格都不许动（烤图的判据不是"图变了"，而是"只有该变的地方变了"）
        assert_eq!(at(0, 0), [10, 10, 10]);
        assert_eq!(at(3, 3), [10, 10, 10]);
        assert_eq!(at(1, 0), [10, 10, 10]);
    }

    #[test]
    fn a_baked_mosaic_averages_the_original_pixels_under_it() {
        // 2x1 图（10 与 30）盖一格马赛克：两格合并成平均值，而不是留下原图
        let img: Vec<u8> = vec![10, 10, 10, 0, 30, 30, 30, 0];
        let marks = vec![Mark {
            shape: Shape::Mosaic(0, 0, 2, 1),
            style: Style {
                rgb: 0,
                w: 3,
                font: 30,
            },
        }];
        let out = render_marks(&img, 2, 1, &marks).expect("马赛克标注烘焙不该失败");
        assert_eq!(&out[0..3], &[20, 20, 20]);
        assert_eq!(&out[4..7], &[20, 20, 20]);
    }

    #[test]
    fn a_filled_block_is_exactly_the_pixels_promise() {
        let c = rgb(255, 45, 45);
        let b = fill_block(2, 1, c);
        assert_eq!(b.len(), 8);
        // BGRA：低字节是红，写进内存的顺序是 B, G, R, 255
        assert_eq!(&b[0..4], &[45, 45, 255, 255]);
        assert_eq!(&b[4..8], &[45, 45, 255, 255]);
        assert!(fill_block(0, 3, c).is_empty());
        assert!(fill_block(3, -1, c).is_empty());
    }

    #[test]
    fn baking_no_marks_returns_the_same_pixels() {
        // 快速版（没画任何东西）必须与原图逐字节相同：这条挡住"烤图顺手改了没标注的图"
        let img: Vec<u8> = (0..4 * 4 * 4).map(|i| i as u8).collect();
        assert_eq!(
            render_marks(&img, 4, 4, &[]).expect("无标注直接回原图"),
            img
        );
    }

    /// 图外不落笔：那一笔被拖出选区边界以外时，烤图一个字节都不许写；跨出边界的另一半
    /// 照旧只盖它压到的那些像素。
    ///
    /// 现量形状（旧写法）：`poke_pixels` 只挡 `dy < 0`、连图像高度都没收到，而
    /// `Drag::Pick` 走的 `move_mark` 加增量不夹界 ⇒ 下标落到 `w*h*4` 那块 DIB 之外，
    /// release(`panic = "abort"`) 里越界写一声不响。
    /// 字号这把尺子只有一把：画出来的全角步进必须等于 `mark_bbox` 拿去当步进的那个数。
    ///
    /// 旧写法烤图用 `-font`（字符高 em）而就地输入框用 `font`（单元格高），同一个 30 差
    /// 一成以上 ⇒ 框里写的字比落图的那行小一圈（所见非所得）。这条直接问 GDI。
    #[test]
    fn the_mark_text_font_measures_the_way_the_hit_box_measures() {
        unsafe {
            let hdc = GetDC(None);
            let f = mark_text_font(30);
            let old = SelectObject(hdc, f.into());
            let _ = SetBkMode(hdc, TRANSPARENT);
            let wide: Vec<u16> = "中中中".encode_utf16().collect();
            let mut sz = SIZE { cx: 0, cy: 0 };
            let _ = GetTextExtentPoint32W(hdc, &wide, &mut sz);
            SelectObject(hdc, old);
            let _ = DeleteObject(f.into());
            ReleaseDC(None, hdc);
            assert!(sz.cx > 0, "字体没造出来就别判了");
            assert!(
                (sz.cx - 3 * 30).abs() <= 6,
                "命中框按每字 30 算步进，画出来三个全角字宽 {} —— 字号与命中框不同一把尺子",
                sz.cx
            );
            assert!(
                sz.cy >= 30,
                "em=30 的行高不该小于 30（只有正值那侧才正好等于 30）：{}",
                sz.cy
            );
        }
    }

    /// 符号约定本身（上面那条 GDI 判据的形状前提）。
    #[test]
    fn the_mark_text_height_is_signed_as_em() {
        assert_eq!(text_font_height(30), -30);
        assert_eq!(text_font_height(0), -1, "0 号不许原样交给 CreateFontW");
        assert_eq!(text_font_height(-8), -1, "负数同样兜住");
    }

    #[test]
    fn a_mark_dragged_out_of_the_image_writes_nothing() {
        let img = vec![10u8; 4 * 4 * 4];
        let red = rgb(255, 45, 45);
        let block = |x: i32, y: i32, bw: i32, bh: i32| {
            vec![Mark {
                shape: Shape::Block(x, y, bw, bh),
                style: Style {
                    rgb: red,
                    w: 3,
                    font: 30,
                },
            }]
        };
        // 整块在底边之外（图只有 4 行，块从第 4 行开始）
        assert_eq!(
            render_marks(&img, 4, 4, &block(1, 4, 2, 2)).expect("图外块不写也不该失败"),
            img,
            "拖出底边那一笔不该改任何像素"
        );
        // 整块在右边之外
        assert_eq!(
            render_marks(&img, 4, 4, &block(4, 1, 2, 2)).expect("右边外不写"),
            img
        );
        // 整块在上方之外（旧写法这一支本来就被 `dy < 0` 挡住了）
        assert_eq!(
            render_marks(&img, 4, 4, &block(1, -3, 2, 2)).expect("上边外不写"),
            img
        );

        // 跨出底边的那一块：图内那行照写，图外那行照不写
        let out = render_marks(&img, 4, 4, &block(1, 3, 2, 2)).expect("跨底边的块应能烘焙");
        let at = |x: i32, y: i32| {
            let i = ((y * 4 + x) as usize) * 4;
            [out[i], out[i + 1], out[i + 2]]
        };
        let want = [
            ((red >> 16) & 0xFF) as u8,
            ((red >> 8) & 0xFF) as u8,
            (red & 0xFF) as u8,
        ];
        assert_eq!(at(1, 3), want, "图内那一行要照写");
        assert_eq!(at(1, 2), [10, 10, 10], "块没压到的像素不许动");

        // 下标函数自己：四条边各有答案
        assert_eq!(
            poke_dst_index(DibSize { w: 4, h: 4 }, 3, 3),
            Some((3 * 4 + 3) * 4)
        );
        assert_eq!(poke_dst_index(DibSize { w: 4, h: 4 }, 4, 0), None, "右边外");
        assert_eq!(
            poke_dst_index(DibSize { w: 4, h: 4 }, 0, 4),
            None,
            "底边外（旧写法在这里回一个图外的下标）"
        );
        assert_eq!(
            poke_dst_index(DibSize { w: 4, h: 4 }, -1, 0),
            None,
            "左边外"
        );
        assert_eq!(
            poke_dst_index(DibSize { w: 4, h: 4 }, 0, -1),
            None,
            "上边外"
        );
    }

    #[test]
    fn repressing_the_annotate_key_abandons_but_the_quick_key_does_not() {
        // 没有在飞的会话：两条键都正常开
        assert_eq!(repress_action(false, true), Repress::Open);
        assert_eq!(repress_action(false, false), Repress::Open);
        // 在飞：标注键打断并重来，快速键不打断（它的语义是"立刻出一张"，吃掉选区更糟）
        assert_eq!(repress_action(true, true), Repress::AbandonAndOpen);
        assert_eq!(repress_action(true, false), Repress::Busy);
    }

    /// 并贴图键与快速键同档（`annotate = false`）：在飞时重按 = Busy，不打断、不丢选区；
    /// 没有会话时正常开。
    #[test]
    fn repressing_the_pin_key_is_busy_like_the_quick_key() {
        assert_eq!(repress_action(false, false), Repress::Open);
        assert_eq!(repress_action(true, false), Repress::Busy);
    }

    fn mk(shape: Shape, w: i32) -> Mark {
        Mark {
            shape,
            style: Style {
                rgb: rgb(255, 45, 45),
                w,
                font: 30,
            },
        }
    }

    #[test]
    fn a_mark_is_grabbable_where_a_user_would_aim() {
        // 实心块：块内算、块外不算，右边界是开区间（与画出来的像素一致）
        let block = mk(Shape::Block(20, 20, 100, 80), 3);
        assert!(mark_hit(&block, 60, 60));
        assert!(!mark_hit(&block, 120, 60), "右边界不该算块内");
        assert!(mark_hit(&block, 119, 99));
        // 空心框：整框包围盒都认（挑那条边太难），粗笔再放宽容差
        let rect = mk(Shape::Rect(0, 0, 50, 50), 7);
        assert!(mark_hit(&rect, 3, 25));
        assert!(mark_hit(&rect, 25, 25), "框内也认：这样才搬得动");
        // 箭头与画笔：按走过点的包围盒
        let arrow = mk(Shape::Arrow(10, 10, 90, 50), 3);
        assert!(mark_hit(&arrow, 12, 12));
        assert!(!mark_hit(&arrow, 200, 200));
        // 箭头头部两翼画在线段包围盒之外（水平箭头 y=100±6 的翼尖），点翼线也要能选中
        let horizontal = mk(Shape::Arrow(20, 100, 120, 100), 3);
        assert!(
            mark_hit(&horizontal, 109, 95),
            "箭头头右翼在线段包围盒 y=[96,104] 之外，必须仍在命中区内"
        );
        assert!(mark_hit(&horizontal, 109, 105), "箭头头左翼同理");
        let pen = mk(Shape::Pen(vec![(5, 5), (50, 40)]), 3);
        assert!(mark_hit(&pen, 5, 5) && mark_hit(&pen, 50, 40) && !mark_hit(&pen, 300, 300));
        assert!(
            !mark_hit(&mk(Shape::Pen(vec![]), 3), 0, 0),
            "空折线不该被选中"
        );
        // 文字：空串也要占一个字号宽，否则永远选不中
        assert!(mark_hit(&mk(Shape::Text(10, 10, String::new()), 3), 20, 20));
        let txt = mk(Shape::Text(10, 10, "四个字".to_string()), 3);
        assert_eq!(mark_bbox(&txt), Some((10, 10, 100, 40)));
        assert!(!mark_hit(&txt, 200, 20));
    }

    #[test]
    fn the_topmost_mark_wins_and_move_shifts_every_point() {
        let marks = vec![
            mk(Shape::Block(0, 0, 100, 100), 3),
            mk(Shape::Block(20, 20, 40, 40), 3),
        ];
        // 后画的盖在上面 ⇒ 压着小块时该选中后者；小块之外仍归大块
        assert_eq!(topmost_hit(&marks, 30, 30), Some(1));
        assert_eq!(topmost_hit(&marks, 5, 5), Some(0));
        assert_eq!(topmost_hit(&marks, 500, 500), None);

        let mut pen = mk(Shape::Pen(vec![(1, 2), (3, 4)]), 3);
        move_mark(&mut pen, 10, -2, 100, 100);
        assert_eq!(mark_bbox(&pen), Some((11, 0, 13, 2)));
        let mut txt = mk(Shape::Text(5, 5, "x".to_string()), 3);
        move_mark(&mut txt, 2, 3, 100, 100);
        assert_eq!(mark_bbox(&txt), Some((7, 8, 37, 38)));

        let mut block = mk(Shape::Block(20, 20, 100, 100), 3);
        move_mark(&mut block, 500, 500, 400, 260);
        assert_eq!(mark_bbox(&block), Some((300, 160, 400, 260)));
        move_mark(&mut block, -500, -500, 400, 260);
        assert_eq!(mark_bbox(&block), Some((0, 0, 100, 100)));
    }

    #[test]
    fn a_text_edit_at_the_right_and_bottom_edges_stays_inside_the_selection() {
        let (rect, max_units) = text_edit_box((0, 0, 400, 260), (399, 259), 30);
        let (x, y, w, h) = rect;
        assert!(
            x >= 0 && y >= 0 && x + w <= 400 && y + h <= 260,
            "实得 {rect:?}"
        );
        assert_eq!((x + w, y + h), (400, 260), "贴边输入框应整体移回选区");
        assert_eq!(
            max_units, 8,
            "框被移回 x=160 后，从框左缘到右缘只剩 240px，30px 字号只能放 8 个 UTF-16 单元；\
             旧口径按整个选区宽 400/30=13，落字会从 160 画到 550 被裁掉右侧"
        );
    }

    /// 文字标注的落点是**挪回后的输入框左上角**，可用空间只从那里到选区右/下边缘。
    /// 旧实现用整个选区宽限制/定字号：靠右写的 30 个字保存时约 28 个字被 DIB 裁掉；
    /// bbox 却按全宽记，再选中拖动就整段跳到左边。
    #[test]
    fn text_annotations_fit_from_their_anchor_to_the_selection_edge() {
        let sel = (0, 0, 1000, 600);
        // 审计场景：点击 (900,100)，输入框向左贴到右缘 x=760，宽 240。
        let (rect, max_units) = text_edit_box(sel, (900, 100), 30);
        assert_eq!((rect, max_units), ((760, 100, 240, 38), 8));
        let at = (rect.0 - sel.0, rect.1 - sel.1);
        let font = fit_text_font(at, max_units, 30, 1000, 600).expect("8 个字应放得下");
        assert_eq!(font, 30);
        let mut m = Mark {
            shape: Shape::Text(at.0, at.1, "字".repeat(max_units)),
            style: Style { rgb: 0, w: 3, font },
        };
        assert_eq!(
            mark_bbox(&m),
            Some((760, 100, 1000, 130)),
            "8 个 30px 字从 x=760 起正好到选区右缘，b=130 在选区内"
        );
        // 已贴右缘：向右拖应原地不动（旧 bbox 宽 2700 会夹到 next_x=100，整段跳左）。
        move_mark(&mut m, 10, 0, 1000, 600);
        assert!(
            matches!(m.shape, Shape::Text(760, 100, _)),
            "贴右缘的文字被向右拖时不许跳到左边: {:?}",
            m.shape
        );

        // 框没挪（点击 600，600+240≤1000）时，仍只能从 x=600 到 1000 用 400px。
        let (rect2, max2) = text_edit_box(sel, (600, 100), 30);
        assert_eq!((rect2, max2), ((600, 100, 240, 38), 13));
        let font2 = fit_text_font((600, 100), 14, 30, 1000, 600).expect("14 个字应缩字号放下");
        assert_eq!(
            font2, 28,
            "从落点到右缘 400px / 14 单元向下取整为 28px 字号"
        );
        for units in 1..=40usize {
            if let Some(f) = fit_text_font((600, 100), units, 30, 1000, 600) {
                assert!(
                    600 + units as i32 * f <= 1000,
                    "{units} 字 × {f}px 超出选区右缘"
                );
                assert!(100 + f <= 600, "字号 {f} 超出选区下缘");
            }
        }

        // 字号被其它入口调大/调小后的边界：高度、整数除法、越界、尾部为 0。
        assert_eq!(fit_text_font((760, 100), 20, 30, 1000, 600), Some(12));
        assert_eq!(fit_text_font((0, 590), 1, 30, 1000, 600), Some(10));
        assert_eq!(fit_text_font((760, 100), 241, 30, 1000, 600), None);
        assert_eq!(fit_text_font((1000, 100), 1, 30, 1000, 600), None);
        assert_eq!(fit_text_font((0, 600), 1, 30, 1000, 600), None);
        assert_eq!(fit_text_font((0, 0), 0, 30, 1000, 600), None);

        // 接线：finish 必须用同一把剩余空间尺子，text_edit_box 的输入上限也按挪后位置算。
        let overlay = include_str!("snip/overlay.rs").replace("\r\n", "\n");
        let finish = &overlay[overlay
            .find("pub(super) unsafe fn finish_text_edit(")
            .expect("finish_text_edit 不见了")..];
        let finish = &finish[..finish
            .find("pub(super) unsafe fn discard_text_edit_before_reselect")
            .expect("finish 收尾不见了")];
        let code: String = finish
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            code.contains("fit_text_font(at, units, ui(s.font), sel_w, sel_h)"),
            "finish_text_edit 没用剩余空间定字号：落字可能超出选区被保存时裁掉"
        );
        assert!(
            !code.contains("sel_w / units"),
            "finish_text_edit 又按整个选区宽把字号缩回能画到选区外的值"
        );
        let edit_box = &overlay[overlay
            .find("pub(super) fn text_edit_box(")
            .expect("text_edit_box 不见了")..];
        let box_body = &edit_box[..edit_box
            .find("pub(super) unsafe fn open_text_edit(")
            .expect("text_edit_box 收尾不见了")];
        assert!(
            box_body.contains("(sr - x).max(1) / font"),
            "text_edit_box 的 max_units 没按挪后的框左缘到选区右缘算"
        );
    }

    #[test]
    fn a_selected_mark_can_be_reshaped_from_its_four_corners() {
        let mut m = mk(Shape::Block(20, 20, 100, 100), 3);
        assert_eq!(
            endpoint_points(&m),
            Some([(20, 20), (120, 20), (120, 120), (20, 120)])
        );
        assert_eq!(hit_endpoint(&m, 120, 120), Some(2));
        assert_eq!(hit_endpoint(&m, 21, 21), Some(0));
        assert_eq!(hit_endpoint(&m, 70, 70), None, "块中间不是角：那里是搬动");
        // 右下角拖出去
        resize_mark(&mut m, 2, 160, 140);
        assert_eq!(mark_bbox(&m), Some((20, 20, 160, 140)));
        // 左上角拖过右下角 ⇒ 折回来：宽高不许变负（负宽高就是裁出 0 像素那一类错）
        resize_mark(&mut m, 0, 300, 300);
        assert_eq!(mark_bbox(&m), Some((160, 140, 300, 300)));
        // 箭头：前两槽（0/1）是起点、后两槽（2/3）是终点
        let mut a = mk(Shape::Arrow(10, 10, 90, 90), 3);
        assert_eq!(
            endpoint_points(&a),
            Some([(10, 10), (10, 10), (90, 90), (90, 90)]),
            "箭头手柄要落在真实起终点上，不是包围盒四角"
        );
        resize_mark(&mut a, 0, 5, 6);
        resize_mark(&mut a, 2, 7, 8);
        assert_eq!(
            endpoint_points(&a),
            Some([(5, 6), (5, 6), (7, 8), (7, 8)]),
            "改手柄仍要落在箭头的真实起终点上"
        );
        // 画笔改首尾点（中间的点不动：拖角改折线本来就该是两头）
        let mut p = mk(Shape::Pen(vec![(1, 1), (5, 5), (9, 9)]), 3);
        resize_mark(&mut p, 0, 0, 3);
        resize_mark(&mut p, 3, 12, 12);
        assert_eq!(mark_bbox(&p), Some((0, 3, 12, 12)));
        // 文字没有角：它跟字号走
        assert_eq!(
            endpoint_points(&mk(Shape::Text(1, 1, "字".to_string()), 3)),
            None
        );
    }

    /// 箭头的两翼也属于这一笔的可移动范围：`mark_bbox` 只取两个端点时，
    /// `move_mark` 以为箭头没有高度，把它顶到选区上/下边缘，翼尖就被裁掉。
    #[test]
    fn moving_an_arrow_keeps_its_head_wings_inside_the_selection() {
        let mut a = mk(Shape::Arrow(0, 40, 80, 40), 3);
        let (_, t, _, b) = mark_bbox(&a).expect("箭头应有包围盒");
        assert!(
            t < 40 && b > 40,
            "水平箭头的两翼伸出线段上下，包围盒只取端点会漏掉它们: t={t} b={b}"
        );

        move_mark(&mut a, 0, -100, 200, 200);
        let (_, t2, _, b2) = mark_bbox(&a).expect("箭头应有包围盒");
        assert_eq!(t2, 0, "应贴着选区上边缘，而不是让翼尖越界");
        assert!(b2 <= 200);
        match &a.shape {
            Shape::Arrow(_, y0, _, y1) => assert!(
                *y0 > 0 && *y1 > 0,
                "端点被顶到 y=0 时翼尖会在选区外被裁掉: ({y0},{y1})"
            ),
            _ => unreachable!(),
        }

        move_mark(&mut a, 0, 1000, 200, 200);
        let (_, t3, _, b3) = mark_bbox(&a).expect("箭头应有包围盒");
        assert_eq!(b3, 200, "应贴着选区下边缘");
        assert!(t3 >= 0);
        match &a.shape {
            Shape::Arrow(_, y0, _, y1) => assert!(
                *y0 < 200 && *y1 < 200,
                "端点被顶到 y=200 时翼尖会在选区外被裁掉: ({y0},{y1})"
            ),
            _ => unreachable!(),
        }
    }

    /// 逆向箭头与斜画笔：手柄必须落在真实端点（起/终、首/尾）上，拖哪个端只改哪个端。
    ///
    /// 旧 `endpoint_points` 对 Arrow/Pen 一律拿包围盒四角：逆方向箭头 (300,300)→(100,100)
    /// 的箭头头在终点，拖头（idx0）却改 `x0,y0` 把尾带走、头钉在原地；斜画笔的白方块画在
    /// 不在笔迹上的包围盒角上，拖一下就把首/尾跳到角上，整条折线变形。
    #[test]
    fn reverse_arrows_and_sloped_pens_have_their_handles_on_the_real_endpoints() {
        // 逆向箭头：起点=尾 (300,300)、终点=箭头头 (100,100)。
        let mut back = mk(Shape::Arrow(300, 300, 100, 100), 3);
        assert_eq!(
            endpoint_points(&back),
            Some([(300, 300), (300, 300), (100, 100), (100, 100)]),
            "箭头手柄是真实起点与终点"
        );
        assert_eq!(hit_endpoint(&back, 300, 300), Some(0), "尾上的手柄");
        assert_eq!(hit_endpoint(&back, 100, 100), Some(2), "箭头头上的手柄");
        assert_eq!(
            hit_endpoint(&back, 300, 100),
            None,
            "包围盒另外两个角不是手柄，不许在那里改端点"
        );
        // 拖箭头头（终点）：只动终点；尾保持 (300,300)。
        resize_mark(&mut back, 2, 80, 70);
        match &back.shape {
            Shape::Arrow(x0, y0, x1, y1) => assert_eq!((*x0, *y0, *x1, *y1), (300, 300, 80, 70)),
            other => panic!("应仍是箭头: {other:?}"),
        }
        // 拖尾（起点）：只动起点；箭头头保持 (80,70)。
        resize_mark(&mut back, 0, 310, 320);
        match &back.shape {
            Shape::Arrow(x0, y0, x1, y1) => assert_eq!((*x0, *y0, *x1, *y1), (310, 320, 80, 70)),
            other => panic!("应仍是箭头: {other:?}"),
        }

        // 左下→右上的斜画笔：首点在左下 (10,90)、尾点在右上 (90,10)。
        let mut pen = mk(Shape::Pen(vec![(10, 90), (50, 50), (90, 10)]), 3);
        assert_eq!(
            endpoint_points(&pen),
            Some([(10, 90), (10, 90), (90, 10), (90, 10)]),
            "画笔手柄是真实的首点与尾点"
        );
        assert_eq!(
            hit_endpoint(&pen, 10, 10),
            None,
            "包围盒左上角不在笔迹上，不该有手柄"
        );
        assert_eq!(hit_endpoint(&pen, 10, 90), Some(0), "首点手柄");
        assert_eq!(hit_endpoint(&pen, 90, 10), Some(2), "尾点手柄");
        // 拖尾点只改尾、拖首点只改首，中间折点不动。
        resize_mark(&mut pen, 2, 100, 20);
        resize_mark(&mut pen, 1, 5, 80);
        match &pen.shape {
            Shape::Pen(pts) => assert_eq!(pts, &vec![(5, 80), (50, 50), (100, 20)]),
            other => panic!("应仍是画笔: {other:?}"),
        }
    }

    #[test]
    fn the_overlay_waits_for_the_nearer_of_the_two_clocks() {
        // 两条都还剩：等更近的那一段。只按闲置算的话，"绝对上限"那条腿会一直看不见，
        // 手一直放着鼠标动的人就能把覆盖层挂下去。
        assert_eq!(snip_tick(179_000, 599_000), SnipTick::Wait(179_000));
        assert_eq!(snip_tick(120_000, 60_000), SnipTick::Wait(60_000));
        // 闲置到点但绝对上限还没到：退（这才是"没人碰它"那一条）
        assert_eq!(snip_tick(0, 400_000), SnipTick::Idle);
        // 人一直在动（闲置还剩很多）但绝对上限到点：照样退，而且要按 Absolute 报，
        // 日志里那句"三分钟没动"在这种情况下就是假话。
        assert_eq!(snip_tick(170_000, 0), SnipTick::Absolute);
        // 两条同时到点：按绝对算，别把"挂到顶了"念成"没动"
        assert_eq!(snip_tick(-1, -1), SnipTick::Absolute);
        // 负数但绝对还早 ⇒ 闲置到点
        assert_eq!(snip_tick(-5, 30_000), SnipTick::Idle);
    }

    #[test]
    fn the_two_clocks_keep_their_documented_relationship() {
        // 与旧 Webview 版同一对数：标注最多 10 分钟、松手即存最多 60 秒
        assert_eq!(snip_ceiling_ms(true), 600_000);
        assert_eq!(snip_ceiling_ms(false), 60_000);
        // 标注的上限必须比闲置闸大：否则"动一下续表"根本没有意义，绝对闸先落下就等于没有续表
        assert!(snip_ceiling_ms(true) > SNIP_TIMEOUT_MS as u64);
        // 快速那条必须比闲置小 ⇒ 第一枪就该是它（start() 挂的是两者里更近的那段）
        assert!(snip_ceiling_ms(false) < SNIP_TIMEOUT_MS as u64);
    }

    #[test]
    fn a_failed_save_keeps_the_overlay_and_says_why() {
        let disk = Err("磁盘满了".to_string());
        let clip = Err("打开剪贴板失败".to_string());
        assert_eq!(commit_verdict(Ok(()), Ok(())), Verdict::Done);
        // 没存上 ⇒ 覆盖层必须留着，而且原因不许被话术吞掉（原来这里成败都关窗）
        match commit_verdict(disk, Ok(())) {
            Verdict::Stay(m) => {
                assert!(m.contains("磁盘满了"), "原因没写进屏上那句：{m}");
                assert!(m.contains("Enter"), "要告诉他怎么再试：{m}");
            }
            Verdict::Done => panic!("没存盘却判定可以关窗：这张图就真没了"),
        }
        // 两件都没成 ⇒ 说的是"没存盘"那一半，它才决定这张图到底留下没有
        match commit_verdict(Err("磁盘满了".to_string()), clip) {
            Verdict::Stay(m) => {
                assert!(m.contains("没存盘") && m.contains("磁盘满了"), "{m}");
            }
            Verdict::Done => panic!("两个都没成还判 Done"),
        }
        // 只丢剪贴板 ⇒ 文件已在，话要说成"已存盘但…"，否则他会以为整张没截上而重按
        match commit_verdict(Ok(()), Err("打开剪贴板失败".to_string())) {
            Verdict::Stay(m) => {
                assert!(m.contains("已存盘") && m.contains("打开剪贴板失败"), "{m}");
            }
            Verdict::Done => panic!("剪贴板没成却一声不吭"),
        }
    }

    #[test]
    fn a_release_decides_between_commit_window_pick_and_cancel() {
        // 两边都刚好 `MIN_DRAG`：算框住了
        assert_eq!(
            release_outcome((0, 0, MIN_DRAG, MIN_DRAG), None),
            Release::Commit
        );
        // 差一个像素就不算：这时"随手一按"要走点选那一条，而不是取消
        assert_eq!(
            release_outcome((0, 0, MIN_DRAG - 1, 900), None),
            Release::Cancel
        );
        assert_eq!(
            release_outcome((0, 0, 900, MIN_DRAG - 1), None),
            Release::Cancel
        );
        // 没拖够但压着一个窗口 ⇒ 截那个窗口（旧版同一手势语义）
        assert_eq!(
            release_outcome((5, 5, 6, 6), Some((10, 10, 200, 150))),
            Release::PickWindow((10, 10, 200, 150))
        );
        // 拖够了就不再看点：出图优先。否则人拖完框手一抖压到别的窗口，选区会被换掉
        assert_eq!(
            release_outcome((0, 0, 400, 300), Some((10, 10, 200, 150))),
            Release::Commit
        );
    }

    #[test]
    fn the_receipt_names_the_file_the_size_and_every_destination() {
        let plain = snip_receipt("snip_20261028_120000_300x200.png", 300, 200, false);
        assert!(
            plain.contains("snip_20261028_120000_300x200.png"),
            "文件名得原样在里面：{plain}"
        );
        assert!(plain.contains("300x200"), "尺寸得说出来：{plain}");
        assert!(plain.contains("剪贴板"), "进了剪贴板这件事要说：{plain}");
        assert!(!plain.contains("钉"), "没钉就别声称钉了：{plain}");
        let pin = snip_receipt("snip_a.png", 10, 20, true);
        assert!(pin.contains("钉在桌面"), "贴图那条要说全：{pin}");
        assert!(pin.contains("剪贴板"), "贴图这条其实也上了剪贴板：{pin}");
        assert_ne!(plain, pin, "两句一模一样，等于没说");
    }

    /// 贴图那一条按"三件事各自成没成"说话，而不是只看文件落没落。
    ///
    /// 病状是 `commit_verdict` 上面那段自己写着要防的那件事：只丢剪贴板时屏上说
    /// 「同时复制到剪贴板」，人到聊天框里粘出来是空的，而覆盖层已经退了、重试那一按也没了。
    /// 反过来的那一半同样要说：文件没落时从前一句都不说（`saved` 是 None 就跳过回执）。
    ///
    /// 五条腿：三件都成＝沿用既有那句（不另发明一套话）；只丢剪贴板＝**不许**出现成功那半句、
    /// 要点名原因、文件那一半照旧在；只丢文件＝不许说"已存"也不许说复制上了；
    /// 两件都丢＝两条原因都在，不许后者顶掉前者；最后一条兜底＝什么都问不出时不许编一句成。
    #[test]
    fn the_pin_receipt_names_each_destination_that_actually_took() {
        // 三件都成
        let all_ok = pin_receipt(Some("snip_a.png"), None, None, None, 300, 200);
        assert_eq!(
            all_ok,
            snip_receipt("snip_a.png", 300, 200, true),
            "都成时就用既有那句话，不另发明一套写法：{all_ok}"
        );

        // 文件成了、剪贴板没进 —— 这一支从前照样念「同时复制到剪贴板」
        let clip_bad = pin_receipt(
            Some("snip_a.png"),
            None,
            Some("打开剪贴板失败：占用"),
            None,
            300,
            200,
        );
        assert!(
            !clip_bad.contains("同时复制到剪贴板"),
            "没进去就不许念那句成功话：{clip_bad}"
        );
        assert!(
            clip_bad.contains("剪贴板没成")
                && clip_bad.contains("打开剪贴板失败：占用")
                && clip_bad.contains("snip_a.png"),
            "要点名哪一处没成、为什么，文件那一半照常说: {clip_bad}"
        );

        // 文件没落（`saved` 是 None）—— 从前这一支连回执都不发
        let save_bad = pin_receipt(None, Some("写盘失败：只读"), None, None, 300, 200);
        assert!(
            save_bad.contains("图没存下来") && save_bad.contains("写盘失败：只读"),
            "文件没落必须当场说，附上原因: {save_bad}"
        );
        assert!(
            !save_bad.contains("已存") && !save_bad.contains("复制到剪贴板"),
            "既没说成的文件，也不能顺口说复制上了: {save_bad}"
        );
        assert!(
            save_bad.contains("钉在桌面"),
            "钉成了这件事是真的，别一起抹掉: {save_bad}"
        );

        // 两件都没成：两条原因都要在
        let both_bad = pin_receipt(
            None,
            Some("写盘失败：盘满"),
            Some("剪贴板被占"),
            None,
            300,
            200,
        );
        assert!(
            both_bad.contains("盘满") && both_bad.contains("剪贴板被占"),
            "两样都没成时不许后者顶掉前者: {both_bad}"
        );

        // 贴图那一步没成（十二张上限 / 建窗失败）：连"钉在桌面"都不许念
        let pin_bad = pin_receipt(
            Some("snip_a.png"),
            None,
            None,
            Some("贴图最多同时钉 12 张"),
            300,
            200,
        );
        assert!(
            !pin_bad.contains("钉在桌面"),
            "一张都没钉上时不许念成功的半句：{pin_bad}"
        );
        assert!(
            pin_bad.contains("没钉到桌面上")
                && pin_bad.contains("贴图最多同时钉 12 张")
                && pin_bad.contains("snip_a.png"),
            "要点名贴图没成、为什么，文件那一半照旧在: {pin_bad}"
        );
        let nothing = pin_receipt(
            None,
            Some("写盘失败：盘满"),
            Some("剪贴板被占"),
            Some("建贴图窗口失败"),
            300,
            200,
        );
        assert!(
            nothing.contains("盘满")
                && nothing.contains("剪贴板被占")
                && nothing.contains("建贴图窗口失败"),
            "三件都没成时三条原因都要在: {nothing}"
        );
        assert!(
            !nothing.contains("钉在桌面"),
            "三件都没成还念钉上了: {nothing}"
        );

        // 兜底支（正常走不到）：问不出来就不许编一句成
        let odd = pin_receipt(None, None, Some("剪贴板被占"), None, 300, 200);
        assert!(
            !odd.contains("已存") && !odd.contains("同时复制"),
            "没有文件名就没有'已存'可说: {odd}"
        );

        // 接线腿：贴图那一支确实改吃这个函数，旧的"只看 saved"写法必须为零
        let src = prod_src();
        let cut = src.len();
        let flat: String = src[..cut]
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .flat_map(|l| l.chars())
            .filter(|c| !c.is_whitespace())
            .collect();
        assert_eq!(
            flat.matches("pin_receipt(saved.as_deref()").count(),
            1,
            "贴图那一支没接上按去处分档的回执，实得 {}",
            flat.matches("pin_receipt(saved.as_deref()").count()
        );
        assert_eq!(
            flat.matches("ifletSomenamedsaved{cratenotesnipresult")
                .count(),
            0,
            "贴图那一支又回到「文件落了就说全成」：剪贴板没进去时屏上会念一句假话"
        );
        assert_eq!(
            flat.matches("open_pin(buf,w,h,origin.0+sel.0,origin.1+sel.1).err()")
                .count(),
            1,
            "open_pin 的结局又被丢掉了：到十二张上限时桌面上没有，屏上却说「钉在桌面上」"
        );
    }

    #[test]
    fn an_empty_click_on_a_mark_does_not_consume_an_undo_step() {
        let mut s = default_state();
        s.marks.push(mk(Shape::Block(20, 20, 40, 40), 3));
        // 按下"搬这一笔"：此刻还什么都不该存
        s.undo_pending = true;
        s.selected = Some(0);
        assert!(s.undo_stack.is_empty(), "按下就把撤销栈推了一层");
        // 原样松开
        s.undo_pending = false;
        s.drag = None;
        assert!(s.undo_stack.is_empty(), "一次空点击吃掉了一步撤销");
        // 再按一次并真拖动：第一次改动才存，之后同一次拖动不再存
        s.undo_pending = true;
        push_undo_if_pending(&mut s);
        assert_eq!(s.undo_stack.len(), 1, "真改动了却没存快照");
        push_undo_if_pending(&mut s);
        push_undo_if_pending(&mut s);
        assert_eq!(
            s.undo_stack.len(),
            1,
            "一次拖动该是一步撤销，不是每像素一步"
        );
    }

    /// 撤销/重做的每一步都是一整场标注的克隆，而一场画多少笔没有上界 ⇒ 步数必须有上限，
    /// 且钳掉的是**最早**那几步：用户能撤销的是刚才这一段，不是开场那一笔。
    #[test]
    fn the_undo_history_keeps_the_recent_steps_and_drops_the_oldest() {
        let mut stack: Vec<Vec<Mark>> = Vec::new();
        // 第 i 步的快照里有 i 笔：拿笔数当身份证，才看得出留下的到底是哪几步
        for i in 0..(UNDO_STEPS_MAX + 10) {
            push_history_snapshot(&mut stack, vec![mk(Shape::Block(0, 0, 8, 8), 3); i]);
        }
        assert_eq!(
            stack.len(),
            UNDO_STEPS_MAX,
            "钳不住就是每笔多一份越来越大的快照，常驻到这一场结束"
        );
        assert_eq!(
            stack.first().map(|m| m.len()),
            Some(10),
            "该从栈底挤：先没的是最早的那十步"
        );
        assert_eq!(
            stack.last().map(|m| m.len()),
            Some(UNDO_STEPS_MAX + 9),
            "最近这一步必须在"
        );
    }

    /// 接线守卫：四处写历史的地方都得走这把钳子（纯函数绿不代表调用方用了它）。
    #[test]
    fn every_history_write_goes_through_the_clamp() {
        let src = prod_src();
        let cut = src.len();
        let flat: String = src[..cut].chars().filter(|c| !c.is_whitespace()).collect();
        let n = flat.matches("push_history_snapshot(&mut").count();
        assert_eq!(
            n, 4,
            "撤销/重做一共四处写入要钳步数（两处压撤销、一处压重做、一处压回撤销），实际 {n}"
        );
        assert!(
            !flat.contains("s.undo_stack.push(") && !flat.contains("s.redo_stack.push("),
            "还有一处直接 push 绕过了上限"
        );
    }

    #[test]
    fn keys_are_decided_before_any_window_work() {
        // 未定选区：只有 Esc 有用，其它键不许"提交一个空选区"
        assert_eq!(key_action(0x1B, false, false, false), KeyAct::Cancel);
        assert_eq!(key_action(0x0D, false, false, false), KeyAct::Nothing);
        assert_eq!(key_action(0x50, false, false, false), KeyAct::Nothing);
        assert_eq!(key_action(0x27, false, false, false), KeyAct::Nothing);
        // 选区已定：Enter/P/Ctrl+S 三条出图路，Esc 放弃
        assert_eq!(key_action(0x0D, false, false, true), KeyAct::Commit);
        assert_eq!(key_action(0x53, true, false, true), KeyAct::Commit);
        // 光按 S（没 Ctrl）不是"保存"：在选区里打字时会误交
        assert_eq!(key_action(0x53, false, false, true), KeyAct::Nothing);
        assert_eq!(key_action(0x50, false, false, true), KeyAct::Pin);
        // 撤销：Backspace、Ctrl+Z；重做：Ctrl+Y、Ctrl+Shift+Z（Windows 上常见的第二套重做手势）
        assert_eq!(key_action(0x08, false, false, true), KeyAct::Undo);
        assert_eq!(key_action(0x5A, true, false, true), KeyAct::Undo);
        assert_eq!(key_action(0x5A, false, false, true), KeyAct::Nothing);
        assert_eq!(key_action(0x59, true, false, true), KeyAct::Redo);
        assert_eq!(key_action(0x5A, true, true, true), KeyAct::Redo);
        assert_eq!(
            key_action(0x5A, true, true, false),
            KeyAct::Redo,
            "未定选区时重做与 Ctrl+Y 同口径，不凭空依赖 in_adjust"
        );
        // Delete = 删选中的那一笔（没选中时 on_key 自己不动作）
        assert_eq!(key_action(0x2E, false, false, true), KeyAct::DeleteSelected);
        // 方向键：搬 1 像素，Shift 改大小
        assert_eq!(
            key_action(0x25, false, false, true),
            KeyAct::Nudge(-1, 0, false)
        );
        assert_eq!(
            key_action(0x28, false, true, true),
            KeyAct::Nudge(0, 1, true)
        );
    }

    /// 拖动只认左键：覆盖层没有 CANCELMODE/CAPTURECHANGED 那一支，Alt+Tab、别的程序
    /// 抢走捕获、或在窗外面松开之后，`WM_MOUSEMOVE` 照样会进来。不结束拖动的话，
    /// 选区与标注会跟着一个已经松开的指针继续变形（再移回来时框像被"粘住"）。
    #[test]
    fn a_drag_ends_as_soon_as_the_left_button_is_up() {
        assert_eq!(drag_without_button(Some((Drag::New, 0, 0)), false), None);
        assert_eq!(
            drag_without_button(Some((Drag::Mark, 10, 20)), false),
            None,
            "标注笔也一样：松手之后不该继续画"
        );
        assert_eq!(
            drag_without_button(Some((Drag::Handle(3), 5, 6)), true),
            Some((Drag::Handle(3), 5, 6)),
            "按着的时候不许被误判成松手"
        );
        assert_eq!(drag_without_button(None, true), None);
        assert_eq!(drag_without_button(None, false), None);

        // 接线腿：WM_MOUSEMOVE 必须真的把 wParam 的 MK_LBUTTON 位交给这条判据。
        let src = prod_src();
        let cut = src.len();
        let flat: String = src[..cut].chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            flat.contains("apply_drag_without_button(&muts,lbutton)"),
            "拖动结束那条判据没接在 WM_MOUSEMOVE 上：松手后的移动会继续改选区"
        );
        assert!(
            flat.contains("letlbutton=(w.0&0x0001)!=0;"),
            "MK_LBUTTON 不再是拖动那一支的唯一凭据"
        );
    }

    /// 标注里拖新选区拖到一半捕获被抢/左键信息丢了：必须退回原选区与原标注，
    /// 不能停在 Select 让旧标注按新选区原点错位显示。
    #[test]
    fn losing_the_button_mid_reselect_restores_the_old_adjust_selection() {
        let old = (100, 100, 300, 260);
        let grown = (40, 60, 600, 420);
        let mut s = default_state();
        s.phase = Phase::Select;
        s.sel = grown;
        s.marks.push(Mark {
            shape: Shape::Rect(5, 5, 20, 20),
            style: Style {
                rgb: 0,
                w: 2,
                font: 14,
            },
        });
        s.drag = Some((Drag::New, 60, 70));
        s.reselect_from = Some(old);
        assert!(apply_drag_without_button(&mut s, false));
        assert_eq!(s.phase, Phase::Adjust, "捕获丢了还停在 Select");
        assert_eq!(s.sel, old, "选区没退回重选前，标注会整体错位");
        assert_eq!(s.marks.len(), 1, "退回原选区不该丢已经画好的标注");
        assert_eq!(s.drag, None);
        assert_eq!(s.reselect_from, None, "回滚标记必须收掉");

        // 按着左键时不能误回滚。
        s.phase = Phase::Select;
        s.sel = grown;
        s.drag = Some((Drag::New, 60, 70));
        s.reselect_from = Some(old);
        assert!(!apply_drag_without_button(&mut s, true));
        assert_eq!(s.sel, grown);
        assert_eq!(s.reselect_from, Some(old));

        let src = prod_src();
        let flat: String = src.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            flat.contains("s.reselect_from=Some(prev_sel);"),
            "升级成新选区时没记下旧选区，丢失捕获时就无法退回"
        );
        assert!(flat.contains("start_annotate_for_selection(&muts);"));
    }

    /// 新选区确认后旧失败回执必须消失：红字留在新区上会让人以为这次也失败了。
    #[test]
    fn a_new_selection_clears_the_previous_failure_notice() {
        let mut s = default_state();
        s.phase = Phase::Select;
        s.sel = (200, 200, 500, 500);
        s.notice = Some("没存盘：磁盘满了".to_string());
        s.drag = Some((Drag::New, 1, 2));
        s.marks.push(Mark {
            shape: Shape::Rect(0, 0, 10, 10),
            style: Style {
                rgb: 0,
                w: 1,
                font: 12,
            },
        });
        s.reselect_from = Some((1, 2, 3, 4));
        start_annotate_for_selection(&mut s);
        assert_eq!(s.phase, Phase::Adjust);
        assert_eq!(s.notice, None, "上一笔的失败提示还挂在新选区上");
        assert!(s.marks.is_empty());
        assert_eq!(s.drag, None);
        assert_eq!(s.reselect_from, None);
    }

    /// 标注阶段点选区外：没拖够只是点击（不许清标注），拖够才升成重新框选。
    #[test]
    fn a_stray_click_does_not_promote_to_a_new_selection() {
        assert!(!pending_new_should_promote(100, 100, 100, 100));
        assert!(
            !pending_new_should_promote(100, 100, 100 + MIN_DRAG - 1, 100),
            "差一像素就清掉标注，等于把误点做成了重新框选"
        );
        assert!(
            !pending_new_should_promote(100, 100, 100 + MIN_DRAG, 100),
            "只朝一个方向拖：松手时框不住（release_outcome 要两轴都过），不该升级"
        );
        assert!(pending_new_should_promote(
            100,
            100,
            100 + MIN_DRAG,
            100 + MIN_DRAG
        ));
        // 方向无关：负向同样按绝对值判
        assert!(pending_new_should_promote(
            100,
            100,
            100 - MIN_DRAG,
            100 - MIN_DRAG
        ));
    }

    /// 开层失败的三条路（虚拟屏、冻结、建窗）都要给状态行回执：覆盖层没起来时
    /// 只在日志里说一句，按热键的人看到的只是"这个键没反应"。
    #[test]
    fn every_way_the_overlay_can_fail_to_open_says_something_on_screen() {
        let src = prod_src();
        let cut = src.len();
        let flat: String = src[..cut].chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(
            flat.matches("note_snip_result(owner,").count(),
            3,
            "开层失败的回执少了一条：虚拟屏/冻结/建窗三处各要一句"
        );
    }

    /// 快速出图失败后必须整场切成标注场：`annotate` 少改一次，下一个选区会松手即存，
    /// 并把此前画的几笔按新原点烘进去（框对、笔错位）。
    #[test]
    fn a_failed_quick_commit_turns_the_session_into_annotate() {
        let mut s = default_state();
        s.annotate = false;
        s.phase = Phase::Select;
        s.ceiling_ms = snip_ceiling_ms(false);
        s.drag = Some((Drag::New, 1, 2));
        demote_quick_to_annotate(&mut s);
        assert_eq!(s.phase, Phase::Adjust);
        assert!(s.annotate, "还按快速那套走：下一个选区松手即存");
        assert_eq!(s.drag, None, "旧拖动必须断掉");
        assert_eq!(
            s.ceiling_ms,
            snip_ceiling_ms(true),
            "自退上限要跟着换成标注那档"
        );
        assert!(snip_ceiling_ms(true) > snip_ceiling_ms(false));

        let src = prod_src();
        let cut = src.len();
        let flat: String = src[..cut].chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(
            flat.matches("demote_quick_to_annotate(&muts)").count(),
            1,
            "快速失败那一支没接上整场切换"
        );
    }

    /// 并贴图这一场失败后必须退回标注场，而且 **pin 位要复位**：不复位的话用户下一个选区
    /// 松手又会直接去贴图——而那正是刚失败的那条路。
    #[test]
    fn a_failed_pin_commit_clears_pin_and_demotes_to_annotate() {
        let mut s = default_state();
        s.annotate = false;
        s.pin = true;
        s.phase = Phase::Select;
        s.ceiling_ms = snip_ceiling_ms(false);
        s.drag = Some((Drag::New, 1, 2));
        demote_quick_to_annotate(&mut s);
        assert!(!s.pin, "pin 位没复位：下一次框选会又直接去贴图");
        assert!(s.annotate, "退回后仍按快速那套走");
        assert_eq!(s.phase, Phase::Adjust);
        assert_eq!(
            s.ceiling_ms, 600_000,
            "退回后自退上限要换成标注那档（10 分钟）"
        );
    }

    /// 源码守卫：pin 场在 `finish_selection` 里走的就是贴图出口（`commit_and_close(hwnd, true)`），
    /// 而且在进 Adjust 之前就 return —— 覆盖层全程停在 `Phase::Select`，不弹工具条。
    #[test]
    fn the_pin_branch_finishes_through_the_pin_exit_and_never_enters_adjust() {
        let src = prod_src();
        let start = src
            .find("unsafe fn finish_selection(")
            .expect("finish_selection 找不到了");
        let body = &src[start..];
        let end = body.find("\n}\n").map(|i| i + 3).unwrap_or(body.len());
        let flat: String = body[..end].chars().filter(|c| !c.is_whitespace()).collect();
        assert!(flat.contains("s.pin"), "finish_selection 里没读 pin 位");
        let pin_exit = flat
            .find("commit_and_close(hwnd,true)")
            .expect("pin 场没有走贴图出口 commit_and_close(hwnd,true)");
        let adjust = flat
            .find("start_annotate_for_selection(&muts);")
            .expect("找不到进入标注场的状态复位调用");
        assert!(
            pin_exit < adjust,
            "pin 出口排在进 Adjust 之后了：松手会先变标注场"
        );
    }

    #[test]
    fn the_active_button_follows_the_current_choice() {
        assert!(btn_active(
            "mosaic",
            3,
            PALETTE[0].0,
            WIDTHS[0].0,
            FONTS[1].0
        ));
        assert!(!btn_active(
            "mosaic",
            0,
            PALETTE[0].0,
            WIDTHS[0].0,
            FONTS[1].0
        ));
        assert!(btn_active("c3", 0, PALETTE[2].0, 3, 30));
        assert!(!btn_active("c3", 0, PALETTE[0].0, 3, 30));
        assert!(btn_active("w2", 0, PALETTE[0].0, 7, 30));
        assert!(btn_active("f1", 0, PALETTE[0].0, 3, 18));
        assert!(!btn_active("undo", 0, PALETTE[0].0, 3, 18));
    }

    struct SnipStateReset;
    impl Drop for SnipStateReset {
        fn drop(&mut self) {
            if let Ok(mut s) = SNIP.lock() {
                *s = default_state();
            }
        }
    }

    fn packed_point(x: i32, y: i32) -> LPARAM {
        LPARAM((((y as isize) & 0xFFFF) << 16) | ((x as isize) & 0xFFFF))
    }

    /// 同一张图重试出图不该再落一张：剪贴板失败后按 Enter 是重试剪贴板，不是再截一次。
    ///
    /// 旧实现每次 `commit_into` 都 `write_png_named`，同秒连按靠 `_2` 后缀区分 ⇒
    /// 剪贴板被别的程序占着时，重试几次就在 screenshots/ 里留下几张一模一样的图。
    #[test]
    fn retrying_the_same_screenshot_does_not_write_a_second_file() {
        let _serial = crate::probe_guard();
        let _reset = SnipStateReset;
        let dir = std::env::temp_dir().join(format!("ff_snip_retry_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        {
            let mut s = SNIP.lock().unwrap();
            s.base = vec![7u8; 16 * 16 * 4];
            s.base_w = 16;
            s.base_h = 16;
            s.sel = (0, 0, 16, 16);
            s.marks.clear();
            s.owner = 0;
        }

        let first = commit_into(&dir, false, false);
        assert!(matches!(first, Verdict::Done), "{first:?}");
        let second = commit_into(&dir, false, false);
        assert!(matches!(second, Verdict::Done), "{second:?}");
        let pngs: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "png"))
            .collect();
        assert_eq!(pngs.len(), 1, "同一张图重试不该再落一张: {pngs:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 标注阶段点选区外：单击不清标注；拖够距离才换选区并清标注。
    ///
    /// 这条直接走 `overlay_proc` 的按下/移动/松开三段（不含真实窗口），
    /// 盯的是"误点一下 → marks 还在、选区不变"这个用户能看见的结局。
    #[test]
    fn a_stray_click_outside_the_selection_keeps_the_marks() {
        let _serial = crate::probe_guard();
        let _reset = SnipStateReset;
        {
            let mut s = SNIP.lock().unwrap();
            s.phase = Phase::Adjust;
            s.annotate = true;
            s.sel = (240, 200, 640, 460);
            s.base_w = 1920;
            s.base_h = 1080;
            s.marks.push(Mark {
                shape: Shape::Rect(10, 10, 20, 20),
                style: Style {
                    rgb: PALETTE[0].0,
                    w: WIDTHS[0].0,
                    font: FONTS[1].0,
                },
            });
        }
        let hwnd = HWND::default();
        unsafe {
            overlay_proc(hwnd, WM_LBUTTONDOWN, WPARAM(1), packed_point(800, 600));
        }
        {
            let s = SNIP.lock().unwrap();
            assert_eq!(s.phase, Phase::Adjust, "误点一开始就切走了选区阶段");
            assert_eq!(s.sel, (240, 200, 640, 460), "误点改了选区");
            assert_eq!(s.marks.len(), 1, "误点清了标注");
            assert_eq!(s.drag, Some((Drag::NewPending, 800, 600)));
        }
        unsafe {
            overlay_proc(hwnd, WM_LBUTTONUP, WPARAM(0), packed_point(800, 600));
        }
        {
            let s = SNIP.lock().unwrap();
            assert_eq!(s.phase, Phase::Adjust);
            assert_eq!(s.sel, (240, 200, 640, 460));
            assert_eq!(s.marks.len(), 1, "单击松开后标注被清了");
            assert_eq!(s.drag, None);
        }

        // 真的拖出新区：这一下才允许换选区/清标注。
        unsafe {
            overlay_proc(hwnd, WM_LBUTTONDOWN, WPARAM(1), packed_point(700, 700));
            overlay_proc(hwnd, WM_MOUSEMOVE, WPARAM(1), packed_point(900, 500));
        }
        {
            let s = SNIP.lock().unwrap();
            assert_eq!(s.phase, Phase::Select, "拖够距离反而没进新选区");
            assert_eq!(s.sel, (700, 500, 900, 700));
        }
        unsafe {
            overlay_proc(hwnd, WM_LBUTTONUP, WPARAM(0), packed_point(900, 500));
        }
        {
            let s = SNIP.lock().unwrap();
            assert_eq!(s.phase, Phase::Adjust);
            assert_eq!(s.sel, (700, 500, 900, 700));
            assert!(s.marks.is_empty(), "重新框选之后旧标注应当清掉");
        }
    }

    /// 标注阶段在选区外只朝一个方向拖过门槛：不能升级成零高度选区，否则松手时
    /// `release_outcome` 判不成 Commit（落在桌面就是 Cancel），整场标注与选区一起没了。
    #[test]
    fn a_one_axis_drag_outside_the_selection_keeps_the_marks() {
        let _serial = crate::probe_guard();
        let _reset = SnipStateReset;
        {
            let mut s = SNIP.lock().unwrap();
            s.phase = Phase::Adjust;
            s.annotate = true;
            s.sel = (240, 200, 640, 460);
            s.base_w = 1920;
            s.base_h = 1080;
            s.marks.push(Mark {
                shape: Shape::Rect(10, 10, 20, 20),
                style: Style {
                    rgb: PALETTE[0].0,
                    w: WIDTHS[0].0,
                    font: FONTS[1].0,
                },
            });
        }
        let hwnd = HWND::default();
        unsafe {
            overlay_proc(hwnd, WM_LBUTTONDOWN, WPARAM(1), packed_point(800, 600));
            overlay_proc(hwnd, WM_MOUSEMOVE, WPARAM(1), packed_point(806, 600));
        }
        {
            let s = SNIP.lock().unwrap();
            assert_eq!(s.phase, Phase::Adjust, "单向拖动被误当成重新框选");
            assert_eq!(s.sel, (240, 200, 640, 460), "旧选区被换成了零高度框");
            assert_eq!(s.marks.len(), 1, "旧标注被清了");
        }
        unsafe {
            overlay_proc(hwnd, WM_LBUTTONUP, WPARAM(0), packed_point(806, 600));
        }
        {
            let s = SNIP.lock().unwrap();
            assert_eq!(s.phase, Phase::Adjust);
            assert_eq!(s.sel, (240, 200, 640, 460));
            assert_eq!(s.marks.len(), 1);
            assert_eq!(s.drag, None);
        }
    }

    /// 还没拖框时只移动鼠标：屏幕坐标读数必须跟着走，但不能把移动当成拖拽。
    #[test]
    fn the_screen_coordinate_follows_the_cursor_before_a_selection_is_drawn() {
        let _serial = crate::probe_guard();
        let _reset = SnipStateReset;
        {
            let mut s = SNIP.lock().unwrap();
            s.phase = Phase::Select;
            s.sel = (0, 0, 0, 0);
            s.base_w = 1920;
            s.base_h = 1080;
            s.cur = (10, 10);
            s.drag = None;
        }
        unsafe {
            overlay_proc(
                HWND::default(),
                WM_MOUSEMOVE,
                WPARAM(0),
                packed_point(640, 480),
            );
        }
        let s = SNIP.lock().unwrap();
        assert_eq!(
            s.cur,
            (640, 480),
            "不拖拽只移动鼠标时，坐标读数还停在覆盖层弹出那一刻"
        );
        assert_eq!(s.drag, None, "没有按键的移动不该被当成拖拽");
    }

    /// 标注烘焙的 GDI 失败（取不到屏幕 DC、DIB/内存 DC 建不出来、位图选不进 DC）
    /// 不能再静默返回原图冒充成品：那会让保存路径写出一张没有标注的 PNG 并报「已存」。
    /// 无头环境造不出真实 GDI 资源耗尽，这里钉住每条失败臂交回 Err，以及保存入口
    /// 在 Err 时不落盘、留在覆盖层把原因说出来。
    #[test]
    fn a_baking_gdi_failure_is_reported_and_never_saved_as_an_unmarked_image() {
        let whitespace_free = |src: &str| -> String {
            src.lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n")
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect()
        };
        let draw = include_str!("snip/draw.rs").replace("\r\n", "\n");
        let at = draw
            .find("pub fn render_marks(")
            .expect("render_marks 不见了");
        let rest = &draw[at..];
        let body = &rest[..rest.find("/// 读数条").expect("render_marks 收尾不见了")];
        let flat = whitespace_free(body);
        for needle in [
            "pubfnrender_marks(img:&[u8],w:i32,h:i32,marks:&[Mark],)->std::result::Result<Vec<u8>,String>",
            "ifscreen.0.is_null()",
            "letdib=matchCreateDIBSection",
            "ifpv.is_null()",
            "ifmem.0.is_null()",
            "ifold.0.is_null()",
            "合成标注位图时建不了DIB内存",
            "合成标注位图时建不了内存DC",
            "合成标注位图时无法把DIB选进内存DC",
        ] {
            assert!(
                flat.contains(needle),
                "render_marks 漏了这项失败处理「{needle}」：GDI 失败会退成未标注原图"
            );
        }
        assert!(
            !flat.contains("returnout;"),
            "render_marks 又有失败分支直接返回未标注原图（old out）"
        );
        assert!(
            !flat.contains("->Vec<u8>{"),
            "render_marks 又退回不可失败的返回类型"
        );

        let commit = include_str!("snip/commit.rs").replace("\r\n", "\n");
        let bake_at = commit
            .find("pub(super) fn baked_selection(")
            .expect("baked_selection 不见了");
        let bake_rest = &commit[bake_at..];
        let bake = whitespace_free(
            &bake_rest[..bake_rest
                .find("pub(super) fn png_bytes(")
                .expect("baked_selection 收尾不见了")],
        );
        assert!(
            bake.contains("->std::result::Result<Option<(Vec<u8>,i32,i32)>,String>")
                && bake.contains("render_marks(&img,w,h,&marks).map("),
            "baked_selection 又把 render_marks 的 Err 吞成 Option/原图"
        );
        let ci_at = commit
            .find("let (buf, w, h) = match baked_selection()")
            .expect("commit_into 没接 baked_selection");
        let ci_rest = &commit[ci_at..];
        let ci = whitespace_free(
            &ci_rest[..ci_rest
                .find("let png = match png_bytes(")
                .expect("commit 编码段不见了")],
        );
        assert!(
            ci.contains("Err(e)=>{")
                && ci.contains("图没编出来：{e}")
                && ci.contains("Verdict::Stay"),
            "commit_into 合成失败必须留在覆盖层报原因，不能继续写盘报已存"
        );
        assert!(
            !ci.contains("saved=Some") && !ci.contains("write_png_named"),
            "合成失败分支之前不该已经进入保存"
        );
    }
}
