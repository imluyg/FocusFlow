use super::*;

fn mon(w: u32, h: u32) -> MonitorRect {
    MonitorRect::new(0, 0, w, h).unwrap()
}

#[test]
fn monitor_rect_rejects_zero_and_absurd_sizes() {
    assert!(MonitorRect::new(0, 0, 0, 1080).is_err());
    assert!(MonitorRect::new(0, 0, 1920, 0).is_err());
    assert!(MonitorRect::new(0, 0, 1_000_000, 100).is_err());
    assert_eq!(MonitorRect::new(0, 0, 32_768, 100).unwrap().width, 32_768);
}

#[test]
fn buffer_bytes_multiplies_by_four_and_negative_origin_is_kept() {
    let m = MonitorRect::new(-1920, 0, 1920, 1080).unwrap();
    assert_eq!(m.buffer_bytes().unwrap(), 1920 * 1080 * 4);
    assert_eq!(m.right(), 0);
    assert_eq!(m.x, -1920);
}

#[test]
fn shot_rejects_short_buffer() {
    let m = mon(4, 2);
    assert!(Shot::new(m, vec![0u8; 4 * 4 * 2 - 1]).is_err());
    assert!(Shot::new(m, vec![0u8; 4 * 4 * 2]).is_ok());
}

/// GDI 交回的 alpha 恒为 0。不钉成 255 就会写出全透明 PNG —— 尺寸正常、无错误、
/// 粘出去是黑的，这是本模块最难发现的一类失败。
#[test]
fn bgra_to_rgba_forces_opaque_alpha() {
    let mut buf = vec![0u8, 10, 20, 0, 255, 128, 1, 0];
    bgra_to_rgba(&mut buf);
    assert_eq!(buf, vec![20u8, 10, 0, 255, 1, 128, 255, 255]);
    assert!(buf.iter().skip(3).step_by(4).all(|&a| a == 255));
}

#[test]
fn bgra_to_rgba_leaves_ragged_tail_untouched() {
    let mut buf = vec![1u8, 2, 3, 4, 5];
    bgra_to_rgba(&mut buf);
    assert_eq!(buf, vec![3u8, 2, 1, 255, 5]);
}

#[test]
fn crop_extracts_the_right_pixels_by_row() {
    // 2x2 屏，每像素一个可辨认的标记值：左上 0、右上 1、左下 2、右下 3
    let px = |v: u8| vec![v, v, v, 0];
    let mut bgra = Vec::new();
    bgra.extend(px(0));
    bgra.extend(px(1));
    bgra.extend(px(2));
    bgra.extend(px(3));
    let shot = Shot::new(mon(2, 2), bgra).unwrap();

    let cropped = shot.crop(1, 1, 1, 1).unwrap();
    assert_eq!(cropped.bgra, px(3));
    assert_eq!((cropped.rect.width, cropped.rect.height), (1, 1));

    // 全屏覆盖必须逐字节相同
    let whole = shot.crop(0, 0, 2, 2).unwrap();
    assert_eq!(whole.bgra, shot.bgra);
}

#[test]
fn crop_refuses_out_of_range_instead_of_clamping() {
    let shot = Shot::new(mon(2, 2), vec![0u8; 2 * 2 * 4]).unwrap();
    assert!(shot.crop(1, 1, 2, 2).is_err());
    assert!(shot.crop(0, 0, 3, 1).is_err());
}

#[test]
fn crop_is_row_accurate_on_a_negative_origin_monitor() {
    // 副屏原点 x=-1920 不该影响裁剪：缓冲区原点始终是那块屏自己
    let rect = MonitorRect::new(-1920, 0, 4, 2).unwrap();
    let mut bgra = vec![0u8; 4 * 2 * 4];
    for (i, chunk) in bgra.chunks_mut(4).enumerate() {
        chunk[0] = i as u8;
    }
    let shot = Shot::new(rect, bgra).unwrap();
    let c = shot.crop(2, 1, 2, 1).unwrap();
    assert_eq!(c.bgra[0], 6);
    assert_eq!(c.bgra[4], 7);
}

#[test]
fn css_rect_to_physical_rounds_at_every_common_scale() {
    let m = mon(1920, 1080);
    let r = |x, y, w, h| CssRect { x, y, w, h };
    for (dpr, expect) in [(1.0f64, 100i32), (1.25, 125), (1.5, 150), (1.75, 175)] {
        let got = css_rect_to_physical(&r(0.0, 0.0, 100.0, 50.0), dpr, &m).unwrap();
        assert_eq!(got.width as i32, expect, "dpr={dpr}");
    }
    // 0.6 × 1.25 = 0.75 → round 成 1（不是截断成 0）
    let got = css_rect_to_physical(&r(0.6, 0.6, 1.0, 1.0), 1.25, &m).unwrap();
    assert_eq!(
        (got.x, got.y, got.width, got.height),
        (1, 1, 1, 1),
        "1px 选区在 125% 下不能算成 0"
    );
}

#[test]
fn css_rect_to_physical_normalizes_drag_from_bottom_right() {
    let m = mon(1920, 1080);
    let forward = css_rect_to_physical(
        &CssRect {
            x: 100.0,
            y: 200.0,
            w: 50.0,
            h: 40.0,
        },
        1.0,
        &m,
    )
    .unwrap();
    let backward = css_rect_to_physical(
        &CssRect {
            x: 150.0,
            y: 240.0,
            w: -50.0,
            h: -40.0,
        },
        1.0,
        &m,
    )
    .unwrap();
    assert_eq!(forward, backward);
}

#[test]
fn css_rect_to_physical_clamps_without_losing_the_last_pixel() {
    let m = mon(100, 100);
    // 右与下各超出 50
    let got = css_rect_to_physical(
        &CssRect {
            x: 60.0,
            y: 60.0,
            w: 90.0,
            h: 90.0,
        },
        1.0,
        &m,
    )
    .unwrap();
    assert_eq!((got.x, got.y), (60, 60));
    assert_eq!(
        (got.width, got.height),
        (40, 40),
        "钳到边界时应保住 100-60 而不是少一像素"
    );
    // 完全在屏外：给出合法的 1px，别 Err 让覆盖层白闪一下
    let off = css_rect_to_physical(
        &CssRect {
            x: 500.0,
            y: 500.0,
            w: 10.0,
            h: 10.0,
        },
        1.0,
        &m,
    )
    .unwrap();
    assert_eq!((off.width, off.height), (1, 1));
    assert!(off.x < 100 && off.y < 100);
}

#[test]
fn css_rect_to_physical_clamps_left_and_top_by_shrinking_not_shifting() {
    let m = mon(100, 100);
    // 左/上各越界 10：与屏的真实交集是 [0,40)x[0,30)。旧代码只把原点钳到 0、
    // 宽高仍是 50/40，等于把选区整体右下平移，多截进屏内 10 列/行。
    let got = css_rect_to_physical(
        &CssRect {
            x: -10.0,
            y: -10.0,
            w: 50.0,
            h: 40.0,
        },
        1.0,
        &m,
    )
    .unwrap();
    assert_eq!(
        (got.x, got.y, got.width, got.height),
        (0, 0, 40, 30),
        "左/上越界应按边界裁掉，而不是只钳原点"
    );
}

#[test]
fn css_rect_to_physical_rounds_edges_not_origin_and_width_separately() {
    let m = mon(100, 100);
    // dpr 1.25：左边界 0.4*1.25=0.5→round 1，右边界 (0.4+1.2)*1.25=2.0→round 2，
    // 宽度应为 1。旧代码 round(宽 1.2*1.25=1.5)=2，右边界落到 3，多出一列/行。
    let got = css_rect_to_physical(
        &CssRect {
            x: 0.4,
            y: 0.4,
            w: 1.2,
            h: 1.2,
        },
        1.25,
        &m,
    )
    .unwrap();
    assert_eq!(
        (got.x, got.y, got.width, got.height),
        (1, 1, 1, 1),
        "两条边各自 round 后再相减，而不是 round 原点 + round 宽高"
    );
}

#[test]
fn css_rect_to_physical_rejects_bogus_dpr_and_nan() {
    let m = mon(100, 100);
    for dpr in [0.0f64, -1.0, f64::NAN, f64::INFINITY] {
        assert!(
            css_rect_to_physical(
                &CssRect {
                    x: 0.0,
                    y: 0.0,
                    w: 10.0,
                    h: 10.0
                },
                dpr,
                &m
            )
            .is_err(),
            "dpr={dpr} 不该被接受"
        );
    }
    assert!(css_rect_to_physical(
        &CssRect {
            x: f64::NAN,
            y: 0.0,
            w: 10.0,
            h: 10.0
        },
        1.0,
        &m
    )
    .is_err());
    assert!(css_rect_to_physical(
        &CssRect {
            x: 0.0,
            y: 0.0,
            w: 0.5,
            h: 10.0
        },
        1.0,
        &m
    )
    .is_err());
}

#[test]
fn unique_name_appends_counter_from_the_supplied_listing() {
    let listing = vec![
        "snip_a.png".to_string(),
        "snip_a_2.png".to_string(),
        "unrelated.txt".to_string(),
    ];
    assert_eq!(unique_name("snip_b", "png", &listing), "snip_b.png");
    assert_eq!(unique_name("snip_a", "png", &listing), "snip_a_3.png");
    assert_eq!(unique_name("snip_a", "png", &[]), "snip_a.png");
}

#[test]
fn name_stem_carries_timestamp_and_size() {
    assert_eq!(
        name_stem("20260928_141530", 800, 600),
        "snip_20260928_141530_800x600"
    );
}

#[test]
fn encode_png_roundtrips_dimensions_and_keeps_alpha() {
    let mut rgba = vec![0u8; 4 * 3 * 2];
    for px in rgba.as_chunks_mut::<4>().0 {
        px[0] = 7;
        px[3] = 255;
    }
    let bytes = encode_png(&rgba, 3, 2).unwrap();
    assert_eq!(&bytes[1..4], b"PNG");

    let decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
    let mut reader = decoder.read_info().unwrap();
    assert_eq!((reader.info().width, reader.info().height), (3, 2));
    assert_eq!(reader.info().bit_depth, png::BitDepth::Eight);
    let first_row = &rgba[..3 * 4];
    for _ in 0..2 {
        let got = reader.next_row().unwrap().expect("还有行");
        assert_eq!(got.data(), first_row);
    }
    assert!(reader.next_row().unwrap().is_none());
}

/// 透明像素必须真的透明：哪天 alpha 被无条件钉成 255（比如在 encode 之前又跑了一遍
/// bgra_to_rgba），这条会红 —— 而"全透明的截图文件"正是本模块最贵的那种失败。
#[test]
fn encode_png_does_not_invent_alpha() {
    let rgba = vec![1u8, 2, 3, 0];
    let bytes = encode_png(&rgba, 1, 1).unwrap();
    let decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut row = vec![0u8; 4];
    let got = reader.next_row().unwrap().expect("有 1 行");
    row.copy_from_slice(got.data());
    assert_eq!(row, vec![1, 2, 3, 0]);
}

#[test]
fn encode_png_rejects_mismatched_buffer() {
    assert!(encode_png(&[0u8; 10], 3, 2).is_err());
    assert!(encode_png(&[0u8; 24], 1, 1).is_err());
}

// ---------- 标注层：解码 / 合成（M0 的地基） ----------

/// 现场编一张任意色型/位深的 PNG 喂解码器 —— 本仓不存外部图片文件（夹具的既有纪律）。
fn png_of(color: png::ColorType, depth: png::BitDepth, data: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(color);
        enc.set_depth(depth);
        let mut writer = enc.write_header().expect("写头");
        writer.write_image_data(data).expect("写数据");
    }
    out
}

/// 伪随机底图：值域压到 0..=199，alpha 一律 0（GDI 交回的就是 0）。
/// 上限不到 200 是有意的 —— 后面几条用例把「纯红」当作标注的记号，底图里不能撞到。
fn noise_bgra(w: u32, h: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity((w as usize) * (h as usize) * 4);
    let mut s = 0x2545_F491_u32;
    for _ in 0..(w as usize * h as usize) {
        s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let n = (s >> 16) as u8;
        v.extend_from_slice(&[n % 200, n / 2 % 200, n.wrapping_add(37) % 200, 0]);
    }
    v
}

#[test]
fn decode_png_rgba_roundtrips_this_repos_encoder() {
    let mut rgba = Vec::new();
    for i in 0..6u8 {
        rgba.extend_from_slice(&[10 + i, 200 - i, 40 + i, if i % 2 == 0 { 255 } else { 0 }]);
    }
    let bytes = encode_png(&rgba, 3, 2).unwrap();
    let (got, w, h) = decode_png_rgba(&bytes).unwrap();
    assert_eq!((w, h), (3, 2), "尺寸要照着 IHDR 报");
    assert_eq!(got, rgba, "编解码必须逐字节闭合");
    assert_eq!(
        got[7], 0,
        "透明格解码回来还是透明（当成不透明会把整张截图盖掉）"
    );
}

/// 垃圾输入要 `Err` 而不是 panic：release 是 panic=abort，崩一次就是整个程序没了。
#[test]
fn decode_png_rgba_rejects_garbage_instead_of_panicking() {
    let cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"nonsense".to_vec(),
        b"\x89PNG\r\n\x1a\n".to_vec(),
        vec![0u8; 4096],
    ];
    for bytes in cases {
        assert!(
            decode_png_rgba(&bytes).is_err(),
            "垃圾字节要报错，不能 panic 也不能返回半成品"
        );
    }
    // 截断的真 PNG：头能读、数据读不完 —— 同样只能 Err（半张标注层比不画更糟）
    let mut rgba = vec![0u8; 4 * 20 * 20];
    for px in rgba.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let full = encode_png(&rgba, 20, 20).unwrap();
    let truncated = full[..full.len() / 2].to_vec();
    assert!(
        decode_png_rgba(&truncated).is_err(),
        "截断的 PNG 不能返回半成品"
    );
}

#[test]
fn decode_png_rgba_rejects_other_color_types_and_depths() {
    let gray = png_of(
        png::ColorType::Grayscale,
        png::BitDepth::Eight,
        &[7, 8, 9, 10, 11, 12],
        3,
        2,
    );
    let e = decode_png_rgba(&gray).unwrap_err();
    assert!(e.contains("Grayscale"), "报错要把实际色型写进消息：{e}");

    let rgb = png_of(
        png::ColorType::Rgb,
        png::BitDepth::Eight,
        &[1, 2, 3, 4, 5, 6, 7, 8, 9],
        3,
        1,
    );
    let e = decode_png_rgba(&rgb).unwrap_err();
    assert!(e.contains("只支持"), "非 RGBA 要直接拒：{e}");

    let deep = png_of(
        png::ColorType::Rgba,
        png::BitDepth::Sixteen,
        &[0u8; 3 * 2 * 8],
        3,
        2,
    );
    let e = decode_png_rgba(&deep).unwrap_err();
    assert!(
        e.contains("16"),
        "16 位要出声（悄悄降到 8 位就是一次重采样）：{e}"
    );
}

#[test]
fn composite_over_blends_alpha_zero_half_and_full() {
    // 底色 BGRA (10, 20, 30) + alpha 0（GDI 的那第四字节）
    let mut dst = Vec::new();
    for _ in 0..3 {
        dst.extend_from_slice(&[10, 20, 30, 0]);
    }
    let mut layer = Vec::new();
    layer.extend_from_slice(&[255, 0, 0, 0]); // 全透明红
    layer.extend_from_slice(&[255, 0, 0, 128]); // 半透明红
    layer.extend_from_slice(&[255, 0, 0, 255]); // 不透明红
    composite_over(&mut dst, &layer, 3, 1).unwrap();

    assert_eq!(&dst[0..4], &[10, 20, 30, 0], "alpha=0 那一格必须逐字节不动");
    // 非预乘：src·a + dst·(255-a)，再 +127 除 255 取整。三格分别手算过：
    //   B = (0·128 + 10·127 + 127)/255 = 5
    //   G = (0·128 + 20·127 + 127)/255 = 10
    //   R = (255·128 + 30·127 + 127)/255 = 143
    assert_eq!(&dst[4..8], &[5, 10, 143, 0], "半透明要走非预乘混合");
    assert_eq!(&dst[8..12], &[0, 0, 255, 0], "alpha=255 就是整格覆盖");
    assert_eq!(
        dst[3], 0,
        "底图的 alpha 字节谁都不许改（CF_DIB 那份要看它）"
    );
}

/// 通道序是第一号坑：解码层是 RGBA、底图是 BGRA，写反了的图只是「颜色差一点」，
/// 谁也说不出哪里不对。只断 alpha 三档照不出红蓝互换，所以这里一路断到落盘那张 PNG。
#[test]
fn composite_over_puts_rgba_red_onto_bgra_blue() {
    let mut dst = vec![9u8, 9, 9, 0];
    composite_over(&mut dst, &[255, 0, 0, 255], 1, 1).unwrap();
    assert_eq!(
        &dst[..3],
        &[0, 0, 255],
        "页面画的纯红要落成 BGR (0,0,255)；落成 (255,0,0) 就是通道写反了"
    );
    assert_eq!(dst[3], 0);

    // 闭环：合成后的 BGRA 走产品那条路（bgra_to_rgba → encode → decode）颜色不该变
    let mut rgba = dst.clone();
    bgra_to_rgba(&mut rgba);
    assert_eq!(rgba, vec![255, 0, 0, 255], "绕一圈回到 RGBA 还是那抹红");
    let (back, w, h) = decode_png_rgba(&encode_png(&rgba, 1, 1).unwrap()).unwrap();
    assert_eq!((w, h), (1, 1));
    assert_eq!(back, rgba, "落盘的像素就是合成出来的那一份");
}

#[test]
fn composite_over_rejects_size_mismatch() {
    let mut dst = vec![0u8; 4 * 4 * 2];
    let before = dst.clone();
    assert!(composite_over(&mut dst, &[0u8; 4 * 4 * 2 - 4], 4, 2).is_err());
    assert!(composite_over(&mut dst, &[0u8; 4 * 4 * 3], 4, 2).is_err());
    assert!(composite_over(&mut dst, &[0u8; 4 * 4 * 2], 4, 3).is_err());
    assert_eq!(dst, before, "报错的那一次一个字节都不该落到 1:1 的画布上");
    let mut one = [0u8; 4];
    assert!(composite_over(&mut one, &[0u8; 4], 1, 1).is_ok());
}

/// M0 红线第一半：未被标注覆盖的像素必须逐字节相等。
#[test]
fn composite_over_leaves_every_uncovered_pixel_byte_identical() {
    let (w, h) = (40u32, 30u32);
    let base = noise_bgra(w, h);

    // 先测最纯的形式：整层全透明 ⇒ 底图一个字节都不动
    let transparent = vec![0u8; (w as usize) * (h as usize) * 4];
    let mut dst = base.clone();
    composite_over(&mut dst, &transparent, w, h).unwrap();
    assert_eq!(dst, base, "空标注层不许碰到底图任何一个字节");

    // 再测只画一小块：块外逐字节相等，块内逐字节等于覆盖值，且改动像素数刚好等于块面积
    let (x0, y0, bw, bh) = (12usize, 7usize, 5usize, 4usize);
    let mut layer = transparent.clone();
    for y in y0..(y0 + bh) {
        for x in x0..(x0 + bw) {
            let i = (y * w as usize + x) * 4;
            layer[i..i + 4].copy_from_slice(&[200, 30, 90, 255]);
        }
    }
    let mut dst = base.clone();
    composite_over(&mut dst, &layer, w, h).unwrap();

    let mut changed = 0usize;
    for (idx, (got, old)) in dst
        .as_chunks::<4>()
        .0
        .iter()
        .zip(base.as_chunks::<4>().0.iter())
        .enumerate()
    {
        let (x, y) = (idx % w as usize, idx / w as usize);
        let inside = x >= x0 && x < x0 + bw && y >= y0 && y < y0 + bh;
        if inside {
            assert_eq!(
                got,
                &[90, 30, 200, 0],
                "块内是不透明覆盖（BGR 换序、alpha 不动）"
            );
            changed += 1;
        } else {
            assert_eq!(got, old, "块外第 {x},{y} 格被标注层碰到了");
        }
    }
    assert_eq!(changed, bw * bh, "改动到的像素必须刚好是那一块的面积");
}

/// M0 红线第二半：标注位置在最终 PNG 里与页面所见误差 ≤1px。
/// 走的是真链路：带分数的 CSS 选区 → `css_rect_to_physical` → `crop` → 合成 → 编码 → 解码。
/// 画笔矩形的位置也同一个函数算（探针对照选区做差），不在用例里再写一套四舍五入。
#[test]
fn annotation_lands_where_the_page_drew_it() {
    let dpr = 1.5;
    let monitors = [mon(400, 300), MonitorRect::new(-1920, 0, 400, 300).unwrap()];
    for m in monitors {
        let sel = CssRect {
            x: 41.33,
            y: 23.67,
            w: 100.33,
            h: 60.67,
        };
        let sel_phys = css_rect_to_physical(&sel, dpr, &m).unwrap();
        let shot = Shot::new(m, noise_bgra(m.width, m.height)).unwrap();
        let cropped = shot
            .crop(
                sel_phys.x as u32,
                sel_phys.y as u32,
                sel_phys.width,
                sel_phys.height,
            )
            .unwrap();

        // 页面在选区内画的笔（CSS 相对选区原点）：换算成画布内的物理像素
        let pen = CssRect {
            x: sel.x + 10.5,
            y: sel.y + 7.25,
            w: 20.0,
            h: 12.0,
        };
        let pen_phys = css_rect_to_physical(&pen, dpr, &m).unwrap();
        let (bx, by) = (
            (pen_phys.x - sel_phys.x) as i64,
            (pen_phys.y - sel_phys.y) as i64,
        );
        let (bw, bh) = (pen_phys.width as i64, pen_phys.height as i64);
        assert!(bx >= 0 && by >= 0, "画笔必须落在选区画布内：{bx},{by}");

        let (cw, ch) = (sel_phys.width as usize, sel_phys.height as usize);
        let mut layer = vec![0u8; cw * ch * 4];
        for y in by..(by + bh) {
            for x in bx..(bx + bw) {
                let i = (y as usize * cw + x as usize) * 4;
                // 页面画的是纯红 RGBA
                layer[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
            }
        }

        let mut dst = cropped.bgra.clone();
        composite_over(&mut dst, &layer, sel_phys.width, sel_phys.height).unwrap();
        // 落盘那一步的形状：转 RGBA、alpha 钉 255 再编码 —— 桌面端落盘走的是
        // `desktop-native/src/main.rs` 的 `save_png`，那一份编出来的字节同一口径
        let mut encoded = dst.clone();
        bgra_to_rgba(&mut encoded);
        let png = encode_png(&encoded, sel_phys.width, sel_phys.height).unwrap();
        let (final_px, fw, fh) = decode_png_rgba(&png).unwrap();
        assert_eq!(
            (fw, fh),
            (sel_phys.width, sel_phys.height),
            "最终 PNG 的尺寸就是选区的物理尺寸"
        );

        // 量一遍标注块在最终 PNG 里的实际位置
        let mut min_x = usize::MAX;
        let mut min_y = usize::MAX;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut hits = 0usize;
        for (idx, px) in final_px.as_chunks::<4>().0.iter().enumerate() {
            if px != &[255, 0, 0, 255] {
                continue;
            }
            let (x, y) = (idx % cw, idx / cw);
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            hits += 1;
        }
        assert!(hits > 0, "最终 PNG 里一个标注像素都没有 —— 合成没生效");
        let report = format!(
            "屏 {}x{} 选区 {bw}x{bh} 标注块实测 ({min_x},{min_y})..({max_x},{max_y}) 期望 ({bx},{by})..({},{}), 命中 {hits}",
            m.width,
            m.height,
            bx + bw - 1,
            by + bh - 1
        );
        assert_eq!(hits, (bw * bh) as usize, "标注块像素数不符：{report}");
        assert_eq!(min_x as i64, bx, "左边界偏了：{report}");
        assert_eq!(min_y as i64, by, "上边界偏了：{report}");
        assert_eq!(max_x as i64, bx + bw - 1, "右边界偏了：{report}");
        assert_eq!(max_y as i64, by + bh - 1, "下边界偏了：{report}");

        // 红线第一半在这条链路末端再钉一次：块外逐字节等于未标注时那张
        let mut untouched = cropped.bgra.clone();
        bgra_to_rgba(&mut untouched);
        for (idx, (got, old)) in final_px
            .as_chunks::<4>()
            .0
            .iter()
            .zip(untouched.as_chunks::<4>().0.iter())
            .enumerate()
        {
            let (x, y) = (idx % cw, idx / cw);
            let inside = (x as i64) >= bx
                && (x as i64) < bx + bw
                && (y as i64) >= by
                && (y as i64) < by + bh;
            if !inside {
                assert_eq!(got, old, "标注块之外的一格被改了：屏 {:?} 处 {x},{y}", m.x);
            }
        }
    }
}

#[cfg(windows)]
mod on_windows {
    use std::time::Duration;

    use super::super::win;
    use windows::Win32::Graphics::Gdi::BI_RGB;

    /// 真机测量：抓一次鼠标所在屏，核对三件事是否落在同一个坐标系里 ——
    /// 显示器矩形、像素缓冲长度、虚拟屏幕并集。
    ///
    /// 没有可达桌面时（服务态/无会话）打印一行后跳过，不静默：这条用例覆盖的正是
    /// 纯函数测不到的那一段。运行方式 `cargo test -p focusflow-core --lib capture -- --nocapture`。
    #[test]
    fn grabbed_pixels_match_the_monitor_rect_one_to_one() {
        let report = format!(
            "DPI={} 主显物理={}x{} 虚拟屏幕={:?}",
            win::dpi_awareness_text(),
            win::desktop_caps_size().0,
            win::desktop_caps_size().1,
            win::virtual_screen()
        );
        let rect = match win::monitor_at_cursor() {
            Ok(r) => r,
            Err(e) => {
                println!("跳过真实截取：{e}｜{report}");
                return;
            }
        };
        let shot = win::grab(&rect).expect("真实截取失败");
        assert_eq!(
            shot.len(),
            rect.buffer_bytes().unwrap(),
            "BitBlt 行数与显示器矩形不符：{report}"
        );

        let vs = win::virtual_screen();
        if vs.width > 0 {
            assert!(
                rect.x as i64 >= vs.x as i64
                    && rect.y as i64 >= vs.y as i64
                    && rect.right() <= vs.right()
                    && rect.bottom() <= vs.bottom(),
                "显示器矩形跑出了虚拟屏幕并集：rect={rect:?} vs={vs:?}"
            );
            assert!(
                (rect.width as u64 * rect.height as u64) <= (vs.width as u64 * vs.height as u64),
                "单屏面积大于虚拟屏幕：rect={rect:?} vs={vs:?}"
            );
        }
        println!("实测：显示器 {rect:?} → {} 字节｜{report}", shot.len());
    }

    /// DPI 探针要问的是**自己**，不是别的进程的窗口。
    ///
    /// 上一版用 `GetWindowDpiAwarenessContext(GetDesktopWindow())`，问的是桌面窗口
    /// 所属线程 → 一个 PMv2 的进程被报成"未启用"，而上层把它当硬失败，六次截图六次被挡。
    /// 这条用例钉三件事：探针不依赖窗口存在（本测试进程就没建过窗口）、回的是认得的
    /// 状态名、`is_per_monitor_v2` 与该字符串同源（不许两把尺子）。
    #[test]
    fn dpi_probe_asks_our_own_thread_not_some_window() {
        let text = win::dpi_awareness_text();
        let known = [
            "per-monitor-v2",
            "per-monitor",
            "system",
            "unaware",
            "unaware-gdiscaled",
        ];
        assert!(
            known.iter().any(|k| text == *k) || text.starts_with("未知("),
            "探针回了一个不成话的状态：{text:?}"
        );
        assert_eq!(
            win::is_per_monitor_v2(),
            text == "per-monitor-v2",
            "布尔值必须与状态名同源"
        );
        println!("本测试进程的 DPI 感知 = {text}");
    }

    #[test]
    fn dib_header_is_top_down_32bpp_with_correct_size() {
        let h = win::dib_header(800, 600);
        assert_eq!(h.biSize, 40);
        assert_eq!(h.biWidth, 800);
        assert_eq!(h.biHeight, -600);
        assert_eq!(h.biBitCount, 32);
        assert_eq!(h.biPlanes, 1);
        assert_eq!(h.biCompression, BI_RGB.0);
    }

    /// 平台前提（不是功能测试）：`GlobalUnlock` 在**锁计数归零**时返回 0，而它不写
    /// LastError —— 于是 windows 把 BOOL 包成 `Result`（判据 `!=0`）之后，"成功解锁"
    /// 变成 `Err(操作成功完成 0x0)`。
    ///
    /// 这条钉的是 `prep_global` 为什么**必须忽略** `GlobalUnlock` 的返回值：当年把它当错误
    /// 提前返回，造成每次截图清空用户剪贴板却什么都不复制，错着走了三个版本。
    /// 它只 lock/unlock 自己分配的一块全局内存、**不碰剪贴板**，所以能进门禁。
    /// 哪天封装改了约定（真的返回 Ok），这条会红，要重看的是 `prep_global` 的写法。
    #[test]
    fn global_unlock_reports_the_lock_count_not_an_error() {
        use windows::Win32::Foundation::{GetLastError, GlobalFree, SetLastError, WIN32_ERROR};
        use windows::Win32::System::Memory::{
            GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
        };
        unsafe {
            SetLastError(WIN32_ERROR(0));
            let hg = GlobalAlloc(GMEM_MOVEABLE, 64).expect("GlobalAlloc 该成功");
            assert!(!GlobalLock(hg).is_null(), "刚分配的全局内存锁不住？");
            SetLastError(WIN32_ERROR(0));
            let unlocked = GlobalUnlock(hg);
            let last = GetLastError();
            assert!(
                unlocked.is_err(),
                "windows 现在把返回 0 当成功了？那 prep_global 里「忽略返回值」的写法要重评"
            );
            assert_eq!(
                last,
                WIN32_ERROR(0),
                "锁计数归零不是错误，不该留下错误码 —— 日志里那句「失败：操作成功完成」就是这么来的"
            );
            let _ = GlobalFree(Some(hg));
        }
    }

    /// 吸附候选的过滤与裁剪，逐条钉住 —— 每条过滤都对应一种真实噪声，
    /// 合并成一个 `if` 就看不出哪条还活着，所以分开断言。
    #[test]
    fn snap_candidate_filters_noise_and_clamps_to_the_monitor() {
        let mon = crate::capture::MonitorRect::new(0, 0, 1920, 1080).unwrap();
        let base = win::WinFacts {
            visible: true,
            bounds: Some((100, 100, 600, 500)),
            ..Default::default()
        };
        let reject = |f: win::WinFacts| {
            assert!(
                win::snap_candidate(&f, &mon).is_none(),
                "这类窗口不该进候选：{f:?}"
            );
        };

        let got = win::snap_candidate(&base, &mon).expect("正常窗口该是候选");
        assert_eq!((got.x, got.y, got.width, got.height), (100, 100, 500, 400));

        reject(win::WinFacts {
            visible: false,
            ..base
        });
        reject(win::WinFacts {
            iconic: true,
            ..base
        });
        // UWP/Edge 那些"IsWindowVisible 说 TRUE 其实没在画"的
        reject(win::WinFacts {
            cloaked: true,
            ..base
        });
        // 菜单、tooltip、自动补全弹层：它们恰恰挂在最上层
        reject(win::WinFacts {
            tool_window: true,
            ..base
        });
        // 自己进程不排掉的话，铺满整屏的覆盖层永远是第一个候选 ⇒ 点一下＝整屏
        reject(win::WinFacts {
            own_process: true,
            ..base
        });
        reject(win::WinFacts {
            bounds: None,
            ..base
        });
        // 5x400 的边条：选中只会产出一张废图
        reject(win::WinFacts {
            bounds: Some((100, 100, 104, 504)),
            ..base
        });
        // 完全在这块屏之外
        reject(win::WinFacts {
            bounds: Some((-4000, -4000, -3000, -3000)),
            ..base
        });

        // 露出一屏外要**裁进来**：`Shot::crop` 对越界选区是报错，不裁就成了"点一下反而失败"
        let got = win::snap_candidate(
            &win::WinFacts {
                bounds: Some((-100, -100, 3000, 3000)),
                ..base
            },
            &mon,
        )
        .expect("跨边窗口裁进来后仍是候选");
        assert_eq!((got.x, got.y, got.width, got.height), (0, 0, 1920, 1080));

        // 副屏（负原点）上算的也是它自己那块矩形，不被原点的符号带偏
        let sec = crate::capture::MonitorRect::new(-1920, 0, 1920, 1080).unwrap();
        let got = win::snap_candidate(
            &win::WinFacts {
                bounds: Some((-1500, 20, -1000, 520)),
                ..base
            },
            &sec,
        )
        .expect("副屏上的窗口该能吸附");
        assert_eq!((got.x, got.y, got.width, got.height), (-1500, 20, 500, 500));
    }

    #[test]
    fn dib_bytes_are_header_then_raw_bgra() {
        let h = win::dib_header(1, 1);
        let bgra = vec![9u8, 8, 7, 0];
        let bytes = win::dib_bytes(&h, &bgra);
        assert_eq!(bytes.len(), 40 + 4);
        // 头的前 4 字节就是 biSize，且是小端
        assert_eq!(&bytes[..4], &40u32.to_le_bytes()[..]);
        assert_eq!(&bytes[4..8], &1i32.to_le_bytes()[..]); // biWidth
        assert_eq!(&bytes[8..12], &(-1i32).to_le_bytes()[..]); // biHeight 自上而下
        assert_eq!(&bytes[40..], &bgra[..]);
    }

    /// 剪贴板那份 DIB 的方向：**正高度**，且行序倒过来（我们的 BGRA 是自上而下的）。
    /// 夹具必须能区分上下 —— 1x1 里倒不倒序都得到同一份字节，那是条假绿。
    #[test]
    fn dib_payload_bottom_up_flips_the_rows() {
        // 2x2：顶行 8 个字节全是 1，底行全是 2
        let bgra: Vec<u8> = vec![1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2];
        let bytes = win::dib_payload_bottom_up(&bgra, 2, 2).unwrap();
        assert_eq!(bytes.len(), 40 + 16);
        assert_eq!(&bytes[..4], &40u32.to_le_bytes()[..], "biSize 恒为 40");
        assert_eq!(
            &bytes[8..12],
            &2i32.to_le_bytes()[..],
            "剪贴板的 biHeight 必须是正数：负高度那份实测让 .NET 的 Clipboard.GetImage 抛异常"
        );
        assert_eq!(&bytes[40..48], &[2u8; 8][..], "紧跟头的该是**底行**");
        assert_eq!(&bytes[48..56], &[1u8; 8][..], "第二块该是顶行");
    }

    #[test]
    fn dib_payload_rejects_inputs_that_do_not_match_their_own_size() {
        for (buf, w, h) in [
            (&[0u8; 3][..], 1u32, 1u32),
            (&[][..], 0u32, 0u32),
            (&[0u8; 8][..], 2u32, 2u32),
        ] {
            let err = win::dib_payload_bottom_up(buf, w, h).unwrap_err();
            assert!(
                err.contains("剪贴板"),
                "错误要指得出是哪一层拒的，实际：{err}"
            );
        }
    }

    /// 只读地问一句"剪贴板里现在有没有这个格式"。读不出来给 Err，**不折成"没有"** ——
    /// 这条 helper 存在的意义就是给下面的用例一个真的观察量。
    fn clip_has_fmt(fmt: u32) -> Result<bool, String> {
        use windows::Win32::System::DataExchange::{
            CloseClipboard, IsClipboardFormatAvailable, OpenClipboard,
        };
        let mut last = String::from("未尝试");
        for attempt in 1..=10u32 {
            match unsafe { OpenClipboard(None) } {
                Ok(()) => {
                    let has = unsafe { IsClipboardFormatAvailable(fmt) }.is_ok();
                    if let Err(e) = unsafe { CloseClipboard() } {
                        return Err(format!("读完了却关不上剪贴板：{e}"));
                    }
                    return Ok(has);
                }
                Err(e) => last = format!("{e}"),
            }
            if attempt < 10 {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Err(format!("重试 10 次仍读不到剪贴板：{last}"))
    }

    /// 上面那条的 CF_DIB 专用写法（三处用例都在问它）。
    fn clip_has_dib() -> Result<bool, String> {
        clip_has_fmt(win::CF_DIB)
    }

    /// 坏输入一定在碰剪贴板之前被挡掉：用户原有的剪贴板内容不能因为一次错误调用而消失。
    ///
    /// 观察量是"CF_DIB 的有无在调用前后不变"。如果把校验挪到 `OpenClipboard` 之后
    /// （旧写法很容易犯的次序错），这条会当场红：坏负载也会被塞进剪贴板。
    #[test]
    fn bad_input_never_touches_the_clipboard() {
        let before = clip_has_dib()
            .expect("这台机器上读不到剪贴板 —— 这条用例就没有观察量了，别让它假装通过");
        for (buf, w, h) in [
            (&[0u8; 3][..], 1u32, 1u32),
            (&[][..], 0u32, 0u32),
            (&[0u8; 8][..], 2u32, 2u32),
        ] {
            assert!(win::write_image_to_clipboard(buf, w, h, &[], None).is_err());
        }
        assert_eq!(
            clip_has_dib().expect("调用后又读不到剪贴板了"),
            before,
            "校验失败却动了用户的剪贴板"
        );
    }

    /// CF_HDROP 的负载布局：`DROPFILES` 头 20 字节、`pFiles` 指向头之后的路径表、
    /// `fWide = 1`、每条路径 UTF-16LE 且各自 null 结尾、整张表再以 null 收尾（双 null）。
    ///
    /// 布局错了的症状只有真机才看得见（粘出来是空的、或资源管理器直接报错），
    /// 所以先在这里逐字节钉住，别让"眼睛验过一次性场景"当成它对了。
    #[test]
    fn the_hdrop_blob_is_a_dropfiles_header_plus_a_double_null_terminated_wide_list() {
        let a = std::path::PathBuf::from("D:\\数据\\snip_1.png");
        let b = std::path::PathBuf::from("D:\\snip 2.png");
        let blob = win::hdrop_payload(&[a.clone(), b.clone()]);
        assert_eq!(blob.len() % 2, 0, "宽字符表必须按字节成双");
        assert_eq!(
            u32::from_le_bytes(blob[0..4].try_into().unwrap()),
            20,
            "pFiles 必须指向头之后的第一格路径"
        );
        assert_eq!(
            i32::from_le_bytes(blob[16..20].try_into().unwrap()),
            1,
            "fWide=1：后面是 UTF-16LE，Explorer 才认这条路径"
        );
        // 表体逐字节等于"两条绝对路径各带一个 null，再补一个总结尾 null"
        let mut want: Vec<u8> = Vec::new();
        for p in [&a, &b] {
            let s = p.to_string_lossy().into_owned();
            assert!(s.starts_with("D:"), "夹具路径要能原样进表: {s}");
            for unit in s.encode_utf16() {
                want.extend_from_slice(&unit.to_le_bytes());
            }
            want.extend_from_slice(&0u16.to_le_bytes());
        }
        want.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(&blob[20..], &want[..], "路径表的字节不对");

        // 空表：头 20 字节 + 一个总结尾 null（= "列表到此为止"），调用方不该传这种，
        // 这里只保证它写出的是一个自洽的字节串而不是崩掉的 20 字节
        assert_eq!(win::hdrop_payload(&[]).len(), 22);
    }

    /// 哪几种格式该交：图必须交，PNG 只在有字节时交，CF_HDROP **只在文件真落成
    /// 且是绝对路径时**交 —— 这一格式交的是路径，路径不对时资源管理器粘出来的是一个
    /// 不存在的文件，那比没有它更糟。
    #[test]
    fn only_a_real_absolute_file_earns_the_hdrop_format() {
        let png = vec![0x89u8, b'P', b'N', b'G'];
        let none = win::clipboard_formats(&png, None);
        assert_eq!(none, vec!["CF_DIB", "PNG"], "没有文件就不许交 CF_HDROP");
        assert_eq!(
            win::clipboard_formats(&[], None),
            vec!["CF_DIB"],
            "没编出 PNG 时只交位图"
        );

        let dir = std::env::temp_dir().join("ff_hdrop_formats");
        std::fs::create_dir_all(&dir).expect("建得出临时目录");
        let file = dir.join("there.png");
        std::fs::write(&file, b"x").expect("落得下文件");
        assert!(
            win::clipboard_formats(&png, Some(&file)).contains(&"CF_HDROP"),
            "落成文件在，就该带上文件列表"
        );

        // 相对路径与"已经没了的文件"都不许交
        let rel = std::path::PathBuf::from("data/screenshots/gone.png");
        assert!(
            !win::clipboard_formats(&png, Some(&rel)).contains(&"CF_HDROP"),
            "相对路径交出去，Explorer 粘的是它自己 cwd 下那个不存在的文件"
        );
        let missing = dir.join("missing.png");
        assert!(
            !win::clipboard_formats(&png, Some(&missing)).contains(&"CF_HDROP"),
            "文件不在了还交这一格式＝粘出一个不存在的文件"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 写图失败但没碰剪贴板时，不许把当前序号记成"自己写的" —— 那会吞掉
    /// 别的程序刚复制的那一笔（与 `write_text_inner` 的 touched 口径一致）。
    #[test]
    fn a_failed_image_copy_only_claims_the_sequence_if_it_touched_the_clipboard() {
        assert!(win::image_write_is_ours(&Ok(vec!["CF_DIB"])));
        assert!(
            !win::image_write_is_ours(&Err(win::FormatFailure {
                touched: false,
                msg: "备料失败".to_string(),
            })),
            "没动过剪贴板的失败不能记成自己写的"
        );
        assert!(win::image_write_is_ours(&Err(win::FormatFailure {
            touched: true,
            msg: "已清空后写失败".to_string(),
        })));
    }

    /// 成功路径真的落到剪贴板上：写一张 1x1 的 CF_DIB，再问"现在有没有 CF_DIB"。
    ///
    /// `#[ignore]` 的原因是本机的硬约束 —— 它会**覆盖用户的剪贴板内容**，只能他点头才跑。
    /// 但它盯的正是那条此前零覆盖的成功路径：旧写法在 `GlobalUnlock` 处把"锁计数归零"
    /// 当成失败返回（实测原始返回 0、last error 也是 0，windows 把它翻成
    /// `Err("操作成功完成 (0x0)")`），截图照样存盘却永远粘不出东西，在生产里错着走了三个版本。
    /// 想跑：`cargo test -p focusflow-core --lib -- --ignored capture::tests::good_input`
    #[test]
    #[ignore = "会覆盖用户剪贴板内容：只在用户明确同意时用 --ignored 跑"]
    fn good_input_actually_lands_on_the_clipboard() {
        use windows::core::w;
        use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
        let bgra = [12u8, 40, 66, 255]; // 1x1 不透明
                                        // 这一层不校验 PNG 内容（编码在 encode_png 那层已经保证），所以给一段假字节即可
        let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
        // CF_HDROP 交的是路径 ⇒ 这一路要有一张真落成的文件（绝对路径）
        let dir = std::env::temp_dir().join("ff_hdrop_clipboard_probe");
        std::fs::create_dir_all(&dir).expect("建得出临时目录");
        let file = dir.join("snip_probe.png");
        std::fs::write(&file, &png).expect("落得下那张假 png");
        let written = match win::write_image_to_clipboard(&bgra, 1, 1, &png, Some(&file)) {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                panic!("1x1 的图应该写得进剪贴板，却报：{e}");
            }
        };
        assert!(
            written.contains(&"CF_HDROP"),
            "报告说这一次没把文件列表交上去：{written:?}"
        );
        assert!(
            clip_has_dib().expect("写完读不到剪贴板，这条用例就没有观察量了"),
            "写入返回成功，剪贴板里却没有 CF_DIB"
        );
        let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        assert_ne!(
            png_fmt, 0,
            "这台机器上连 PNG 注册格式都拿不到，那条腿没有观察量"
        );
        assert!(
            clip_has_fmt(png_fmt).expect("读不到剪贴板"),
            "CF_DIB 进去了但 PNG 没进去：浏览器/网页编辑器只认 PNG，症状照样是\"粘不出图\""
        );
        // 第三层：往文件夹/桌面里 Ctrl+V 要能贴出那张 .png，读的是 CF_HDROP。
        // 前两格都过而没有这一格时的症状是"图片粘得进、文件粘不出"——只有真机看得见。
        assert!(
            clip_has_fmt(win::CF_HDROP).expect("读不到剪贴板"),
            "剪贴板里没有 CF_HDROP：往文件夹里粘贴不出文件"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 剪贴板所有者窗口建得起来，且同一线程第二次调用走缓存拿到同一个窗口。
    ///
    /// 建窗与类注册不被任何写入用例覆盖（它们都在参数校验处提前返回了），而这条一旦坏掉，
    /// 症状是"截图存了盘却什么都粘不出去" —— 所以单独盯它。本用例只建窗，不动剪贴板内容。
    #[test]
    fn clip_owner_window_is_created_once_per_thread() {
        let hwnd = win::clip_owner_hwnd().expect("剪贴板所有者窗口建不起来");
        assert!(
            unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd)) }.as_bool(),
            "建出来的句柄不活着：{hwnd:?}"
        );
        let again = win::clip_owner_hwnd().expect("第二次调用建不起来");
        assert_eq!(hwnd.0, again.0, "thread_local 缓存没生效");
    }
}
