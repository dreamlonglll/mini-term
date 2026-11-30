use gpui::{Bounds, point, px, size};

use super::*;

fn geom(image: (u32, u32), k: f32, scale: f32, origin: (f32, f32), view: (f32, f32)) -> FrameGeom {
    let view = size(view.0, view.1);
    FrameGeom {
        image,
        k,
        scale,
        visible: visible_src(image, k, point(origin.0, origin.1), view).expect("可见"),
        view,
    }
}

/// 整数倍:每个源像素恰好占 `cell` 个目标像素,不多不少。
#[test]
fn 最近邻_整数倍每格等宽() {
    for cell in [3usize, 4, 7, 32] {
        let (src, dst) = (5usize, 5 * cell);
        for t in 0..dst {
            assert_eq!(nearest(t, src, dst), t / cell, "cell {cell} t {t}");
        }
    }
}

/// 非整数倍:各格宽相差至多一个像素,且单调、首尾都取到。
#[test]
fn 最近邻_非整数倍格宽至多差一() {
    let (src, dst) = (7usize, 25usize); // 每格 3.57
    let mut widths = vec![0usize; src];
    let mut prev = 0;
    for t in 0..dst {
        let s = nearest(t, src, dst);
        assert!(s >= prev, "单调");
        prev = s;
        widths[s] += 1;
    }
    assert_eq!(widths.iter().sum::<usize>(), dst);
    let (lo, hi) = (widths.iter().min().unwrap(), widths.iter().max().unwrap());
    assert!(hi - lo <= 1, "格宽 {widths:?}");
    assert!(widths.iter().all(|&w| w > 0), "每个源像素都出现");
}

/// 放大后的字节:2×2 棋盘(BGRA)按 3 倍放大,每块 3×3 同色,不出现中间色。
#[test]
fn 放大_棋盘逐像素正确() {
    const B: [u8; 4] = [0, 0, 0, 255];
    const W: [u8; 4] = [255, 255, 255, 255];
    let src: Vec<u8> = [B, W, W, B].concat();
    let plan = TilePlan {
        src: SrcRect {
            x0: 0,
            y0: 0,
            x1: 2,
            y1: 2,
        },
        dst: (6, 6),
        cell: 3.0,
    };
    let out = upscale(&src, 2, &plan).expect("放大");
    assert_eq!(out.len(), 6 * 6 * 4);
    for y in 0..6 {
        for x in 0..6 {
            let at = (y * 6 + x) * 4;
            let want = if (x / 3 + y / 3) % 2 == 0 { B } else { W };
            assert_eq!(out[at..at + 4], want, "({x},{y})");
        }
    }
}

/// 只放大一块:取的是 `src` 那块,不是从原图左上角取。
#[test]
fn 放大_子区域按原图坐标取() {
    // 4×1 的图:像素值就是列号
    let src: Vec<u8> = (0u8..4).flat_map(|i| [i, i, i, 255]).collect();
    let plan = TilePlan {
        src: SrcRect {
            x0: 2,
            y0: 0,
            x1: 4,
            y1: 1,
        },
        dst: (4, 2),
        cell: 2.0,
    };
    let out = upscale(&src, 4, &plan).expect("放大");
    let row: Vec<u8> = out[..16].chunks(4).map(|px| px[0]).collect();
    assert_eq!(row, [2, 2, 3, 3]);
    assert_eq!(out[..16], out[16..], "第二行是第一行的拷贝");
}

/// 原图字节不够、区域越界:不放大(调用方退回双线性),不 panic。
#[test]
fn 放大_尺寸对不上时放弃() {
    let plan = TilePlan {
        src: SrcRect {
            x0: 0,
            y0: 0,
            x1: 4,
            y1: 4,
        },
        dst: (12, 12),
        cell: 3.0,
    };
    assert!(upscale(&[0u8; 16], 4, &plan).is_none(), "字节只够一行");
    assert!(upscale(&[0u8; 64], 2, &plan).is_none(), "区域超出图宽");
}

/// 可见区域:图比视口大、偏左上时只取露出来的那一片;整张在视口外时 `None`。
#[test]
fn 可见区域按原图像素算() {
    // 100×80 的图放大 4 倍(400×320),左上角在视口 (-40, -20),视口 200×100
    let v = visible_src((100, 80), 4.0, point(-40.0, -20.0), size(200.0, 100.0)).unwrap();
    assert_eq!(v, [10.0, 5.0, 60.0, 30.0]);
    // 图比视口小、居中:整张可见
    let v = visible_src((10, 10), 4.0, point(80.0, 30.0), size(200.0, 100.0)).unwrap();
    assert_eq!(v, [0.0, 0.0, 10.0, 10.0]);
    // 整张在视口右边
    assert!(visible_src((10, 10), 4.0, point(300.0, 0.0), size(200.0, 100.0)).is_none());
}

/// 规划:带余量、夹在图内,设备尺寸 = 原图块 × cell;贴图盖得住这一帧的可见区域。
#[test]
fn 规划_带余量且夹在图内() {
    // 100×80 放大 4 倍、125% 缩放:cell = 5
    let g = geom((100, 80), 4.0, 1.25, (-40.0, -20.0), (200.0, 100.0));
    let plan = plan_tile(&g).expect("规划");
    // 余量 = 视口 × 0.25 / k = (12.5, 6.25) 原图像素
    assert_eq!(
        plan.src,
        SrcRect {
            x0: 0,
            y0: 0,
            x1: 73,
            y1: 37
        }
    );
    assert_eq!(plan.dst, (73 * 5, 37 * 5));
    assert!(covers(&plan, 5.0, g.visible));
    // 小图整张都在余量里:贴图就是整张图(64×64 放到 1600% = 1024,居中;竖向露出
    // 2.3..61.7 行,余量 950 × 0.25 / 16 ≈ 14.8 行)
    let g = geom((64, 64), 16.0, 1.0, (158.0, -37.0), (1340.0, 950.0));
    let plan = plan_tile(&g).expect("规划");
    assert_eq!(
        plan.src,
        SrcRect {
            x0: 0,
            y0: 0,
            x1: 64,
            y1: 64
        }
    );
}

/// 太大就先去掉余量,还大就不做。
#[test]
fn 规划_超上限退让() {
    // 视口 3600² 停在大图中间、cell 1:带余量 5400² ≈ 29M 超 16M 像素,不带 3600² ≈ 13M 放得下
    let g = geom(
        (100_000, 100_000),
        1.0,
        1.0,
        (-50_000.0, -50_000.0),
        (3600.0, 3600.0),
    );
    let plan = plan_tile(&g).expect("去掉余量后放得下");
    assert_eq!(plan.dst, (3600, 3600));
    assert!(u64::from(plan.dst.0) * u64::from(plan.dst.1) <= MAX_TILE_PIXELS);
    // 视口离谱地大:都放不下
    let g = geom((20000, 20000), 3.0, 1.0, (0.0, 0.0), (8000.0, 8000.0));
    assert!(plan_tile(&g).is_none());
}

/// 平移在余量之内:旧贴图照用;平移出余量、或倍率变了:要重做。
#[test]
fn 覆盖判定() {
    let g = geom((1000, 1000), 4.0, 1.0, (-400.0, -400.0), (400.0, 400.0));
    let plan = plan_tile(&g).unwrap();
    // 往右挪 40 逻辑像素(10 个原图像素,在 25 的余量内)
    let moved = geom((1000, 1000), 4.0, 1.0, (-440.0, -400.0), (400.0, 400.0));
    assert!(covers(&plan, 4.0, moved.visible));
    // 挪出余量
    let far = geom((1000, 1000), 4.0, 1.0, (-600.0, -400.0), (400.0, 400.0));
    assert!(!covers(&plan, 4.0, far.visible));
    // 倍率变了
    assert!(!covers(&plan, 4.5, g.visible));
}

/// 挖洞的边带:四条带 + 洞正好铺满外框、互不重叠;洞贴边时少几条。
#[test]
fn 边带铺满洞外() {
    let outer = Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(80.0)));
    let inner = Bounds::new(point(px(20.0), px(10.0)), size(px(50.0), px(40.0)));
    let bands = bands_around(outer, inner);
    assert_eq!(bands.len(), 4);
    let area: f32 = bands
        .iter()
        .map(|b| f32::from(b.size.width) * f32::from(b.size.height))
        .sum();
    assert_eq!(area, 100.0 * 80.0 - 50.0 * 40.0);
    for (i, a) in bands.iter().enumerate() {
        assert!(!a.intersects(&inner), "带 {i} 压到洞");
        for b in &bands[i + 1..] {
            assert!(!a.intersects(b), "带 {i} 与别的带重叠");
        }
    }
    // 洞盖满整图:没有带
    assert!(bands_around(outer, outer).is_empty());
    // 洞伸出外框(贴图比图多出一点):夹回框内,不出负尺寸
    let over = Bounds::new(point(px(-5.0), px(-5.0)), size(px(110.0), px(50.0)));
    let bands = bands_around(outer, over);
    assert_eq!(bands.len(), 1, "只剩下面那条");
    assert_eq!(f32::from(bands[0].size.height), 35.0);
}
