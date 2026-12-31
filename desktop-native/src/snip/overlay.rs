//! 覆盖层：窗口过程、绘制入口、鼠标/键盘交互与撤销（从 `snip.rs` 抽出，逻辑未改）。
//!
//! 这里推进状态机：`overlay_proc` 收消息 -> `Press` 分支 -> `finish_selection` 收口；
//! 文字编辑走子控件 + `finish_text_edit`，撤销/重做只搬 `marks` 快照。取景与创建窗口仍在
//! `snip.rs` 的「对外入口」一节，出图/回执在 `commit.rs`，画法在 `draw.rs`。
use super::*;

// ===== 覆盖层 =====

/// 按下那一刻该做什么（先在持锁时判完，出锁再动手：`Mutex` 不可重入，
/// 持着锁去调还会取锁的 `commit`/工具条动作就是把界面线程焊死）。
pub(super) enum Press {
    Bar(&'static str),
    Handle(u8),
    /// 搬第 N 笔
    Pick(usize),
    /// 改第 N 笔的某个角
    Endpoint(usize, u8),
    /// 在选区里落一笔（文字工具走 `Text`）
    Mark,
    /// 开文字框：客户区落点
    Text(i32, i32),
    /// 重新框选区
    New(i32, i32),
}

pub(super) unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_LBUTTONDOWN => {
                let x = (l.0 & 0xFFFF) as i16 as i32;
                let y = ((l.0 >> 16) & 0xFFFF) as i16 as i32;
                if let Ok(mut s) = SNIP.lock() {
                    s.last_input = Some(Instant::now());
                }
                // 点到父窗口（工具条或画布）之前，先把还挂着的文字框收尾：有字按失焦
                // 提交成标注，空框直接销毁。否则空 EDIT 留在原处，焦点和后续 Ctrl+Z /
                // Delete 仍归它，工具条已经切到别的工具也照样吃键；保存时还会按旧的
                // `text_at` 把字落成一笔当前工具根本不该有的标注。
                finish_open_text_edit(hwnd);
                let press = SNIP
                    .lock()
                    .map(|s| {
                        if s.phase == Phase::Adjust {
                            let (btns, _) = bar_rects(s.sel, s.base_w, s.base_h);
                            if let Some(i) = hit_btn(&btns, x, y) {
                                return Press::Bar(btns[i].id);
                            }
                            if let Some(idx) = hit_handle(s.sel, x, y) {
                                return Press::Handle(idx);
                            }
                            if inside_rect(s.sel, x, y) {
                                if s.tool == 6 {
                                    // 先判选中那一笔的角（改形状），再判压住了哪一笔（搬它）
                                    if let Some(i) = s.selected {
                                        if let Some(mk) = s.marks.get(i) {
                                            if let Some(e) =
                                                hit_endpoint(mk, x - s.sel.0, y - s.sel.1)
                                            {
                                                return Press::Endpoint(i, e);
                                            }
                                        }
                                    }
                                    if let Some(i) = topmost_hit(&s.marks, x - s.sel.0, y - s.sel.1)
                                    {
                                        return Press::Pick(i);
                                    }
                                }
                                return if s.tool == 5 {
                                    Press::Text(x, y)
                                } else {
                                    Press::Mark
                                };
                            }
                        }
                        Press::New(x, y)
                    })
                    .unwrap_or(Press::New(x, y));
                match press {
                    Press::Bar(id) => bar_action(id, hwnd),
                    Press::Handle(idx) => {
                        if let Ok(mut s) = SNIP.lock() {
                            s.drag = Some((Drag::Handle(idx), x, y));
                        }
                        let _ = SetCapture(hwnd);
                    }
                    Press::Pick(i) => {
                        if let Ok(mut s) = SNIP.lock() {
                            // 快照要等**真拖动了**再存：点在色块上又原样松开（想看看它选中没）
                            // 不该吃掉一步撤销。
                            s.undo_pending = true;
                            s.selected = Some(i);
                            s.drag = Some((Drag::Pick(i), x, y));
                            s.cur = (x, y);
                        }
                        let _ = SetCapture(hwnd);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    Press::Endpoint(i, e) => {
                        if let Ok(mut s) = SNIP.lock() {
                            s.undo_pending = true;
                            // 按住角就等于还选中着它：push_undo 会把选中清掉，那四个角会跟着不见
                            s.selected = Some(i);
                            s.drag = Some((Drag::Endpoint(i, e), x, y));
                            s.cur = (x, y);
                        }
                        let _ = SetCapture(hwnd);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    Press::Mark => {
                        let _ = SetCapture(hwnd);
                        if let Ok(mut s) = SNIP.lock() {
                            if s.tool == 6 {
                                s.selected = None;
                            }
                            s.drag = Some((Drag::Mark, x, y));
                            s.cur = (x, y);
                            s.pen_pts = if s.tool == 2 {
                                vec![(x - s.sel.0, y - s.sel.1)]
                            } else {
                                Vec::new()
                            };
                        }
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    Press::Text(x, y) => open_text_edit(hwnd, x, y),
                    Press::New(x, y) => {
                        if let Ok(mut s) = SNIP.lock() {
                            if s.phase == Phase::Adjust {
                                // 标注阶段点选区外不等于"重新框选"：可能是误点。
                                // 先挂成待定，拖够距离才真的换选区（见 WM_MOUSEMOVE）。
                                s.drag = Some((Drag::NewPending, x, y));
                                s.cur = (x, y);
                            } else {
                                s.phase = Phase::Select;
                                s.drag = Some((Drag::New, x, y));
                                s.sel = (x, y, x, y);
                                s.hover = None;
                                s.cur = (x, y);
                            }
                        }
                        let _ = SetCapture(hwnd);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let x = (l.0 & 0xFFFF) as i16 as i32;
                let y = ((l.0 >> 16) & 0xFFFF) as i16 as i32;
                // MK_LBUTTON：拖动唯一凭据（见 `drag_without_button`）。
                let lbutton = (w.0 & 0x0001) != 0;
                let mut changed = false;
                if let Ok(mut s) = SNIP.lock() {
                    // 动过鼠标就算"人还在"：闲置那把表从这一刻重新数（绝对上限不受影响）
                    s.last_input = Some(Instant::now());
                    if apply_drag_without_button(&mut s, lbutton) {
                        changed = true;
                    }
                    match s.drag {
                        Some((Drag::NewPending, sx, sy)) => {
                            // 拖过门槛才承认这是"重新框选"；标注到这一刻才允许被清。
                            if pending_new_should_promote(sx, sy, x, y) {
                                let prev_sel = s.sel;
                                s.phase = Phase::Select;
                                s.sel = clamp_rect(norm_rect(sx, sy, x, y), s.base_w, s.base_h);
                                // 捕获或按键中途丢掉时要能退回这份原选区与原标注。
                                s.reselect_from = Some(prev_sel);
                                s.drag = Some((Drag::New, sx, sy));
                                s.hover = None;
                                changed = true;
                            }
                        }
                        Some((Drag::New, sx, sy)) => {
                            let nr = clamp_rect(norm_rect(sx, sy, x, y), s.base_w, s.base_h);
                            if nr != s.sel {
                                s.sel = nr;
                                changed = true;
                            }
                        }
                        Some((Drag::Handle(i), _, _)) => {
                            let nr = resize_rect(s.sel, i, x, y, s.base_w, s.base_h);
                            if nr != s.sel {
                                let old = s.sel;
                                s.sel = nr;
                                let st = &mut *s;
                                reanchor_marks(
                                    &mut st.marks,
                                    &mut st.undo_stack,
                                    &mut st.redo_stack,
                                    old,
                                    nr,
                                );
                                changed = true;
                            }
                        }
                        Some((Drag::Endpoint(i, e), _, _)) => {
                            if s.cur != (x, y) {
                                s.cur = (x, y);
                                // 拖不出选区：局部坐标夹进 [0, 宽高]，越界只会停在边上
                                let (sw, sh) = (s.sel.2 - s.sel.0, s.sel.3 - s.sel.1);
                                let lx = (x - s.sel.0).clamp(0, sw);
                                let ly = (y - s.sel.1).clamp(0, sh);
                                if i < s.marks.len() {
                                    push_undo_if_pending(&mut s);
                                    resize_mark(&mut s.marks[i], e, lx, ly);
                                    changed = true;
                                }
                            }
                        }
                        Some((Drag::Pick(i), _, _)) => {
                            if s.cur != (x, y) {
                                let (dx, dy) = (x - s.cur.0, y - s.cur.1);
                                s.cur = (x, y);
                                if i < s.marks.len() {
                                    push_undo_if_pending(&mut s);
                                    let (sw, sh) = (s.sel.2 - s.sel.0, s.sel.3 - s.sel.1);
                                    move_mark(&mut s.marks[i], dx, dy, sw, sh);
                                    changed = true;
                                }
                            }
                        }
                        Some((Drag::Mark, sx, sy)) => {
                            if s.cur != (x, y) {
                                s.cur = (x, y);
                                if s.tool == 2 {
                                    let (sw, sh) = (s.sel.2 - s.sel.0, s.sel.3 - s.sel.1);
                                    let p =
                                        ((x - s.sel.0).clamp(0, sw), (y - s.sel.1).clamp(0, sh));
                                    if s.pen_pts.last() != Some(&p) {
                                        s.pen_pts.push(p);
                                    }
                                }
                                changed = true;
                            }
                            let _ = sx;
                            let _ = sy;
                        }
                        None => {
                            if s.phase == Phase::Select {
                                if s.cur != (x, y) {
                                    s.cur = (x, y);
                                    changed = true;
                                }
                                let hv = hover_at(&s.hits, s.origin, s.base_w, s.base_h, x, y);
                                if hv != s.hover {
                                    s.hover = hv;
                                    changed = true;
                                }
                            }
                        }
                    }
                }
                if changed {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let x = (l.0 & 0xFFFF) as i16 as i32;
                let y = ((l.0 >> 16) & 0xFFFF) as i16 as i32;
                let _ = ReleaseCapture();
                let drag = SNIP.lock().map(|s| s.drag).unwrap_or(None);
                match drag {
                    Some((Drag::NewPending, _, _)) => {
                        // 只是点了一下选区外：把待定清掉，选区与标注原样留着。
                        if let Ok(mut s) = SNIP.lock() {
                            s.drag = None;
                        }
                    }
                    Some((Drag::New, _, _)) => {
                        let (sel, annotate, hit) = SNIP
                            .lock()
                            .map(|s| {
                                (
                                    s.sel,
                                    s.annotate,
                                    hover_at(&s.hits, s.origin, s.base_w, s.base_h, x, y),
                                )
                            })
                            .unwrap_or(((0, 0, 0, 0), true, None));
                        match release_outcome(sel, hit) {
                            Release::Commit => finish_selection(hwnd, annotate),
                            Release::PickWindow(rc) => {
                                let origin = s_origin(hwnd);
                                // 日志里报的是屏幕坐标（与旧版同一口径），客户区坐标只有画的时候用得上
                                tracing_note(&format!(
                                    "截图 snip-pick {}x{} at {},{}",
                                    rc.2 - rc.0,
                                    rc.3 - rc.1,
                                    origin.0 + rc.0,
                                    origin.1 + rc.1
                                ));
                                if let Ok(mut s) = SNIP.lock() {
                                    s.sel = rc;
                                    s.drag = None;
                                }
                                finish_selection(hwnd, annotate);
                            }
                            Release::Cancel => {
                                tracing_note("截图取消：这一笔既没框出区域，也没点到别的窗口");
                                let _ = DestroyWindow(hwnd);
                            }
                        }
                    }
                    Some((Drag::Handle(_), _, _))
                    | Some((Drag::Pick(_), _, _))
                    | Some((Drag::Endpoint(_, _), _, _)) => {
                        if let Ok(mut s) = SNIP.lock() {
                            s.drag = None;
                            // 一路没动过就把那个"待存"的快照机会收掉：一次空点击不算一步撤销
                            s.undo_pending = false;
                        }
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    Some((Drag::Mark, sx, sy)) => {
                        let mark = SNIP
                            .lock()
                            .map(|s| {
                                let shape =
                                    shape_from_drag(s.tool, (sx, sy), (x, y), &s.pen_pts, s.sel);
                                shape.map(|sh| Mark {
                                    shape: sh,
                                    style: Style {
                                        rgb: s.color,
                                        w: ui(s.width),
                                        font: ui(s.font),
                                    },
                                })
                            })
                            .ok()
                            .flatten();
                        if let Some(m) = mark {
                            if let Ok(mut s) = SNIP.lock() {
                                push_undo(&mut s);
                                s.marks.push(m);
                            }
                        }
                        if let Ok(mut s) = SNIP.lock() {
                            s.drag = None;
                            s.pen_pts.clear();
                        }
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    None => {
                        let _ = x;
                        let _ = y;
                    }
                }
                LRESULT(0)
            }
            WM_SETCURSOR => {
                if ((l.0 & 0xFFFF) as u32) != HTCLIENT {
                    return DefWindowProcW(hwnd, msg, w, l);
                }
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let origin = s_origin(hwnd);
                let (cx, cy) = (pt.x - origin.0, pt.y - origin.1);
                let mut cur = IDC_CROSS;
                if let Ok(s) = SNIP.lock() {
                    if s.phase == Phase::Adjust {
                        let (btns, bar) = bar_rects(s.sel, s.base_w, s.base_h);
                        let in_bar =
                            cx >= bar.0 && cx < bar.0 + bar.2 && cy >= bar.1 && cy < bar.1 + bar.3;
                        if in_bar || hit_btn(&btns, cx, cy).is_some() {
                            cur = IDC_ARROW;
                        } else if let Some(i) = hit_handle(s.sel, cx, cy) {
                            cur = match i {
                                0 | 4 => IDC_SIZENWSE,
                                2 | 6 => IDC_SIZENESW,
                                1 | 5 => IDC_SIZENS,
                                _ => IDC_SIZEWE,
                            };
                        } else if inside_rect(s.sel, cx, cy) {
                            cur = IDC_HAND;
                        }
                    }
                }
                let _ = SetCursor(Some(LoadCursorW(None, cur).unwrap_or_default()));
                LRESULT(1)
            }
            WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                // 选区还没定：右键＝放弃这一次（旧口径）。选区已定、正在标注：右键不许把已经
                // 画好的这一整堆丢掉——旧 Webview 版在 annotating 时直接 return，这里同一口径；
                // 要退有 Esc 和工具条上那颗取消。
                let adjusting = SNIP
                    .lock()
                    .map(|s| s.phase == Phase::Adjust)
                    .unwrap_or(false);
                if adjusting {
                    tracing_note("截图右键在标注阶段不打断（要退用 Esc 或工具条的取消）");
                } else {
                    tracing_note("截图取消：右键");
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if let Ok(mut s) = SNIP.lock() {
                    s.last_input = Some(Instant::now());
                }
                on_key(hwnd, w.0);
                LRESULT(0)
            }
            WM_EDIT_DONE => {
                // `lParam` 带的是"哪一个输入框"，只有还是当前那一个才处理：
                // 旧框在 open_text_edit 里已经同步收掉并落好了字，它那条 WM_KILLFOCUS 事后才投到这里，
                // 而此刻 `text_edit` 已经是新框 —— 不认句柄就会把刚开出来的输入框当成旧的销毁掉。
                let (te, at) = SNIP
                    .lock()
                    .map(|s| (s.text_edit, s.text_at))
                    .unwrap_or((0, (0, 0)));
                let h = HWND(l.0 as *mut core::ffi::c_void);
                if te != 0 && h.0 as isize == te {
                    finish_text_edit(h, at, w.0 == 1);
                    if let Ok(mut s) = SNIP.lock() {
                        s.text_edit = 0;
                    }
                    let _ = SetFocus(Some(hwnd));
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                // 覆盖层只挂了一个定时器，但 id 照样要对上：别的 WM_TIMER 不该被当成超时。
                if w.0 == SNIP_TIMEOUT_TIMER {
                    let next = SNIP
                        .lock()
                        .map(|s| match (s.started_at, s.last_input) {
                            (Some(opened), Some(act)) => Some(snip_tick(
                                SNIP_TIMEOUT_MS as i64 - act.elapsed().as_millis() as i64,
                                s.ceiling_ms as i64 - opened.elapsed().as_millis() as i64,
                            )),
                            // 表没上过（覆盖层不是 start() 建的）：按闲置到点退掉，别让它长挂
                            _ => None,
                        })
                        .unwrap_or(None);
                    match next {
                        Some(SnipTick::Wait(ms)) => {
                            // 重挂同一把表：闲置那一路由此从当下重新数，正在画的人不会被掐掉
                            //
                            // 这一条出声是给"它没自己退"那类红准备的：屏上看不出是谁在续表，
                            // 没有这行就只能记"没测到"。间隔与次数都在里面，下一次红能说出话。
                            tracing_note(&format!("截图 snip-tick 闲置表被续到 {ms}ms"));
                            let _ = SetTimer(Some(hwnd), SNIP_TIMEOUT_TIMER, ms, None);
                        }
                        Some(SnipTick::Absolute) => {
                            tracing_note("截图 snip-timeout 挂到绝对上限了，覆盖层自己退");
                            let _ = DestroyWindow(hwnd);
                        }
                        _ => {
                            tracing_note("截图 snip-timeout 三分钟没动，覆盖层自己退");
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_PAINT => {
                paint(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                // 覆盖层没了 = 这一次截图结束。标志位与两份全屏缓冲都必须在这里复位：
                // 漏掉标志会把下一次热键吃掉（旧账），漏掉缓冲会把十几 MB 一直占到重启。
                if let Ok(mut s) = SNIP.lock() {
                    s.active = false;
                    s.pin = false;
                    s.phase = Phase::Select;
                    s.drag = None;
                    s.pen_pts.clear();
                    s.hover = None;
                    s.sel = (0, 0, 0, 0);
                    s.reselect_from = None;
                    s.marks.clear();
                    s.undo_stack.clear();
                    s.redo_stack.clear();
                    s.selected = None;
                    s.undo_pending = false;
                    s.hits.clear();
                    s.text_edit = 0;
                    s.overlay = 0;
                    s.owner = 0;
                    s.notice = None;
                    // 双缓冲那块也是一整屏的字节，和两份全屏缓冲同一个道理：还在这里还。
                    back_release(&mut s.back);
                    s.frame_dirty = (0, 0, 0, 0);
                    s.presented_all = false;
                    s.base = Vec::new();
                    s.dim = Vec::new();
                    s.base_w = 0;
                    s.base_h = 0;
                    if s.pill_was {
                        s.pill_was = false;
                        let _ = floating::set_visible(true);
                    }
                }
                // 下一场在 `start()` 里按新的 DPI 重设；这里复位让测试与 100% 几何回到基线。
                set_ui_scale(1.0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

pub(super) fn s_origin(_hwnd: HWND) -> (i32, i32) {
    SNIP.lock().map(|s| s.origin).unwrap_or((0, 0))
}

/// 工具条某一颗按钮的落地动作。调用时**不许持着 `SNIP` 的锁**。
pub(super) unsafe fn bar_action(id: &'static str, hwnd: HWND) {
    match id {
        t @ ("rect" | "arrow" | "pen" | "mosaic" | "block" | "text" | "pick") => {
            if let Some(i) = TOOLS.iter().position(|x| *x == t) {
                if let Ok(mut s) = SNIP.lock() {
                    s.tool = i as u8;
                }
            }
        }
        c @ ("c1" | "c2" | "c3" | "c4") => {
            if let Some((color, _)) = PALETTE.iter().find(|(_, id2)| *id2 == c) {
                if let Ok(mut s) = SNIP.lock() {
                    s.color = *color;
                }
            }
        }
        wd @ ("w1" | "w2") => {
            if let Some((v, _)) = WIDTHS.iter().find(|(_, id2)| *id2 == wd) {
                if let Ok(mut s) = SNIP.lock() {
                    s.width = *v;
                }
            }
        }
        f @ ("f1" | "f2" | "f3") => {
            if let Some((v, _)) = FONTS.iter().find(|(_, id2)| *id2 == f) {
                if let Ok(mut s) = SNIP.lock() {
                    s.font = *v;
                }
            }
        }
        "undo" => undo(),
        "redo" => redo_mark(),
        "save" => commit_and_close(hwnd, false),
        "pin" => commit_and_close(hwnd, true),
        "cancel" => {
            tracing_note("截图取消：点了取消");
            let _ = DestroyWindow(hwnd);
        }
        _ => {}
    }
    let _ = InvalidateRect(Some(hwnd), None, false);
}

/// 选区定了：快速版直接出图并关窗，标注版留在覆盖层上（阶段 = Adjust）。
pub(super) unsafe fn finish_selection(hwnd: HWND, annotate: bool) {
    // 并贴图这一场：松手直接走"贴图"出口（存盘 + 剪贴板 + open_pin），不进工具条。
    // 必须排在下面的 `!annotate` 之前读 —— pin 场的 annotate 也是 false。
    if SNIP.lock().map(|s| s.pin).unwrap_or(false) {
        tracing_note("截图 snip-pin：松手即钉，不进标注窗");
        commit_and_close(hwnd, true);
        return;
    }
    if !annotate {
        tracing_note("截图 snip-quick：松手即存，不进标注窗");
        commit_and_close(hwnd, false);
        return;
    }
    // 重入标注（重新框选/点别的窗口）时选区已经变了：先收掉旧文字框，
    // 否则空框会残留，或之后输入按旧的 text_at 写进新选区的错位坐标。
    discard_text_edit_before_reselect();
    if let Ok(mut s) = SNIP.lock() {
        start_annotate_for_selection(&mut s);
    }
    // 把工具条每颗按钮的落点亮进日志：验收脚本据此点按钮，而不是自己抄一遍排版。
    // 这一句只覆盖"刚进标注"那一刻；之后选区每改一次，`draw_bar` 再补一份新的落点。
    if let Ok(mut s) = SNIP.lock() {
        let (btns, bar) = bar_rects(s.sel, s.base_w, s.base_h);
        tracing_note(&format!(
            "截图 snip-annotate 进标注：选区 {}x{} 工具条 {}x{} at {},{}",
            s.sel.2 - s.sel.0,
            s.sel.3 - s.sel.1,
            bar.2,
            bar.3,
            bar.0,
            bar.1
        ));
        for b in &btns {
            tracing_note(&format!(
                "snip-btn {} {} {} {} {}",
                b.id, b.x, b.y, b.w, b.h
            ));
        }
        s.geom_sel = Some(s.sel);
    }
    let _ = InvalidateRect(Some(hwnd), None, false);
}

/// 键盘裁决（纯判据，便于用例断言）：返回这一次按键要不要重画/出图/关窗。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyAct {
    Nothing,
    Cancel,
    /// 完成并存盘后关窗
    Commit,
    /// 贴图并存盘后关窗
    Pin,
    Undo,
    Redo,
    /// 删掉当前选中的那一笔（没选中就等于没这个动作）
    DeleteSelected,
    /// 选区偏移（搬 / 改大小由 shift 决定）
    Nudge(i32, i32, bool),
}

/// 键码 + 修饰键 -> 动作。`in_adjust` 为假时只有"放弃"有效：还没定选区就没有可搬的东西。
pub fn key_action(vk: usize, ctrl: bool, shift: bool, in_adjust: bool) -> KeyAct {
    let arrow = match vk {
        0x25 => Some((-1, 0)),
        0x26 => Some((0, -1)),
        0x27 => Some((1, 0)),
        0x28 => Some((0, 1)),
        _ => None,
    };
    if let Some((dx, dy)) = arrow {
        return if in_adjust {
            KeyAct::Nudge(dx, dy, shift)
        } else {
            KeyAct::Nothing
        };
    }
    match vk {
        0x1B => KeyAct::Cancel,
        0x08 if !ctrl => KeyAct::Undo,
        0x5A if ctrl && shift => KeyAct::Redo,
        0x5A if ctrl => KeyAct::Undo,
        0x59 if ctrl => KeyAct::Redo,
        0x2E => KeyAct::DeleteSelected,
        0x0D if in_adjust => KeyAct::Commit,
        0x53 if in_adjust && ctrl => KeyAct::Commit,
        0x50 if in_adjust => KeyAct::Pin,
        _ => KeyAct::Nothing,
    }
}

pub(super) unsafe fn on_key(hwnd: HWND, vk: usize) {
    let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
    let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
    let in_adjust = SNIP
        .lock()
        .map(|s| s.phase == Phase::Adjust)
        .unwrap_or(false);
    match key_action(vk, ctrl, shift, in_adjust) {
        KeyAct::Nothing => {}
        KeyAct::Cancel => {
            tracing_note("截图取消：Esc");
            let _ = DestroyWindow(hwnd);
        }
        KeyAct::Commit => {
            commit_and_close(hwnd, false);
        }
        KeyAct::Pin => {
            commit_and_close(hwnd, true);
        }
        KeyAct::Undo => {
            undo();
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        KeyAct::Redo => {
            redo_mark();
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        KeyAct::DeleteSelected => {
            let mut del = false;
            if let Ok(mut s) = SNIP.lock() {
                if let Some(i) = s.selected {
                    if i < s.marks.len() {
                        push_undo(&mut s);
                        s.marks.remove(i);
                        del = true;
                    }
                }
                s.selected = None;
            }
            if del {
                tracing_note("截图标注 delete 删掉选中的那一笔");
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        KeyAct::Nudge(dx, dy, by_size) => {
            if let Ok(mut s) = SNIP.lock() {
                let (w, h) = (s.base_w, s.base_h);
                let old = s.sel;
                let next = if by_size {
                    grow_rect(s.sel, dx, dy, w, h)
                } else {
                    nudge_rect(s.sel, dx, dy, w, h)
                };
                s.sel = next;
                let st = &mut *s;
                reanchor_marks(
                    &mut st.marks,
                    &mut st.undo_stack,
                    &mut st.redo_stack,
                    old,
                    next,
                );
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// 撤销与重做各存多少步。每一步存的是"当前所有标注整份克隆"（搬一笔、删一笔都要能
/// 原样退回去），而一场里画多少笔没有上界，画笔每走过一个点还多一个坐标 ⇒ 不设上限
/// 就是二次方增长：一场画三百笔要留三百份越来越大的快照，常驻到这一场结束。
pub(super) const UNDO_STEPS_MAX: usize = 50;

/// 压一份快照，并把栈钳在上限内：从栈底挤，也就是最早的那几步先没。
///
/// 抽成独立函数有两个原因：这一钳位四路共用（撤销压重做、重做压撤销各一次），
/// 以及 `SNIP` 那份全局状态要真窗口才起得来，钳位本身得能单测。
pub(super) fn push_history_snapshot(stack: &mut Vec<Vec<Mark>>, snapshot: Vec<Mark>) {
    stack.push(snapshot);
    if stack.len() > UNDO_STEPS_MAX {
        let overflow = stack.len() - UNDO_STEPS_MAX;
        stack.drain(..overflow);
    }
}

/// 选区原点从 old_sel 挪到 new_sel（鼠标拖手柄或键盘搬动/改大小）之后，把标注重新锚回
/// 同一块底图像素：标注存的是选区本地坐标，原点右移 d 时本地 x 要减 d。
/// 撤销/重做栈里的快照也是旧坐标系下的笔迹，一并平移，撤销才不会把笔迹甩回别处。
pub(super) fn reanchor_marks(
    marks: &mut [Mark],
    undo_stack: &mut Vec<Vec<Mark>>,
    redo_stack: &mut Vec<Vec<Mark>>,
    old_sel: (i32, i32, i32, i32),
    new_sel: (i32, i32, i32, i32),
) {
    let dx = old_sel.0 - new_sel.0;
    let dy = old_sel.1 - new_sel.1;
    if dx == 0 && dy == 0 {
        return;
    }
    for m in marks.iter_mut() {
        shift_mark(m, dx, dy);
    }
    for stack in [undo_stack, redo_stack] {
        for snapshot in stack.iter_mut() {
            for m in snapshot.iter_mut() {
                shift_mark(m, dx, dy);
            }
        }
    }
}

/// 改动任何一笔之前先压一份当前状态：一次加笔、一次拖动、一次删除都恰好是一步撤销。
pub(super) fn push_undo(s: &mut SnipState) {
    push_history_snapshot(&mut s.undo_stack, s.marks.clone());
    s.redo_stack.clear();
    s.selected = None;
}

/// "按下手等拖动"这一族（搬一笔、拖一个角）的快照闩：第一次真的改到东西才存撤销快照。
/// 原样松开就吃掉一步撤销是不对的——用户按了一下只想看它选中没有，
/// 撤销栈里却多了一层"和现在一模一样"的状态，下一次撤销按下去屏幕什么都不变。
pub(super) fn push_undo_if_pending(s: &mut SnipState) {
    if s.undo_pending {
        s.undo_pending = false;
        push_history_snapshot(&mut s.undo_stack, s.marks.clone());
        s.redo_stack.clear();
    }
}

pub(super) fn undo() {
    if let Ok(mut s) = SNIP.lock() {
        if let Some(prev) = s.undo_stack.pop() {
            let cur = s.marks.clone();
            push_history_snapshot(&mut s.redo_stack, cur);
            s.marks = prev;
            s.selected = None;
        }
    }
}

pub(super) fn redo_mark() {
    if let Ok(mut s) = SNIP.lock() {
        if let Some(next) = s.redo_stack.pop() {
            let cur = s.marks.clone();
            push_history_snapshot(&mut s.undo_stack, cur);
            s.marks = next;
            s.selected = None;
        }
    }
}

/// 把输入框里的字落成一笔标注（`keep=false` 只丢不留，对应 Esc），然后收掉那个框。
/// 调用时不许持着 `SNIP` 的锁：既要用 `GetWindowTextW` 问那个框，也要改 `marks`。
pub(super) unsafe fn finish_text_edit(h: HWND, at: (i32, i32), keep: bool) {
    unsafe {
        if keep {
            let len = GetWindowTextLengthW(h).max(0) as usize;
            let mut buf = vec![0u16; len + 1];
            let n = GetWindowTextW(h, &mut buf).max(0) as usize;
            let text = String::from_utf16_lossy(&buf[..n]);
            if !text.trim().is_empty() {
                if let Ok(mut s) = SNIP.lock() {
                    let sel_w = (s.sel.2 - s.sel.0).max(1);
                    let sel_h = (s.sel.3 - s.sel.1).max(1);
                    let units = text.encode_utf16().count().max(1);
                    match fit_text_font(at, units, ui(s.font), sel_w, sel_h) {
                        Some(font) => {
                            let st = Style {
                                rgb: s.color,
                                w: ui(s.width),
                                font,
                            };
                            push_undo(&mut s);
                            s.marks.push(Mark {
                                shape: Shape::Text(at.0, at.1, text),
                                style: st,
                            });
                        }
                        None => {
                            // 落点本身在选区外，或剩余空间连 1 像素字号都放不下一个 UTF-16 单元：
                            // 不能落一笔从落点画出选区、保存时被裁掉大半的文字。
                            tracing_note("文字标注已放弃：从落点到选区边缘装不下这段文字");
                        }
                    }
                }
            }
        }
        let _ = DestroyWindow(h);
    }
}

/// 选区要被新框选替换时，旧文字输入框属于旧选区：无论有没有字都不能留到新选区里
/// （空框残留会继续停在旧坐标；之后输入的字会按旧的 `text_at` 落到新选区外）。
/// 旧标注本来就会被新选区整批清掉，所以这里不保留旧框里的字。
pub(super) unsafe fn discard_text_edit_before_reselect() {
    unsafe {
        let old = SNIP.lock().map(|s| s.text_edit).unwrap_or(0);
        if old == 0 {
            return;
        }
        finish_text_edit(HWND(old as *mut core::ffi::c_void), (0, 0), false);
        if let Ok(mut s) = SNIP.lock() {
            if s.text_edit == old {
                s.text_edit = 0;
                s.text_at = (0, 0);
            }
        }
    }
}

/// 父窗口被点到（切换工具、点工具条或画布）时，把当前文字框按失焦口径收尾。
///
/// 非空内容提交成标注，空框直接丢弃；收完把焦点还给覆盖层，后面的 Ctrl+Z / Delete
/// 等快捷键才能落回标注逻辑，而不是被已经不该存在的 EDIT 吞掉。
pub(super) unsafe fn finish_open_text_edit(overlay: HWND) {
    unsafe {
        let (old, at) = SNIP
            .lock()
            .map(|s| (s.text_edit, s.text_at))
            .unwrap_or((0, (0, 0)));
        if old == 0 {
            return;
        }
        let h = HWND(old as *mut core::ffi::c_void);
        let keep = GetWindowTextLengthW(h) > 0;
        finish_text_edit(h, at, keep);
        if let Ok(mut s) = SNIP.lock() {
            if s.text_edit == old {
                s.text_edit = 0;
                s.text_at = (0, 0);
            }
        }
        let _ = SetFocus(Some(overlay));
    }
}

pub(super) fn text_edit_box(
    sel: (i32, i32, i32, i32),
    click: (i32, i32),
    requested_font: i32,
) -> ((i32, i32, i32, i32), usize) {
    let (sl, st, sr, sb) = sel;
    let sel_w = (sr - sl).max(1);
    let sel_h = (sb - st).max(1);
    let font = requested_font.max(1).min(sel_w).min(sel_h);
    let width = ui(240).min(sel_w);
    let height = (font + ui(8)).min(sel_h);
    let x = if click.0 + width > sr {
        sr - width
    } else {
        click.0
    }
    .clamp(sl, sr - width);
    let y = if click.1 + height > sb {
        sb - height
    } else {
        click.1
    }
    .clamp(st, sb - height);
    // 输入框在靠近右/下边缘时会整体向左/上挪，字的落点是挪后的框左上角（`at = x-sl,
    // y-st`），不是点击点。能输入的字数必须按「从挪后的框左缘到选区右缘」算：原先拿
    // 整个 sel_w/font 当上限，输入框移左后仍允许 33 个字，落字宽 900px 从 x=760 起
    // 画到选区外，保存的 PNG 沿右缘被裁掉；bbox 却按 900px 记，拖动时还把字夹跳回左边。
    let max_units = ((sr - x).max(1) / font).max(1) as usize;
    ((x, y, width, height), max_units)
}

/// 文字标注的最终字号：用**从落点 `at` 到选区右/下边缘的剩余空间**与
/// `mark_bbox` 同一口径（每 UTF-16 单元宽 = 字号、高 = 字号）求适配。
///
/// `None` = 落点已在选区外，或剩余宽度连字号 1 都放不下一个单元。返回值保证
/// `at.0 + units * font <= sel_w` 且 `at.1 + font <= sel_h`，画/DIB/命中/拖动都落在选区内。
pub(super) fn fit_text_font(
    at: (i32, i32),
    units: usize,
    requested_font: i32,
    sel_w: i32,
    sel_h: i32,
) -> Option<i32> {
    let units = i64::try_from(units).ok().filter(|n| *n > 0)?;
    let avail_w = i64::from(sel_w) - i64::from(at.0);
    let avail_h = i64::from(sel_h) - i64::from(at.1);
    if avail_w <= 0 || avail_h <= 0 {
        return None;
    }
    let font = i64::from(requested_font.max(1))
        .min(avail_h)
        .min(avail_w / units);
    if font < 1 {
        None
    } else {
        Some(font.min(i64::from(i32::MAX)) as i32)
    }
}

/// 在覆盖层上开一个文字输入框（原生 EDIT，自带中文输入法）。落点存的是选区本地坐标。
pub(super) unsafe fn open_text_edit(overlay: HWND, x: i32, y: i32) {
    unsafe {
        let old = SNIP
            .lock()
            .map(|s| (s.text_edit, s.text_at))
            .unwrap_or((0, (0, 0)));
        if old.0 != 0 {
            // 上一个框还挂着：先把它打好的字落下来再收（旧版靠 blur 提交，直接 DestroyWindow
            // 会把已经打进去的那行字吃掉——点在画布上本来是"换个地方再写一条"的意思）
            finish_text_edit(HWND(old.0 as *mut core::ffi::c_void), old.1, true);
            // 旧框已经销毁；即使下面 CreateWindowEx 失败，也不能让 text_edit 继续指着
            // 一个不存在的句柄。
            if let Ok(mut s) = SNIP.lock() {
                if s.text_edit == old.0 {
                    s.text_edit = 0;
                    s.text_at = (0, 0);
                }
            }
        }
        let (sel, requested_font) = SNIP
            .lock()
            .map(|s| (s.sel, s.font))
            .unwrap_or(((0, 0, 400, 260), 30));
        let font = ui(requested_font);
        let ((x, y, width, height), max_units) = text_edit_box(sel, (x, y), font);
        let (sl, st) = (sel.0, sel.1);
        let cls = HSTRING::from("EDIT");
        let empty = HSTRING::from("");
        let created = CreateWindowExW(
            WS_EX_NOPARENTNOTIFY,
            &cls,
            &empty,
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | 0x0080), // WS_CHILD | VISIBLE | ES_AUTOHSCROLL
            x,
            y,
            width,
            height,
            Some(overlay),
            None,
            None,
            None,
        );
        if let Ok(h) = created {
            let f = mark_text_font(font);
            SendMessageW(h, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
            SendMessageW(h, EM_LIMITTEXT, Some(WPARAM(max_units)), Some(LPARAM(0)));
            let _ = SetWindowSubclass(h, Some(text_edit_proc), 7, 0);
            let _ = SetFocus(Some(h));
            if let Ok(mut s) = SNIP.lock() {
                s.text_edit = h.0 as isize;
                s.text_at = (x - sl, y - st);
            }
        }
    }
}

/// EDIT 的子类过程：Enter 提交、Esc 只丢这一条文字、失焦按提交算（旧版 blur 就落字）。
pub(super) unsafe extern "system" fn text_edit_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_KEYDOWN if w.0 == 0x0D || w.0 == 0x1B => {
                let code = if w.0 == 0x0D { 1 } else { 2 };
                if let Ok(parent) = GetParent(hwnd) {
                    let _ = PostMessageW(
                        Some(parent),
                        WM_EDIT_DONE,
                        WPARAM(code),
                        LPARAM(hwnd.0 as isize),
                    );
                }
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                // 只有**打过字**的失焦才当提交。空框的失焦不提交也不销毁：
                // 隔壁那颗行内重命名的 EDIT 实测过"刚建出来就收到一次假 WM_KILLFOCUS"
                // （main.rs 里那条注释，2026-10-26），照这里无条件收就会把刚点开的输入框
                // 当场毁掉——症状是"文字工具点了没框"。真要把空框丢掉，用 Esc。
                if GetWindowTextLengthW(hwnd) > 0 {
                    if let Ok(parent) = GetParent(hwnd) {
                        let _ = PostMessageW(
                            Some(parent),
                            WM_EDIT_DONE,
                            WPARAM(1),
                            LPARAM(hwnd.0 as isize),
                        );
                    }
                }
                LRESULT(0)
            }
            WM_CHAR if w.0 == 0x0D || w.0 == 0x1B => LRESULT(0),
            // 敲字也算"人还在"：这些键落在子窗口身上，覆盖层自己一条 WM_KEYDOWN 都收不到。
            // 不补这一下，认真打一行标题超过 180 秒的人会被闲置闸连框带字一起掐掉。
            WM_KEYDOWN | WM_CHAR => {
                if let Ok(mut s) = SNIP.lock() {
                    s.last_input = Some(Instant::now());
                }
                DefSubclassProc(hwnd, msg, w, l)
            }
            _ => DefSubclassProc(hwnd, msg, w, l),
        }
    }
}

pub(super) unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let window_dc = BeginPaint(hwnd, &mut ps);
        // 一帧只取一次锁。以前这里先把整屏那两份缓冲各抄一遍再画，实测那一步独占
        // 3.5 毫秒（1920x1080 一帧就是 8 MB × 2），是"选区跟不上手"的主项；而覆盖层的
        // 消息与改状态的消息在同一条线程上，画完就放锁，不存在举着锁跨线程等谁。
        let mut guard = match SNIP.lock() {
            Ok(s) => s,
            Err(_) => {
                let _ = EndPaint(hwnd, &ps);
                return;
            }
        };
        let snip = &mut *guard;
        let (bw, bh) = (snip.base_w, snip.base_h);
        if snip.base.is_empty() || bw <= 0 || bh <= 0 {
            // 冻结失败也要出声：一片深色比"看起来没反应"好判断
            let brush = CreateSolidBrush(COLORREF(0x0014_1414));
            let old = SelectObject(window_dc, brush.into());
            let _ = Rectangle(window_dc, 0, 0, bw.max(1), bh.max(1));
            SelectObject(window_dc, old);
            let _ = DeleteObject(brush.into());
            let _ = EndPaint(hwnd, &ps);
            return;
        }
        // 亮区：拖框中或选区已定用选区，Select 阶段用悬停命中的窗口
        let bright = bright_rect(&*snip);
        let content = frame_content(&*snip);
        let fresh = !snip.back.fits(bw, bh);
        let region = if snip.presented_all && !fresh {
            clamp_rect(union_rect(snip.frame_dirty, content), bw, bh)
        } else {
            (0, 0, bw, bh)
        };
        snip.frame_dirty = content;
        // 双缓冲：先合成进内存位图，最后一把 `BitBlt` 交给窗口 —— 窗口每帧只被碰一次，
        // 合成器就不会在"压暗画完、亮区还没画"那一瞬把屏幕取走（旧写法每帧两次全屏推送，
        // 那中间的一帧就是用户看到的闪）。建不出来才退回直接画窗口。
        let back = back_acquire(&mut snip.back, bw, bh);
        let hdc = match back {
            Some((m, _)) => m,
            None => window_dc,
        };
        match back {
            Some((_, bits)) => {
                let moved = compose_into_region(
                    std::slice::from_raw_parts_mut(bits, (bw as usize) * (bh as usize) * 4),
                    &snip.base,
                    &snip.dim,
                    bright,
                    region,
                    bw,
                    bh,
                );
                snip.last_moved = moved;
            }
            None => blit_bgra(hdc, &snip.dim, bw, bh, 0, 0),
        }
        let composed = back.is_some();
        let base: &[u8] = &snip.base;
        let pen_pts = &snip.pen_pts;
        let (sel, phase, drag, cur, origin) =
            (snip.sel, snip.phase, snip.drag, snip.cur, snip.origin);
        // 重新框选拖动中旧标注按新框原点重画会整体错位；先不画，但状态里的 marks
        // 原样留着——捕获丢失时还要退回旧选区与旧标注（见 apply_drag_without_button）。
        let marks: &[Mark] = if marks_visible(drag) {
            &snip.marks
        } else {
            &[]
        };
        let (tool, color, width, font, selected) =
            (snip.tool, snip.color, snip.width, snip.font, snip.selected);
        let notice = snip.notice.as_deref();
        if let Some(rc) = bright {
            let rg = CreateRectRgn(rc.0, rc.1, rc.2, rc.3);
            let _ = SelectClipRgn(hdc, Some(rg));
            if !composed {
                blit_bgra(hdc, base, bw, bh, 0, 0);
            }
            // 已画的标注：与烤图同一条路（色块/马赛克按像素算，其余走 GDI）
            for m in marks {
                draw_live(hdc, base, bw, bh, rc, m);
            }
            // 选中的那一笔套一个白框：只在屏上画，不进合成结果
            if let Some(i) = selected {
                if let Some(m) = marks.get(i) {
                    if let Some((l, t, r, b)) = mark_bbox(m) {
                        let pen = CreatePen(PS_SOLID, 1, COLORREF(0x00FF_FFFF));
                        let oldp = SelectObject(hdc, pen.into());
                        let null = GetStockObject(NULL_BRUSH);
                        let oldb = SelectObject(hdc, null);
                        let pad = ui(3);
                        let _ = Rectangle(
                            hdc,
                            rc.0 + l - pad,
                            rc.1 + t - pad,
                            rc.0 + r + pad,
                            rc.1 + b + pad,
                        );
                        SelectObject(hdc, oldb);
                        SelectObject(hdc, oldp);
                        let _ = DeleteObject(pen.into());
                        // 角上有四个小白块：不看也知道能拖哪里（与选区手柄同一形状，小一档）
                        let mut last_handle: Option<(i32, i32)> = None;
                        for (hx, hy) in endpoint_points(m).unwrap_or([(0, 0); 4]) {
                            // 箭头/画笔只有两个真端点，四个槽里后两槽是前两槽的备份：
                            // 相邻同点只画一个方块（两槽的差值就是手握手柄的命中口径）。
                            if last_handle == Some((hx, hy)) {
                                continue;
                            }
                            last_handle = Some((hx, hy));
                            let brush = CreateSolidBrush(COLORREF(0x00FF_FFFF));
                            let old = SelectObject(hdc, brush.into());
                            let hp = CreatePen(PS_SOLID, 1, COLORREF(ACCENT));
                            let oldpen = SelectObject(hdc, hp.into());
                            let half = ui(3);
                            let _ = Rectangle(
                                hdc,
                                rc.0 + hx - half,
                                rc.1 + hy - half,
                                rc.0 + hx + half,
                                rc.1 + hy + half,
                            );
                            SelectObject(hdc, oldpen);
                            SelectObject(hdc, old);
                            let _ = DeleteObject(hp.into());
                            let _ = DeleteObject(brush.into());
                        }
                    }
                }
            }
            // 正在拖的那一笔
            if let Some((Drag::Mark, sx, sy)) = drag {
                let st = Style {
                    rgb: color,
                    w: ui(width),
                    font: ui(font),
                };
                if tool == 3 {
                    // 马赛克的实时预览只画虚线感的空心框：格子平均留给出图那一步
                    let (l, t) = (sx.min(cur.0), sy.min(cur.1));
                    let (r, b) = (sx.max(cur.0), sy.max(cur.1));
                    let p = CreatePen(PS_SOLID, 1, COLORREF(ACCENT));
                    let oldp = SelectObject(hdc, p.into());
                    let null = GetStockObject(NULL_BRUSH);
                    let oldb = SelectObject(hdc, null);
                    let _ = Rectangle(hdc, l, t, r, b);
                    SelectObject(hdc, oldb);
                    SelectObject(hdc, oldp);
                    let _ = DeleteObject(p.into());
                } else if let Some(sh) = shape_from_drag(tool, (sx, sy), cur, pen_pts, rc) {
                    draw_live(
                        hdc,
                        base,
                        bw,
                        bh,
                        rc,
                        &Mark {
                            shape: sh,
                            style: st,
                        },
                    );
                }
            }
            // 选区外框 + 手柄：**先退出裁剪区**再画。
            // `SelectClipRgn(hdc, None)` 才是"回到可见区域"；别拿 `GetClipRgn` 复制出来的那份去
            // 恢复 —— BeginPaint 的 DC 上它常返回 0 且区域是**空的**，选回去等于把边框、手柄、
            // 尺寸读数与整条工具条全部裁掉（这条由屏上探针逮到：整幅里一个橙/白像素都没有）。
            let _ = SelectClipRgn(hdc, None);
            let _ = DeleteObject(rg.into());
            // 尺寸读数先画：它的深色底盒会从选区上沿往下压几个像素，后画的话会把左上角
            // 那颗手柄糊掉（屏上探针量到那颗是 [0,0,0]）。
            draw_chip(
                hdc,
                rc.0,
                rc.1 - ui(24),
                &format!("{} × {}", rc.2 - rc.0, rc.3 - rc.1),
                0x00FF_FFFF,
            );
            let pen = CreatePen(PS_SOLID, ui(2).max(1), COLORREF(ACCENT));
            let oldp = SelectObject(hdc, pen.into());
            let null = GetStockObject(NULL_BRUSH);
            let oldb = SelectObject(hdc, null);
            let _ = Rectangle(hdc, rc.0, rc.1, rc.2, rc.3);
            SelectObject(hdc, oldb);
            SelectObject(hdc, oldp);
            let _ = DeleteObject(pen.into());
            if phase == Phase::Adjust {
                let half = ui(HANDLE_PX) / 2;
                for (hx, hy) in handle_points(rc) {
                    let brush = CreateSolidBrush(COLORREF(0x00FF_FFFF));
                    let old = SelectObject(hdc, brush.into());
                    let hp = CreatePen(PS_SOLID, 1, COLORREF(ACCENT));
                    let oldpen = SelectObject(hdc, hp.into());
                    let _ = Rectangle(hdc, hx - half, hy - half, hx + half, hy + half);
                    SelectObject(hdc, oldpen);
                    SelectObject(hdc, old);
                    let _ = DeleteObject(hp.into());
                    let _ = DeleteObject(brush.into());
                }
            }
        }
        if phase == Phase::Adjust {
            draw_bar(
                hdc,
                sel,
                bw,
                bh,
                (tool, color, width, font),
                &mut snip.geom_sel,
            );
        }
        // 出图没成的那句写在选区上沿外面（贴到屏幕顶就改画在选区里侧）：这一句是给人看的，
        // 只在日志里出声等于没出声——覆盖层正是为它才不退的。
        if let Some(msg) = notice {
            let ny = if sel.1 - ui(48) >= 0 {
                sel.1 - ui(48)
            } else {
                sel.1 + ui(26)
            };
            draw_chip(hdc, sel.0, ny, msg, rgb(255, 60, 60));
        }
        if phase == Phase::Select && drag.is_none() {
            draw_chip(
                hdc,
                ui(24),
                ui(COORD_Y),
                &format!("屏幕 {},{}", origin.0 + cur.0, origin.1 + cur.1),
                rgb(120, 255, 224),
            );
            draw_chip(
                hdc,
                ui(24),
                ui(COORD_Y + CHIP_MAX_H + 8),
                "拖框选区 · 单击选窗口 · 右键或 Esc 取消 · 定下后可用方向键挪 1 像素",
                0x00FF_FFFF,
            );
        }
        // 整帧一次交出去：只把窗口真正要重画的那块从内存位图搬上窗口。
        // 这一把之前窗口上还是上一帧的完整画面 —— 不存在"暗的一帧"或"半张图的一帧"。
        if let Some((m, _)) = back {
            // 只交「这一帧真的动过」的那一块与窗口要重画的那一块的交集：
            // 窗口其余部分表面上的像素还是上一帧交出去的那一份，而那些地方这一帧没改。
            let pr = (
                ps.rcPaint.left.max(region.0),
                ps.rcPaint.top.max(region.1),
                ps.rcPaint.right.min(region.2),
                ps.rcPaint.bottom.min(region.3),
            );
            let (rw, rh) = (pr.2 - pr.0, pr.3 - pr.1);
            if rw > 0 && rh > 0 {
                let _ = BitBlt(window_dc, pr.0, pr.1, rw, rh, Some(m), pr.0, pr.1, SRCCOPY);
                // 只有**整扇窗口都被交过**，才可以说"范围外那些格子表面上的像素是可信的"：
                // 隐藏态预画那一把 `BeginPaint` 可能给一个空区域，那一把什么都没交出去，
                // 就把闩挂上等于把没画过的表面当成画过了（窗口出现时看见的就是那种表面）。
                if rw >= bw && rh >= bh {
                    snip.presented_all = true;
                }
            }
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

/// 抓一块屏幕（BGRA、自上而下）。冻结整块虚拟屏与调试钩子共用这一份。
///
/// 走的是"位图直接落进 DIB 段"那一条：旧写法是 BitBlt 到兼容位图、再 `GetDIBits` 搬第二遍，
/// 而 `GetDIBits` 那一步是带着格式转换过的复制 —— 实测 1920x1080 整屏要 28.4 毫秒，
/// 是"按下热键到画面出来"这一段的头一号开销。现在是一次 BitBlt + 一次 memcpy。
/// 换法的正确性不由我口头保证：`grab_path_matches_the_old_getdibits_route` 那条屏上探针
/// 拿旧写法当对照，**逐字节比过两份抓屏结果**才敢这么写。
pub fn grab_rect(x: i32, y: i32, w: i32, h: i32) -> std::result::Result<Vec<u8>, String> {
    if w <= 0 || h <= 0 {
        return Err(format!("选区太小：{w}×{h}"));
    }
    unsafe {
        let screen = GetDC(None);
        if screen.0.is_null() {
            return Err("拿不到屏幕 DC".into());
        }
        let info = BITMAPINFO {
            // 负高度 = 自上而下：读回来的行序与屏幕一致，后面所有换算都按这一条走。
            bmiHeader: focusflow_core::capture::win::dib_header(w as u32, h as u32),
            ..Default::default()
        };
        let mut pv: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = match CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut pv, None, 0) {
            Ok(d) => d,
            Err(_) => {
                ReleaseDC(None, screen);
                return Err("建 DIB 段没成".into());
            }
        };
        if pv.is_null() {
            let _ = DeleteObject(dib.into());
            ReleaseDC(None, screen);
            return Err("DIB 段没给像素指针".into());
        }
        let mem = CreateCompatibleDC(Some(screen));
        let old = SelectObject(mem, dib.into());
        let ok = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY).is_ok();
        let need = (w as usize) * (h as usize) * 4;
        let buf = std::slice::from_raw_parts(pv as *const u8, need).to_vec();
        SelectObject(mem, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !ok {
            return Err("BitBlt 没成功".into());
        }
        Ok(buf)
    }
}

pub(super) fn virtual_origin() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        )
    }
}
