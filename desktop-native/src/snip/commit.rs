//! 出图与保存回执（从 `snip.rs` 抽出，逻辑未改）。
//!
//! 选区 + 标注合成最终像素、按 `out_name` 落盘（重名试 100 次）、剪贴板/贴图两条出口的回执，
//! 以及「快速出图失败 ⇒ 这一场事实上已变成标注场」的回退。所见即所得靠 `baked_selection`
//! 与屏上预览共用同一条合成路。
use super::*;

// ===== 出图 =====

/// 把当前会话的选区与标注合成出最终像素（屏上预览与出图共用这一条合成路）。
/// 返回烤好的 BGRA（自上而下）与宽高；没有有效选区、或选区越出冻结画面都回 `None`。
///
/// 单独成一段是为了"所见即所得"能被机器判：屏上探针拿这一刻的像素写进**临时目录**再解回来对，
/// 不必碰真实的 `data/screenshots`，也不必覆盖用户的剪贴板（那两条只能在独立进程里跑）。
/// `Ok(None)` = 没有有效选区/越出冻结画面；`Err` = GDI 合成失败（不能拿原图冒充成品）。
pub(super) fn baked_selection() -> std::result::Result<Option<(Vec<u8>, i32, i32)>, String> {
    let (base, base_w, sel, marks) = match SNIP.lock() {
        Ok(s) => (s.base.clone(), s.base_w, s.sel, s.marks.clone()),
        Err(_) => return Ok(None),
    };
    let (l, t, r, b) = sel;
    let (w, h) = (r - l, b - t);
    if w < MIN_SEL || h < MIN_SEL || base.is_empty() {
        tracing_note("截图取消：没有有效选区");
        return Ok(None);
    }
    match crop_rect(&base, base_w, l, t, w, h) {
        Some(img) => render_marks(&img, w, h, &marks).map(|buf| Some((buf, w, h))),
        None => {
            tracing_note("截图失败：选区越出冻结画面");
            Ok(None)
        }
    }
}

/// BGRA → PNG 字节（走 core 那一份：alpha 钉成 255，否则写出来是一张全透明的图）。
pub(super) fn png_bytes(buf: &[u8], w: i32, h: i32) -> std::result::Result<Vec<u8>, String> {
    let mut rgba = buf.to_vec();
    focusflow_core::capture::bgra_to_rgba(&mut rgba);
    focusflow_core::capture::encode_png(&rgba, w as u32, h as u32)
}

/// 撞车时往后挪后缀的上限：够同秒连按很多次，又不至于把一次磁盘错误拖成长循环。
pub(super) const SNIP_NAME_TRIES: usize = 100;

/// 把已编好的 PNG 落进 `dir`，返回写出去的路径。
///
/// 目录由调用方给：产品用 `screenshots_dir()`，屏上探针用临时目录。
pub(super) fn write_png_named(
    dir: &std::path::Path,
    png: &[u8],
    w: i32,
    h: i32,
) -> std::result::Result<std::path::PathBuf, String> {
    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
    write_png_listing(dir, png, w as u32, h as u32, &ts, list_dir_names(dir))
}

/// 目录里现有的名字。`None` = **这一问没答上来**（`read_dir` 失败：备份正握着目录、
/// 共享冲突、权限），它与"目录里是空的"是两件事，不许折成一样。
pub(super) fn list_dir_names(dir: &std::path::Path) -> Option<Vec<String>> {
    let rd = std::fs::read_dir(dir).ok()?;
    Some(
        rd.filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
            .collect(),
    )
}

/// 真正落盘那一步。**清单不可信时也不许盖掉已经在盘上的那一张。**
///
/// 文件名带宽高（`snip_<时间戳>_<宽>x<高>.png`），同秒连按靠 `_2` 区分 ——
/// 只到秒的旧命名会让两张同名互相覆盖，连按两次只剩一张。
///
/// 从前这里只有一条路：`read_dir(...).unwrap_or_default()` 把"读不到"折成"目录里什么都没有"，
/// 于是同名的先例看不见，而下一句 `fs::write` 是 truncate —— 上一张截图被这一张整个盖掉，
/// 日志与回执说的却是「截图已保存：<同一个路径>」。文件名带宽高、同秒连按靠 `_2` 区分，
/// 判的都是"清单读得到"这一条前提。
///
/// 最后一道防线不是信清单，是 `create_new`：名字被占了就按 `unique_name` 那套写法往后挪一个
/// 后缀（与 `out_name` 同一个出处，不另起第三套命名），挪到 [`SNIP_NAME_TRIES`] 个还没空位
/// 就报错，绝不回头去盖。`ts` 与清单都做成参数，是为了让"清单读不到"这一档能被用例造出来
/// —— 真把 `read_dir` 弄失败在这台机器上不稳定。
pub(super) fn write_png_listing(
    dir: &std::path::Path,
    png: &[u8],
    w: u32,
    h: u32,
    ts: &str,
    listing: Option<Vec<String>>,
) -> std::result::Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("建目录失败：{e}"))?;
    let mut known: Vec<String> = listing.unwrap_or_default();
    for _ in 0..SNIP_NAME_TRIES {
        // 名字只有这一把尺子（`out_name`）：后缀写法与那条"同秒连按"的既有用例同源
        let name = out_name(ts, w, h, &known);
        let path = dir.join(&name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                use std::io::Write;
                if let Err(e) = f.write_all(png) {
                    // create_new 已经把目标名占出来了；只写了一半/写失败时不能把
                    // 半截或 0 字节的 snip_*.png 留在截图目录里冒充一张正常截图。
                    drop(f);
                    let _ = std::fs::remove_file(&path);
                    return Err(format!("写盘失败：{e}"));
                }
                return Ok(path);
            }
            // 清单说没有、盘上却已经有一个 ⇒ 清单不可信（读失败，或刚被别的进程写过）
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => known.push(name),
            Err(e) => return Err(format!("写盘失败：{e}")),
        }
    }
    Err(format!(
        "写盘失败：{ts} 那一张往后 {SNIP_NAME_TRIES} 个名字都被占了，这一张没落盘（也没有盖掉任何一张）"
    ))
}

/// 一次出图之后覆盖层留不留，只看这两件事的成败。
///
/// 病状是"失败了却不吭声，还顺手把唯一一次重试机会关掉"：原来无论成败都 `DestroyWindow`，
/// 写盘失败只在日志里留一行，屏上什么都没了——人只知道"没截到"，不知道为什麼，也无法再按一次。
/// 落盘失败 ⇒ 这张图真的没留下，必须留在覆盖层上让他再试；只丢剪贴板 ⇒ 文件已在，
/// 但"以为复制上了"会让他粘到别处才发现是空的，所以也要说出来。
pub fn commit_verdict(
    save: std::result::Result<(), String>,
    clip: std::result::Result<(), String>,
) -> Verdict {
    match (save, clip) {
        (Ok(()), Ok(())) => Verdict::Done,
        (Err(e), _) => Verdict::Stay(format!("没存盘：{e} —— 改好了再按 Enter，Esc 放弃")),
        (Ok(()), Err(e)) => Verdict::Stay(format!("已存盘，但剪贴板没进去：{e} —— Enter 再试")),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// 两件事都成：覆盖层可以退了
    Done,
    /// 有一件没成：覆盖层留着，把这句原因写在屏上
    Stay(String),
}

/// 松手那一下的三种结局（旧 Webview 版同一口径）：**拖够了就出图**、**没拖够但压着别的窗口
/// 就截那个窗口**、**两边都不成才算这次取消**。
///
/// 写成纯函数是因为这两条边界都容易在改动里被写反：差一个像素就不算"框住"，
/// 而"随手一按"绝不该等于"取消"——那正是用户想要的"截这个窗口"。拖够时优先出图，
/// 否则人拖完框手一抖压到别的窗口，选区会被换掉。
pub fn release_outcome(sel: (i32, i32, i32, i32), hit: Option<(i32, i32, i32, i32)>) -> Release {
    if sel.2 - sel.0 >= MIN_DRAG && sel.3 - sel.1 >= MIN_DRAG {
        Release::Commit
    } else if let Some(rc) = hit {
        Release::PickWindow(rc)
    } else {
        Release::Cancel
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Release {
    /// 拖出来的区域够大：按现在这套去向出图
    Commit,
    /// 没拖出区域但压着一个窗口：把它当选区
    PickWindow((i32, i32, i32, i32)),
    /// 两边都不成：这次截图取消
    Cancel,
}

/// 出图成了之后给状态读数那一行的话：文件名、尺寸、第二个去处。
///
/// 旧 Webview 版是主窗口一个 toast 说同一件事（`snip-done`），原生没有 toast——用它已有那条
/// 状态读数，"周报已生成 / 备份失败：…" 已经显示在那儿。写成纯函数是因为这句话要能被断言：
/// 只写在日志里的话，用户永远得自己去翻。
pub fn snip_receipt(file: &str, w: i32, h: i32, pinned: bool) -> String {
    // 走到这句话时"落盘 + 进剪贴板"两件都已确认成了（`pin` 那条还多钉了一张），
    // 所以话里的每一样都得说，也别多出没做的那样。
    let tail = if pinned { "，并钉在桌面上" } else { "" };
    format!("截图已存 {file}（{w}x{h}），同时复制到剪贴板{tail}")
}

/// 贴图（钉在桌面上）那一条的成交句：三件事各自成没成，按真的说。
///
/// 从前这一支只看 `saved` 有没有值，只要文件落了就直接交回 `snip_receipt(.., pinned=true)`，
/// 而那句写着「同时复制到剪贴板」。别的程序正握着剪贴板时
/// （`write_image_to_clipboard` 重试 5×50ms 就放弃）盘上文件成了、钉也成了，
/// 屏上却说"复制了"——用户到聊天框里粘，粘出来是空的，而覆盖层已经退了、重试那一按也没了。
/// 反过来文件没落时 `saved` 是 None，屏上一句都不说（贴图走的是 Done），
/// 只剩一条默认不开的 `trace_log`。
///
/// `pin_err` 是**钉这一次**的结局：到十二张上限、或建窗失败时它一张都没钉上。
/// 那一支不能再念「钉在桌面上」，否则桌面上没有、屏上说有 —— 与上面那句假话同族。
pub fn pin_receipt(
    saved_name: Option<&str>,
    save_err: Option<&str>,
    clip_err: Option<&str>,
    pin_err: Option<&str>,
    w: i32,
    h: i32,
) -> String {
    // 贴图那一步没成（到上限 / 建窗失败）：这一支里**一个"钉在桌面"都不许有**。
    // 从前 `open_pin` 的返回值被丢掉，于是十二张贴图时屏上说"钉在桌面上"，
    // 桌面上却一张新的都没有；文件与剪贴板也没成时，最后那张图连个去处都没有。
    if let Some(pe) = pin_err {
        return match (saved_name, save_err, clip_err) {
            (Some(name), None, None) => {
                format!("截图已存 {name}（{w}x{h}），但没钉到桌面上：{pe}（文件与剪贴板都在）")
            }
            (Some(name), None, Some(e)) => {
                format!("截图已存 {name}（{w}x{h}）；没钉到桌面上：{pe}；复制到剪贴板也没成：{e}")
            }
            (None, Some(e), None) => {
                format!("图没存下来：{e}；也没钉到桌面上：{pe}（剪贴板里有这张图，粘到别处还能用）")
            }
            (None, Some(e), Some(c)) => {
                format!("图没存下来：{e}；复制到剪贴板也没成：{c}；贴图也没钉上：{pe}")
            }
            _ => {
                format!("贴图这一步没能确认：文件与剪贴板两边都没交回结果；钉到桌面上也没成：{pe}")
            }
        };
    }
    match (saved_name, save_err, clip_err) {
        // 三件都成：还是那句既有写法（尺寸、文件名、两个去处都在）
        (Some(name), None, None) => snip_receipt(name, w, h, true),
        (Some(name), None, Some(e)) => format!(
            "截图已存 {name}（{w}x{h}），并钉在桌面上；复制到剪贴板没成：{e}（粘到别处拿不到这张图）"
        ),
        (None, Some(e), None) => format!(
            "图没存下来：{e}（已经钉在桌面上：可拖动/滚轮缩放；关掉这张贴图就没有别的副本了；要留文件就修好那一处再截一次）"
        ),
        (None, Some(e), Some(c)) => format!(
            "图没存下来：{e}；复制到剪贴板也没成：{c}（只有钉在桌面上这张成了：先别关它，关掉就没有别的副本了）"
        ),
        // 落盘失败时 `saved_name` 必是 None、`save_err` 必是 Some：剩下这一支是
        // "什么都没成却说不出为什么"，宁可念一句没成，也不许编一句成。
        _ => "贴图这一步没能确认：文件与剪贴板两边都没交回结果（钉在桌面上可拖动缩放，关掉就没了）".to_string(),
    }
}

/// 一次出图：合成 → 落盘 → 进剪贴板（CF_DIB 与 `PNG` 两份，编码只做一次）。
/// `pin` = 顺手把这一张钉在桌面上（不再多落一个文件）。
///
/// 去向由调用方给：产品传真实的 `screenshots_dir()` 且 `clipboard = true`；
/// 屏上探针传一个临时目录且 `clipboard = false`——那条路不许往用户目录里写，
/// 也不许盖掉用户的剪贴板（这两件事只能在独立进程的验收套件里判）。
/// `clipboard = false` 时那一路当作成功，判的就只是"落盘成不成"这一半。
pub(super) fn commit_into(dir: &std::path::Path, clipboard: bool, pin: bool) -> Verdict {
    let (origin, sel, owner) =
        SNIP.lock()
            .map(|s| (s.origin, s.sel, s.owner))
            .unwrap_or(((0, 0), (0, 0, 0, 0), 0));
    let (buf, w, h) = match baked_selection() {
        Ok(Some(v)) => v,
        Ok(None) => {
            return Verdict::Stay("没有可出的图：先框一个区域，再按 Enter".to_string());
        }
        Err(e) => {
            // 合成失败不能退成原图继续写盘并报「已存」：留在覆盖层让用户重试。
            tracing_note(&format!("截图合成失败：{e}"));
            return Verdict::Stay(format!("图没编出来：{e}"));
        }
    };
    let png = match png_bytes(&buf, w, h) {
        Ok(p) => p,
        Err(e) => {
            tracing_note(&format!("截图编码失败：{e}"));
            return Verdict::Stay(format!("图没编出来：{e}"));
        }
    };

    // 落成的文件名要带给状态读数那句，所以先把它接住；绝对路径另外接一份给 CF_HDROP
    let png_hash = focusflow_core::clipboard::sha256_hex(&png);
    // 「落盘成、剪贴板没成」时覆盖层留着让人再按一次；同一张图再按不该在
    // screenshots/ 里多写一张。按 PNG 内容认：改了标注/选区哈希就变，照常写新的。
    let reusable = SNIP.lock().ok().and_then(|s| {
        s.saved_retry
            .as_ref()
            .filter(|r| r.png_hash == png_hash && r.abs.is_file())
            .map(|r| (r.name.clone(), r.abs.clone()))
    });
    let mut saved: Option<String> = None;
    let mut saved_abs: Option<std::path::PathBuf> = None;
    let save = match reusable {
        Some((name, abs)) => {
            tracing_note(&format!(
                "截图沿用已存的同一张图：{}（这一按只重试剪贴板）",
                abs.display()
            ));
            saved = Some(name);
            saved_abs = Some(abs);
            Ok(())
        }
        None => match write_png_named(dir, &png, w, h) {
            Ok(path) => {
                tracing_note(&format!("截图已保存：{} ({w}x{h})", path.display()));
                if let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
                    saved = Some(name.clone());
                    if let Ok(mut st) = SNIP.lock() {
                        st.saved_retry = Some(SavedRetry {
                            png_hash,
                            name,
                            abs: path.clone(),
                        });
                    }
                }
                saved_abs = Some(path);
                Ok(())
            }
            Err(e) => {
                tracing_note(&format!("截图写盘失败：{e}"));
                Err(e)
            }
        },
    };
    let clip = if !clipboard {
        Ok(())
    } else {
        match focusflow_core::capture::win::write_image_to_clipboard(
            &buf,
            w as u32,
            h as u32,
            &png,
            saved_abs.as_deref(),
        ) {
            Ok(formats) => {
                // 报的是**实际进去的那几种**：CF_HDROP 进不去时症状是"往文件夹里粘不出文件"，
                // 这一句要能看出它没进去。
                tracing_note(&format!(
                    "截图已进剪贴板：{w}x{h} {}",
                    if formats.is_empty() {
                        "（一种都没写进去）".to_string()
                    } else {
                        formats.join("+")
                    }
                ));
                Ok(())
            }
            Err(e) => {
                tracing_note(&format!("截图进剪贴板失败：{e}"));
                Err(e)
            }
        }
    };
    if pin {
        // 贴图这条以"钉上了"为成交：钉好的那张还在桌上可以拖动/缩放（关掉就没了），
        // 不该把覆盖层压着不放。
        // 但"成交"不等于"三件都成"——`commit_verdict` 上面那段自己写的规矩（只丢剪贴板也要
        // 说出来，因为"以为复制上了"会让他粘到别处才发现是空的）在这一支同样成立：
        // 从前这里只看 `saved` 有没有值，于是剪贴板没进去也照念「同时复制到剪贴板」，
        // 而文件没落时一句都不说（覆盖层已经退了，重试那一按也没了）。
        let pin_err = open_pin(buf, w, h, origin.0 + sel.0, origin.1 + sel.1).err();
        let save_err = save.as_ref().err().map(|s| s.as_str());
        let clip_err = clip.as_ref().err().map(|s| s.as_str());
        let msg = pin_receipt(
            saved.as_deref(),
            save_err,
            clip_err,
            pin_err.as_deref(),
            w,
            h,
        );
        // 文件没落、钉也没成 ⇒ 这一张连个去处都没有：覆盖层留着，"再按一次"才有落点。
        // 文件落了就照旧收场（那张文件已经在了，回执把没钉上的原因说清楚）。
        if pin_err.is_some() && saved.is_none() {
            return Verdict::Stay(msg);
        }
        crate::note_snip_result(HWND(owner as *mut core::ffi::c_void), msg);
        return Verdict::Done;
    }
    let v = commit_verdict(save, clip);
    // 成了才出声；没成走的是 `Stay` 那一路——那句原因由调用点在屏上写给用户看
    if let (Verdict::Done, Some(name)) = (&v, &saved) {
        crate::note_snip_result(
            HWND(owner as *mut core::ffi::c_void),
            snip_receipt(name, w, h, false),
        );
    }
    v
}

/// 出图并据此收场：成则关窗，败则把原因写在屏上、覆盖层留着等第二次 Enter。
/// 五个调用点（工具条"保存"与"贴图"、松手即存、Enter/Ctrl+S、P）都走这条，去向都是真实的。
#[cfg(not(test))]
pub(super) unsafe fn commit_and_close(hwnd: HWND, pin: bool) {
    let dir = focusflow_core::paths::screenshots_dir();
    commit_and_close_into(hwnd, pin, &dir, true);
}

/// 上面那条的实现体，只把"落到哪个目录、要不要动剪贴板"留给调用方。
/// 屏上探针要靠它端到端判"写盘失败不退、写成就退"这两条，而真实去向会往用户的
/// `data/screenshots` 落一张、还会盖掉他的剪贴板——那两件事只能在独立进程的验收套件里做。
pub(super) unsafe fn commit_and_close_into(
    hwnd: HWND,
    pin: bool,
    dir: &std::path::Path,
    clipboard: bool,
) {
    // 点击出图时 EDIT 的失焦回执可能还没处理：合成前同步落字。
    // 先取走身份，销毁输入框投来的旧 WM_EDIT_DONE 就不会重复落笔；失败重试也一样。
    let (edit, at) = SNIP
        .lock()
        .map(|mut s| (std::mem::take(&mut s.text_edit), s.text_at))
        .unwrap_or((0, (0, 0)));
    if edit != 0 {
        finish_text_edit(HWND(edit as *mut core::ffi::c_void), at, true);
    }
    match commit_into(dir, clipboard, pin) {
        Verdict::Done => {
            let _ = DestroyWindow(hwnd);
        }
        Verdict::Stay(msg) => {
            tracing_note(&format!("截图没出图：{msg}"));
            let mut owner = 0isize;
            if let Ok(mut s) = SNIP.lock() {
                s.notice = Some(msg.clone());
                // 快速那条本来"松手即存"就完事：正因为没存上才把它留在标注阶段，
                // 否则屏上没有一个"再试一次"的落点，等于把这句原因也一起吞了。
                demote_quick_to_annotate(&mut s);
                owner = s.owner;
            }
            // 同一句话也递给主窗口那条状态读数：覆盖层早晚要退，原因得留个影子
            crate::note_snip_result(HWND(owner as *mut core::ffi::c_void), msg);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// 快速出图失败之后，这一场**事实上已经变成标注场**：`phase`、`annotate` 与自退上限
/// 必须一起改。
///
/// `annotate` 少改一次的症状：用户腾好磁盘再框一个新区域，`finish_selection(annotate=false)`
/// 会**松手即存**；而在这之前顺手画的几笔正躺在 `marks` 里，会被按新选区原点烘进去 ——
/// 出来一张框对、笔错位的图。原来注释写着"这一场事实上已经变成标注场"，却只改了另外两位。
pub(super) fn demote_quick_to_annotate(s: &mut SnipState) {
    s.phase = Phase::Adjust;
    s.annotate = true;
    // pin 位不跟着清的话，退回来之后用户再框一个新选区，`finish_selection` 会又读到
    // 「贴图」立刻去钉——而那正是刚失败的那条路。
    s.pin = false;
    s.drag = None;
    // 快速那条只有 60 秒，不跟着改的话，用户还在读那句原因、还在腾磁盘，
    // 第一记定时器就把覆盖层收走了。
    s.ceiling_ms = snip_ceiling_ms(true);
}
