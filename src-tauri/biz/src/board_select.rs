//! ボードの選定(`board_selection_{lower,upper,fill,narrow,protec,algorithm}.py` の移し)

use crate::boards::*;
use crate::say;

const FILL: &str = "packaging_tool.board_selection.fill";
const NARROW: &str = "packaging_tool.board_selection.narrow";
const LOW: &str = "packaging_tool.board_selection.lower";
const PROTEC: &str = "packaging_tool.board_selection.protec";
const UP: &str = "packaging_tool.board_selection.upper";
const ALG: &str = "packaging_tool.board_selection_algorithm";

#[derive(Debug, Clone, Copy, Default)]
pub struct Flags<'a> {
    pub stock_aware: bool,
    pub is_protec_mode: bool,
    pub is_protec_1p1216: bool,
    pub last_hosozai: &'a str,
}

fn fill(b: &Sel) -> bool {
    b.tag == TAG_WIDTH_FILL || b.tag == TAG_LENGTH_FILL
}
fn thin(b: &Board) -> bool {
    b.width <= 100 || b.length <= 100
}
fn long_fill<'a>(boards: &'a mut [Sel], w: i64, l: i64) -> Option<&'a mut Sel> {
    boards.iter_mut().find(|s| s.is(w, l) && s.tag == TAG_LENGTH_FILL)
}

// ------------------------------------------------------------------ 幅補填と丈補填
pub fn width_fill_phase(boards: &mut Vec<Sel>, main_w: i64, product_w: i64, pallet_w: i64, target_len: i64, available: &[Board]) -> i64 {
    let over = (pallet_w - product_w).max(0);
    let mut slots = MAX_WIDTH_STRIPS - boards.iter().filter(|b| b.tag != TAG_LENGTH_FILL).count() as i64;
    let filled = |boards: &[Sel]| -> i64 { boards.iter().filter(|b| b.tag == TAG_WIDTH_FILL).map(Sel::short).sum() };
    let exist = filled(boards);
    let mut gap = product_w - main_w - exist;
    if gap <= PASS1_TOLERANCE {
        say!(FILL, "[幅補填スキップ] gap={gap}mm <= PASS1_TOLERANCE({PASS1_TOLERANCE}mm)");
        return main_w + exist;
    }
    for sz in [100, 50, 30] {
        if gap <= 0 {
            break;
        }
        if slots <= 0 {
            say!(FILL, "[幅補填制限] 幅方向{MAX_WIDTH_STRIPS}ストリップ上限に達しました");
            break;
        }
        let max = fd(gap + over, sz).min(slots);
        if max < 1 {
            continue;
        }
        let Some(found) = available.iter().find(|b| b.short() == sz) else { continue };
        let mut need = up(gap, sz).min(max);
        while need > 0 && main_w + exist + sz * need > pallet_w {
            need -= 1;
        }
        if need < 1 {
            continue;
        }
        let long = found.long();
        let count = if long > 0 { up(target_len, long).max(1) } else { 1 };
        for _ in 0..need {
            boards.push(Sel::new(found.width, found.length, count, TAG_WIDTH_FILL));
        }
        say!(FILL, "[幅補填] {}x{} {need}ストリップ×{count}枚 (gap={gap}mm)", found.width, found.length);
        gap = (gap - sz * need).max(0);
        slots -= need;
    }
    main_w + filled(boards)
}

fn simulate_width_fill(main_w: i64, product_w: i64, sorted: &[Board]) -> i64 {
    let gap = product_w - main_w;
    if gap <= 0 {
        return main_w;
    }
    let mut sum = 0;
    for _ in 0..5 {
        let remain = gap - sum;
        if remain <= 3 {
            break;
        }
        match sorted.iter().map(Board::short).find(|&s| s >= 10 && s <= remain + 30) {
            Some(s) => sum += s,
            None => break,
        }
    }
    main_w + sum
}

fn fixed_length_fill_100(boards: &mut Vec<Sel>, remaining: i64, available: &[Board], category: &str) {
    if remaining <= 3 || remaining > LENGTH_FILL_THRESHOLD || boards.is_empty() {
        return;
    }
    let need = up(remaining, LENGTH_FILL_BOARD_W).min(LENGTH_FILL_COUNT_CAP);
    let Some(b) = available.iter().find(|b| b.width == LENGTH_FILL_BOARD_W || b.length == LENGTH_FILL_BOARD_W) else {
        say!(FILL, "丈補填[{category}]: 100mm在庫なし → 丈不足強制追加ブロックへ委譲");
        return;
    };
    match long_fill(boards, b.width, b.length) {
        Some(s) => {
            s.count += need;
            say!(FILL, "丈補填[{category}](100mm固定・既存+{need}): {}x{} 計{}枚", b.width, b.length, s.count);
        }
        None => {
            boards.push(Sel::new(b.width, b.length, need, TAG_LENGTH_FILL));
            say!(FILL, "丈補填[{category}](100mm固定・新規): {}x{} {need}枚 丈残={remaining}", b.width, b.length);
        }
    }
}

fn length_fill_loop(boards: &mut Vec<Sel>, sorted: &[Board], gap: i64, max_w: i64, map: Option<&FatMap>, fatigue: bool) -> i64 {
    let mut cur = gap;
    for i in 1..=5 {
        if cur <= 3 {
            return cur;
        }
        say!(FILL, "丈補填ループ{i}: 残gap={cur}mm");
        let mut best: Option<(i64, i64, i64)> = None;
        let (mut best_diff, mut best_score) = (999999, f64::INFINITY);
        for b in sorted {
            let (short, long) = (b.short(), b.long());
            if short < 10 || long != max_w || boards.iter().any(|s| s.is(b.width, b.length) && s.tag == TAG_WIDTH_FILL) {
                continue;
            }
            if long_fill(boards, b.width, b.length).is_some_and(|s| s.count >= LENGTH_FILL_COUNT_CAP) {
                continue;
            }
            let mut fat = 0.0;
            if fatigue {
                if let Some(e) = map.and_then(|m| m.get(&format!("{}x{}", b.width, b.length))) {
                    fat = e.dist + e.area + FAT_SHEET_SCORE;
                }
            }
            if short <= cur {
                if best.is_some_and(|x| x.0 > cur) {
                    continue;
                }
                let diff = cur - short;
                let score = (diff * 10) as f64 + fat;
                if diff < best_diff || (diff <= best_diff + 5 && score < best_score) {
                    (best_diff, best_score, best) = (diff, score, Some((short, b.width, b.length)));
                }
            } else if short <= cur + 50 && best.is_none_or(|x| x.0 > cur) {
                let diff = short - cur;
                let score = (diff * 10) as f64 + fat;
                if best.is_none() || score < best_score {
                    (best_diff, best_score, best) = (diff, score, Some((short, b.width, b.length)));
                }
            }
        }
        let Some((short, w, l)) = best else { return cur };
        match long_fill(boards, w, l) {
            Some(s) if s.count < LENGTH_FILL_COUNT_CAP => {
                s.count += 1;
                say!(FILL, "丈補填(既存+1): {w}x{l} 計{}枚", s.count);
            }
            _ => {
                boards.push(Sel::new(w, l, 1, TAG_LENGTH_FILL));
                say!(FILL, "丈補填(新規): {w}x{l} 1枚");
            }
        }
        cur -= short;
        if cur <= 3 {
            return cur;
        }
    }
    cur
}

fn length_fill_width_correction(boards: &mut Vec<Sel>, max_w: i64, palette: &Palette, product: &Product, available: &[Board]) {
    let small = [50, 30, 100];
    for i in (1..boards.len()).rev() {
        let b = boards[i].clone();
        if small.contains(&b.width) || small.contains(&b.length) || b.tag == TAG_MAIN || b.tag == TAG_LENGTH_FILL {
            continue;
        }
        let (_, eff_w, eff_l) = orientation(b.width, b.length, palette.width, LOWER);
        let gap = product.width - eff_w;
        if gap <= 3 || eff_w >= max_w {
            continue;
        }
        say!(FILL, "丈補填幅不足: {}x{} effW={eff_w} widthGap={gap}", b.width, b.length);
        let Some(best) = find_small_board(available, &small, gap) else {
            say!(FILL, "小ボードなし → 主ボード+1枚追加");
            boards[0].count += 1;
            boards.remove(i);
            continue;
        };
        let long = best.long();
        let need = if long > 0 { up(eff_l * b.count, long).max(1) } else { 1 };
        if need >= 4 {
            say!(FILL, "小ボード{need}枚超 → 主ボード+1枚追加");
            boards[0].count += 1;
            boards.remove(i);
        } else if let Some(s) = boards.iter_mut().find(|s| s.is(best.width, best.length)) {
            s.count += need;
            say!(FILL, "小ボード補填(既存+): {}x{} +{need}枚", best.width, best.length);
        } else {
            boards.push(Sel::new(best.width, best.length, need, TAG_WIDTH_FILL));
            say!(FILL, "小ボード補填(新規): {}x{} {need}枚", best.width, best.length);
        }
    }
}

fn drop_length_fill_when_covered(boards: &mut Vec<Sel>, palette: &Palette, product: &Product) {
    if boards.len() <= 1 {
        return;
    }
    let m = &boards[0];
    if orientation(m.width, m.length, palette.width, LOWER).2 * m.count < product.length {
        return;
    }
    for i in (1..boards.len()).rev() {
        let b = &boards[i];
        if b.tag == TAG_WIDTH_FILL {
            say!(FILL, "補填不要削除スキップ(幅補填): {}", b.key());
        } else {
            say!(FILL, "補填不要につき削除: {}", b.key());
            boards.remove(i);
        }
    }
}

fn m0(main: &Sel, palette: &Palette) -> (i64, i64) {
    if (main.width - palette.width).abs() <= (main.length - palette.width).abs() {
        (main.width, main.length)
    } else {
        (main.length, main.width)
    }
}

fn force_add_for_length_shortage(boards: &mut Vec<Sel>, palette: &Palette, product: &Product, available: &[Board], map: Option<&FatMap>, max_w: i64) {
    if boards.is_empty() {
        return;
    }
    let total: i64 = boards
        .iter()
        .filter(|b| b.tag != TAG_WIDTH_FILL)
        .map(|b| if b.tag == TAG_LENGTH_FILL { b.short() } else { orientation(b.width, b.length, palette.width, LOWER).2 } * b.count)
        .sum();
    let gap = product.length - total;
    say!(FILL, "下用丈再確認: finalTotalL={total} finalLGap={gap}");
    if gap <= 3 {
        return;
    }
    for c in sort_by_width(available, palette.width, true, map, palette.length, false, "") {
        let (short, long) = (c.short(), c.long());
        if short < gap || short > gap * 3 || long < 10 || long != max_w || FILLS.contains(&short) {
            continue;
        }
        match long_fill(boards, c.width, c.length) {
            Some(s) if s.count >= LENGTH_FILL_COUNT_CAP => continue,
            Some(s) => {
                s.count += 1;
                say!(FILL, "下用丈補填(既存+1): {}x{}", c.width, c.length);
            }
            None => {
                boards.push(Sel::new(c.width, c.length, 1, TAG_LENGTH_FILL));
                say!(FILL, "下用丈補填(新規): {}x{}", c.width, c.length);
            }
        }
        return;
    }
    let eff_l = m0(&boards[0], palette).1;
    if eff_l > 0 {
        let add = up(gap, eff_l);
        boards[0].count += add;
        say!(FILL, "下用丈不足強制追加: {} +{add}枚 計{}枚", boards[0].key(), boards[0].count);
    }
}

#[allow(clippy::too_many_arguments)]
fn lower_fill_phase(boards: &mut Vec<Sel>, sel: (i64, i64, i64), palette: &Palette, product: &Product, available: &[Board], map: Option<&FatMap>, fatigue: bool) -> i64 {
    let (max_w, min_sel, total_l) = sel;
    let gap = (product.length - total_l).max(0);
    say!(FILL, "下用補填開始: wGap={} lGap={gap} selMaxW={max_w} selTotalL={total_l}", (product.width - min_sel).max(0));
    let sorted = sort_by_width(available, palette.width, false, map, palette.length, false, "");
    if gap > 3 {
        let left = length_fill_loop(boards, &sorted, gap, max_w, map, fatigue);
        fixed_length_fill_100(boards, left, available, LOWER);
    }
    length_fill_width_correction(boards, max_w, palette, product, available);
    drop_length_fill_when_covered(boards, palette, product);
    force_add_for_length_shortage(boards, palette, product, available, map, max_w);
    let mains: Vec<(i64, i64)> = boards
        .iter()
        .filter(|b| !fill(b))
        .map(|b| {
            let t = orientation(b.width, b.length, palette.width, LOWER);
            (t.1, t.2 * b.count)
        })
        .collect();
    let mut min_w = mains.iter().fold(999999, |m, x| m.min(x.0));
    if min_w == 999999 {
        min_w = 0;
    }
    let mut target: i64 = mains.iter().filter(|x| x.0 == min_w).map(|x| x.1).sum();
    if target == 0 {
        target = product.length;
    }
    let start = boards.len();
    let post = width_fill_phase(boards, min_w, product.width, palette.width, target, available);
    if post > min_w && boards.len() >= 2 && !sorted.is_empty() {
        recheck_width_fill_length(boards, start, max_w, palette, product, &sorted);
    }
    post
}

fn recheck_width_fill_length(boards: &mut Vec<Sel>, start: usize, max_w: i64, palette: &Palette, product: &Product, sorted: &[Board]) {
    if boards.is_empty() {
        return;
    }
    let (main_w, main_l) = m0(&boards[0], palette);
    let cover = main_l * boards[0].count;
    for i in start..boards.len() {
        let row = boards[i].clone();
        if row.tag == TAG_LENGTH_FILL || row.short() >= main_w {
            continue;
        }
        let long = row.long();
        let target = cover.min(product.length);
        let mut gap = target - long * row.count;
        say!(FILL, "幅補填丈チェック[{i}]: {} {}枚 coverX={} targetX={target} gapX={gap}", row.key(), row.count, long * row.count);
        if gap <= COVERED_TOLERANCE {
            continue;
        }
        let add = fd(gap, long).min(LENGTH_FILL_COUNT_CAP);
        if add > 0 {
            boards[i].count += add;
            gap -= long * add;
        }
        for _ in 0..FILL_RETRY_LIMIT {
            if gap <= COVERED_TOLERANCE {
                break;
            }
            let Some(best) = pick_gap_filler(boards, sorted, gap, max_w) else { break };
            match long_fill(boards, best.width, best.length) {
                Some(s) if s.count < LENGTH_FILL_COUNT_CAP => {
                    s.count += 1;
                    say!(FILL, "幅補填残gap(既存+1): {}x{} 計{}枚", best.width, best.length, s.count);
                }
                _ => {
                    boards.push(Sel::new(best.width, best.length, 1, TAG_LENGTH_FILL));
                    say!(FILL, "幅補填残gap(新規): {}x{}", best.width, best.length);
                }
            }
            if best.short() >= gap {
                break;
            }
            gap -= best.short();
        }
    }
}

/// 丈方向の枚数(枚数・最後を切るか・切ったあとの丈)
pub fn length_count_with_cut(board: i64, target: i64) -> (i64, bool, i64) {
    if board <= 0 {
        return (1, false, 0);
    }
    let full = fd(target, board);
    let remain = target - full * board;
    if full == 0 {
        let cut = board > target;
        return (1, cut, if cut { target } else { board });
    }
    if remain > LENGTH_CUT_REMAIN_THRESHOLD {
        return (full + 1, true, remain);
    }
    (full, false, board)
}

// ------------------------------------------------------------------ 狭幅パレットとカット前提
fn whole_count(long: i64, target: i64) -> i64 {
    if long <= 0 || long >= target {
        return 1;
    }
    fd(target, long).max(1)
}

fn narrow_boards(available: &[Board], target_w: i64, target_l: i64, product_w: i64) -> Vec<Sel> {
    let (mut boards, mut covered): (Vec<Sel>, i64) = (vec![], 0);
    for _ in 0..10 {
        if covered >= product_w - 3 {
            break;
        }
        let remain = product_w - covered;
        let mut best: Option<&Board> = None;
        for b in available {
            let s = b.short();
            if s > target_w || s < NARROW_MIN_SHORT_SIDE || s > remain + 3 || boards.iter().any(|x| x.is(b.width, b.length)) {
                continue;
            }
            if s > best.map_or(0, Board::short) {
                best = Some(b);
            }
        }
        let Some(b) = best else {
            say!(NARROW, "狭幅選定: 適合ボードなし 残={remain}");
            break;
        };
        let n = whole_count(b.long(), target_l);
        boards.push(Sel::new(b.width, b.length, n, TAG_MAIN));
        covered += b.short();
        say!(NARROW, "狭幅選定: {}x{} {n}枚 幅累計={covered}", b.width, b.length);
    }
    boards
}

fn narrow_length_fill(need: i64, lane_w: i64, max: i64, available: &[Board]) -> Option<&Board> {
    let mut best: Option<&Board> = None;
    if max >= need {
        for b in available {
            let (s, l) = (b.short(), b.long());
            if s > 100 || s < need || s > max || l < lane_w {
                continue;
            }
            if best.is_none_or(|x| s < x.short() || (s == x.short() && l < x.long())) {
                best = Some(b);
            }
        }
    }
    let name = best.map_or("該当なし".into(), |b| format!("{}x{}", b.width, b.length));
    say!(NARROW, "FindNarrowLengthFill: 不足={need} 帯幅={lane_w} 厚み上限={max} → {name}");
    best
}

fn add_narrow_length_fills(boards: &mut Vec<Sel>, target: i64, max: i64, available: &[Board], category: &str) {
    for i in (0..boards.len()).rev() {
        let lane = boards[i].clone();
        if lane.tag == TAG_LENGTH_FILL {
            continue;
        }
        let end = lane.long().min(max) * lane.count;
        let need = target - end;
        if need <= 0 {
            continue;
        }
        match narrow_length_fill(need, lane.short(), max - end, available) {
            Some(f) => {
                boards.insert(i + 1, Sel::new(f.width, f.length, 1, TAG_LENGTH_FILL));
                say!(NARROW, "[{category}狭幅 丈補填] {} の帯が丈{need}mm不足 → {}x{} を1枚(帯の幅{}mmに切って丈補填)", lane.key(), f.width, f.length, lane.short());
            }
            None => {
                boards[i].count += 1;
                say!(NARROW, "[{category}狭幅] 丈{need}mm不足を補填ボードで埋められないため {} を1枚追加(計{}枚)", lane.key(), boards[i].count);
            }
        }
    }
}

pub fn narrow_lower_x_start(palette: &Palette, product: &Product) -> i64 {
    fd(palette.length - product.length, 2).max(0)
}

fn narrow_upper(available: &[Board], palette: &Palette, product: &Product) -> Vec<Sel> {
    let mut boards = narrow_boards(available, palette.width, product.length, product.width);
    add_narrow_length_fills(&mut boards, product.length, palette.length, available, UPPER);
    boards
}

fn narrow_lower_fill(boards: &mut Vec<Sel>, palette: &Palette, product: &Product, available: &[Board]) {
    let mut covered: i64 = boards.iter().map(Sel::short).sum();
    let mut need = product.width - covered;
    say!(NARROW, "[狭幅下用補填] 幅合計={covered}mm 製品幅={}mm 不足={need}mm(パレット幅{}mm以下で補填)", product.width, palette.width);
    if need > PASS1_TOLERANCE {
        for sz in FILLS {
            if need <= PASS1_TOLERANCE {
                break;
            }
            if covered + sz > palette.width {
                continue;
            }
            let Some(f) = available.iter().find(|b| b.short() == sz) else { continue };
            let n = whole_count(f.long(), product.length);
            boards.push(Sel::new(f.width, f.length, n, TAG_WIDTH_FILL));
            covered += sz;
            need -= sz;
            say!(NARROW, "[狭幅Y補填] {}x{} {n}枚 幅合計={covered}mm 不足={need}mm", f.width, f.length);
        }
        if need > PASS1_TOLERANCE {
            say!(NARROW, "[狭幅Y補填] 製品幅に{need}mm不足(パレット幅内で補填できる在庫なし)");
        }
    }
    let margin = narrow_lower_x_start(palette, product);
    add_narrow_length_fills(boards, product.length, product.length + margin, available, LOWER);
}

#[derive(Default)]
struct Wide {
    boards: Vec<Sel>,
    cut_info: Cuts,
    length_cut_info: Cuts,
    fallback: bool,
}

fn wide_cut_fatigue(e: Option<&Fatigue>, short: i64, count: i64, target: i64, base: i64) -> f64 {
    let (dist, area) = e.map_or((0.0, 0.0), |e| (e.dist, e.area));
    let n = count.max(1);
    let mut total = dist + (area + FAT_SHEET_SCORE) * n as f64 + fat_cut_score1(short) * n as f64;
    if base > 0 && short * n > base + 3 {
        total += fat_cut_score1(target);
    }
    total
}

fn pick_wide_cut<'a>(available: &'a [Board], target: i64, product_l: i64, map: Option<&FatMap>, fatigue: bool, base: i64) -> Option<(&'a Board, i64)> {
    let ok = available.iter().filter(|b| b.short() >= 200 && b.long() >= target);
    let mut best = None;
    if let (true, Some(map)) = (fatigue, map) {
        let mut low = f64::INFINITY;
        for b in ok {
            let n = up(product_l, b.short()).max(1);
            let total = wide_cut_fatigue(map.get(&format!("{}x{}", b.width, b.length)), b.short(), n, target, base);
            if total < low {
                (low, best) = (total, Some((b, n)));
            }
        }
        return best;
    }
    let (mut diff, mut short) = (1i64 << 31, 0);
    for b in ok {
        let d = b.long() - target;
        if d < diff || (d == diff && b.short() > short) {
            (diff, short, best) = (d, b.short(), Some((b, up(product_l, b.short()).max(1))));
        }
    }
    best
}

fn wide_cut_length_fill(boards: &mut Vec<Sel>, short: i64, count: i64, product: &Product, available: &[Board], target: i64) {
    let mut gap = product.length - short * count;
    if gap <= 3 {
        return;
    }
    say!(NARROW, "[幅広丈補填] 丈残={gap}mm");
    let sorted = sort_by_width(available, target, false, None, 0, false, "");
    for _ in 0..5 {
        if gap <= 3 {
            return;
        }
        let (mut found, mut best): (Option<&Board>, i64) = (None, 0);
        for c in &sorted {
            let s = c.short();
            if s >= NARROW_MIN_SHORT_SIDE && s <= gap + 3 && s > best {
                (found, best) = (Some(c), s);
            }
        }
        let Some(f) = found else {
            boards[0].count += 1;
            gap -= short;
            say!(NARROW, "[幅広丈補填] 小ボードなし → 主+1枚 計{}枚", boards[0].count);
            continue;
        };
        match boards.iter_mut().find(|s| s.is(f.width, f.length)) {
            Some(s) => s.count += 1,
            None => boards.push(Sel::new(f.width, f.length, 1, TAG_LENGTH_FILL)),
        }
        gap -= best;
        say!(NARROW, "[幅広丈補填] 小ボード補填 {}x{} 残={gap}mm", f.width, f.length);
    }
}

fn wide_cut(available: &[Board], target: i64, product: &Product, tag: &str, map: Option<&FatMap>, fatigue: bool, base: i64) -> Wide {
    let mut out = Wide::default();
    if let Some((b, n)) = pick_wide_cut(available, target, product.length, map, fatigue, base) {
        out.boards.push(Sel::new(b.width, b.length, n, TAG_CUT_PREMISE));
        out.cut_info.set_default(&out.boards[0].key(), b.short());
        say!(NARROW, "幅広選定: {} 最大辺={} 短辺={} {n}枚 (カット前提)", out.boards[0].key(), b.long(), b.short());
        wide_cut_length_fill(&mut out.boards, b.short(), n, product, available, target);
        return out;
    }
    // Python の max() は、同じ大きさなら先のもの
    let mut fall: Option<&Board> = None;
    for b in available {
        if fall.is_none_or(|f| b.long() > f.long()) {
            fall = Some(b);
        }
    }
    if let Some(f) = fall {
        let s = f.short();
        let n = if s > 0 { up(product.length, s).max(1) } else { 1 };
        out.boards.push(Sel::new(f.width, f.length, n, tag));
        out.fallback = true;
        say!(NARROW, "採用(幅不足フォールバック): {}x{} {n}枚 effW={}", f.width, f.length, f.long());
    }
    out
}

fn wide_lower(available: &[Board], palette: &Palette, product: &Product, map: Option<&FatMap>, fatigue: bool) -> Wide {
    let mut out = wide_cut(available, palette.width, product, TAG_MAIN, map, fatigue, palette.length);
    if let Some(m) = out.boards.first().filter(|m| m.tag == TAG_CUT_PREMISE && m.short() > 0) {
        if m.short() * m.count > palette.length + 3 {
            out.length_cut_info.set_default(&format!("L_{}", m.key()), m.short());
            say!(NARROW, "select_boards_for_wide_lower: 丈カット記録 L_{} shortSide={}", m.key(), m.short());
        }
    }
    out
}

fn wide_upper(available: &[Board], product: &Product, map: Option<&FatMap>, fatigue: bool) -> Wide {
    let mut out = wide_cut(available, product.width, product, "", map, fatigue, product.length);
    if let Some(m) = out.boards.first_mut() {
        let short = m.short();
        let gap = product.length - short * m.count;
        if gap > 3 {
            let add = up(gap, short).max(1);
            m.count += add;
            say!(NARROW, "SelectUpperBoardsWideCut: 丈不足 +{add}枚 計{}枚", m.count);
        } else {
            say!(NARROW, "SelectUpperBoardsWideCut: lGap={gap}mm (カット前提で許容)");
        }
        if m.tag == TAG_CUT_PREMISE && short * m.count > product.length + 3 {
            out.length_cut_info.set_default(&format!("U_{}", m.key()), short);
        }
    } else {
        say!(NARROW, "SelectUpperBoardsWideCut: ボード選定失敗");
    }
    out
}

// ------------------------------------------------------------------ プロテック
pub const PROTEC_TOLERANCE: i64 = 10;

pub fn protec_orientation(bw: i64, bl: i64, product_w: i64) -> Protec {
    let min_w = product_w - PROTEC_TOLERANCE;
    let all: Vec<Turn> = [(false, bw, bl), (true, bl, bw)].into_iter().filter(|t| t.1 >= min_w).collect();
    if all.is_empty() {
        return Protec::default();
    }
    let no_cut: Vec<Turn> = all.iter().copied().filter(|t| t.1 <= product_w).collect();
    let pool = if no_cut.is_empty() { all } else { no_cut };
    let (rotated, eff_w, eff_l) = pool.into_iter().min_by_key(|t| ((t.1 - product_w).abs(), t.0)).unwrap();
    let need = eff_w > product_w;
    let cut_w = if need { min_w } else { eff_w };
    say!(PROTEC, "DecideProtecOrientation: {bw}x{bl} productW={product_w} tol={PROTEC_TOLERANCE} -> rotated={} cutEffW={cut_w} effL={eff_l} needCut={}", yes(rotated), yes(need));
    Protec {
        valid: true,
        orig_width: bw,
        orig_length: bl,
        is_rotated: rotated,
        eff_width_before_cut: eff_w,
        cut_eff_width: cut_w,
        eff_length: eff_l,
        need_cut: need,
        ..Default::default()
    }
}

/// 丈方向の枚数を決めて、結果に入れる
fn protec_length_cut(p: &mut Protec, product_l: i64, pallet_max: i64) {
    let eff = p.eff_length;
    (p.count, p.need_length_cut, p.len_normal_cnt, p.len_cut_cnt, p.len_cut_optional) = (1, false, 0, 0, false);
    (p.len_opt_normal_cnt, p.len_opt_cut_cnt, p.len_opt_cut_eff, p.length_cut_eff) = (0, 0, 0, eff);
    if eff <= 0 {
        return;
    }
    let full = fd(product_l, eff).max(0);
    let remain = product_l - eff * full;
    if remain <= LENGTH_CUT_REMAIN_THRESHOLD {
        (p.count, p.len_normal_cnt) = (full.max(1), full);
        return;
    }
    p.count = (full + 1).max(1);
    if pallet_max > 0 && eff * (full + 1) <= pallet_max {
        say!(PROTEC, "ComputeProtecLengthCut: 残{remain}mm、{eff}x{}={} ≦ パレット{pallet_max} のため丈カットは任意", full + 1, eff * (full + 1));
        (p.len_normal_cnt, p.len_cut_optional) = (full + 1, true);
        (p.len_opt_normal_cnt, p.len_opt_cut_cnt, p.len_opt_cut_eff) = (full, 1, remain);
    } else {
        (p.need_length_cut, p.len_normal_cnt, p.len_cut_cnt, p.length_cut_eff) = (true, full, 1, remain);
    }
}

fn palette_max_length(p: &Palette) -> i64 {
    if p.max_length > 0.0 { p.max_length as i64 } else { p.length }
}

fn protec_lower(available: &[Board], product: &Product, palette: &Palette) -> (Vec<Sel>, Protec) {
    let max = palette_max_length(palette);
    let mut best: Option<(Protec, bool)> = None;
    for b in available.iter().filter(|b| !thin(b)) {
        let c = protec_orientation(b.width, b.length, product.width);
        if !c.valid {
            continue;
        }
        if c.eff_length <= 0 {
            say!(PROTEC, "    候補 {}x{} effL=0のため除外", b.width, b.length);
            continue;
        }
        let mut sized = c.clone();
        protec_length_cut(&mut sized, product.length, max);
        let fits = max <= 0 || c.eff_length * sized.count <= max;
        let n = sized.count;
        say!(PROTEC, "    候補 {}x{} effL={} x{n}枚={} パレット内={}", b.width, b.length, c.eff_length, c.eff_length * n, yes(fits));
        let take = match &best {
            None => true,
            Some((_, f)) if *f != fits => fits,
            Some((x, _)) => {
                let (cur, old) = ((c.eff_width_before_cut - product.width).abs(), (x.eff_width_before_cut - product.width).abs());
                cur < old || (cur == old && c.eff_length > x.eff_length)
            }
        };
        if take {
            best = Some((c, fits));
        }
    }
    let Some((mut p, _)) = best else {
        say!(PROTEC, "SelectProtecLowerBoards: 条件を満たす在庫がありません");
        return (vec![], Protec::default());
    };
    protec_length_cut(&mut p, product.length, max);
    if p.len_cut_optional {
        say!(PROTEC, "SelectProtecLowerBoards: 丈カットは任意 (通常{}枚+カット{}枚→{}mm)", p.len_opt_normal_cnt, p.len_opt_cut_cnt, p.len_opt_cut_eff);
    }
    let tag = if p.need_cut || p.need_length_cut { TAG_CUT_PREMISE } else { TAG_MAIN };
    say!(
        PROTEC,
        "SelectProtecLowerBoards: {}x{} {}枚 (rotated={} cutEffW={} needCut={} needLengthCut={} lengthCutEff={} tag={tag})",
        p.orig_width,
        p.orig_length,
        p.count,
        yes(p.is_rotated),
        p.cut_eff_width,
        yes(p.need_cut),
        yes(p.need_length_cut),
        p.length_cut_eff
    );
    (vec![Sel::new(p.orig_width, p.orig_length, p.count, tag)], p)
}

/// 手で足した行に、プロテックの決まりを後から当てる(枚数もそろえる)
pub fn apply_protec_rules(lower: &mut [Sel], product: &Product, palette: &Palette) -> Protec {
    let Some(t) = lower.iter_mut().find(|b| b.tag != TAG_MAIN && b.tag != TAG_CUT_PREMISE) else { return Protec::default() };
    let mut p = protec_orientation(t.width, t.length, product.width);
    if p.valid {
        protec_length_cut(&mut p, product.length, palette_max_length(palette));
        t.count = p.count;
        say!(PROTEC, "ApplyProtecRulesToLowerList: 手動追加行 {} に後付け適用 cutEffW={} needCut={} count={} needLengthCut={}", t.key(), p.cut_eff_width, yes(p.need_cut), p.count, yes(p.need_length_cut));
    }
    p
}

// ------------------------------------------------------------------ 下用
fn lower_single(sorted: &[Board], boards: &mut Vec<Sel>, st: &mut State, palette: &Palette, product: &Product, map: Option<&FatMap>, fatigue: bool) {
    let (low, high) = (product.width - PASS1_TOLERANCE, scaled(palette.width));
    let mut best: Option<(&Board, (i64, i64), f64)> = None;
    for b in sorted.iter().filter(|b| !thin(b)) {
        let (_, w, l) = orientation(b.width, b.length, product.width, LOWER);
        if w < low || w > high || l < product.length || l > palette.length {
            continue;
        }
        if !fatigue {
            best = Some((b, (w, l), 0.0));
            break;
        }
        let fat = total_fatigue(map, &format!("{}x{}", b.width, b.length), 1, false, true);
        if best.is_none_or(|x| fat < x.2) {
            best = Some((b, (w, l), fat));
        }
    }
    if let Some((b, (w, l), _)) = best {
        boards.push(Sel::new(b.width, b.length, 1, TAG_MAIN));
        st.remaining_len -= l;
        st.selected_count += 1;
        (st.pass1_done, st.pass15_used) = (true, false);
        say!(LOW, "下用(1枚物優先): {}x{} 1枚 effW={w} 残={}mm", b.width, b.length, st.remaining_len);
    }
}

fn narrow_side(w: i64, palette: &Palette) -> bool {
    (w as f64) < palette.width as f64 * 0.5
}

fn lower_pass1(sorted: &[Board], boards: &mut Vec<Sel>, st: &mut State, palette: &Palette, product: &Product) {
    for b in sorted {
        if st.remaining_len <= 0 || st.selected_count >= MAX_MAIN_BOARD_KINDS {
            break;
        }
        if thin(b) {
            continue;
        }
        if covered_length(boards, palette) >= product.length {
            say!(LOW, "製品丈カバー済み → 追加不要");
            break;
        }
        let (_, w, l) = orient_lower(b.width, b.length, palette, product);
        if narrow_side(w, palette) || (w - palette.width).abs() > PASS1_TOLERANCE {
            continue;
        }
        let n = fd(st.remaining_len, l);
        if n <= 0 {
            continue;
        }
        boards.push(Sel::new(b.width, b.length, n, TAG_MAIN));
        st.remaining_len -= l * n;
        st.selected_count += 1;
        st.pass1_done = true;
        say!(LOW, "下用(PASS1): {}x{} {n}枚 effW={w} 残={}mm", b.width, b.length, st.remaining_len);
        say!(LOW, "丈残{} → 補填フェーズへ引き渡し", st.remaining_len);
        break;
    }
}

fn lower_pass1_by_fatigue(sorted: &[Board], boards: &mut Vec<Sel>, st: &mut State, palette: &Palette, product: &Product, map: Option<&FatMap>, available: &[Board]) {
    type One<'a> = (&'a Board, (i64, i64), f64);
    let (mut p1, mut p15): (Option<One>, Option<One>) = (None, None);
    for b in sorted.iter().filter(|b| !thin(b)) {
        let (_, w, l) = orient_lower(b.width, b.length, palette, product);
        if narrow_side(w, palette) || (w > palette.width + WIDTH_OVERSHOOT_LIMIT && (w - palette.width).abs() > PASS1_TOLERANCE) {
            continue;
        }
        let n = if l > 0 { fd(palette.length, l) } else { 0 };
        if n <= 0 {
            continue;
        }
        let fat = total_fatigue(map, &format!("{}x{}", b.width, b.length), n, true, true);
        if (w - palette.width).abs() <= PASS1_TOLERANCE {
            if p1.is_none_or(|x| fat < x.2) {
                p1 = Some((b, (w, l), fat));
            }
        } else {
            let gap = (product.width - w).max(0);
            if !can_cover_with_fill(gap, MAX_WIDTH_STRIPS - 1, available) {
                say!(LOW, "PASS1.5却下: {}x{} effW={w} gap={gap}mm (補填不可)", b.width, b.length);
            } else if p15.is_none_or(|x| fat < x.2) {
                p15 = Some((b, (w, l), fat));
            }
        }
    }
    let ((b, (w, l), _), name) = match (p1, p15) {
        (Some(a), Some(b)) if b.2 < a.2 => (b, "PASS1.5採用"),
        (Some(a), _) => (a, "PASS1"),
        (None, Some(b)) => (b, "PASS1.5採用"),
        (None, None) => return,
    };
    let n = match fd(st.remaining_len, l) {
        n if n <= 0 => 1,
        n => n,
    };
    boards.push(Sel::new(b.width, b.length, n, TAG_MAIN));
    st.remaining_len -= l * n;
    st.selected_count += 1;
    st.pass1_done = true;
    say!(LOW, "下用({name}): {}x{} {n}枚 effW={w} 残={}mm", b.width, b.length, st.remaining_len);
    if st.remaining_len >= 300 && l * (n + 1) <= (palette.length as f64 * palette.overhang_ratio) as i64 {
        boards[0].count = n + 1;
        st.remaining_len = 0;
    }
}

/// PASS2(幅の超過を許さない)・PASS3(カット前提で広げる)
fn lower_pass23(sorted: &[Board], boards: &mut Vec<Sel>, st: &mut State, palette: &Palette, product: &Product, third: bool) {
    for b in sorted {
        if st.remaining_len <= 0 || st.selected_count >= MAX_MAIN_BOARD_KINDS {
            break;
        }
        if third && covered_length(boards, palette) >= product.length {
            say!(LOW, "製品丈カバー済み → 終了");
            break;
        }
        if thin(b) {
            continue;
        }
        let (_, w, l) = orient_lower(b.width, b.length, palette, product);
        if narrow_side(w, palette) {
            continue;
        }
        // PASS3 は、断った理由を書かない
        let refuse = |why: &str| {
            if !third {
                say!(LOW, "{why}");
            }
        };
        if !fill_consistency_ok(boards, w, palette, product) {
            refuse(&format!("却下(幅不整合): {}x{} effW={w}", b.width, b.length));
            continue;
        }
        if w > if third { scaled(palette.width) } else { palette.width + WIDTH_OVERSHOOT_LIMIT } {
            refuse(&format!("却下(幅超過): {}x{} effW={w}", b.width, b.length));
            continue;
        }
        let n = fd(st.remaining_len, l);
        if n <= 0 {
            refuse(&format!("却下: {}x{} effL={l} (残不足)", b.width, b.length));
            continue;
        }
        boards.push(Sel::new(b.width, b.length, n, if third { "" } else { TAG_MAIN }));
        st.remaining_len -= l * n;
        st.selected_count += 1;
        if third {
            st.cut_info.set_default(&format!("{}x{}", b.width, b.length), l);
        } else {
            (st.pass1_done, st.pass15_used) = (true, false);
        }
        say!(LOW, "下用(PASS{}): {}x{} effW={w} {n}枚 残={}", if third { 3 } else { 2 }, b.width, b.length, st.remaining_len);
        say!(LOW, "丈残{} → 補填フェーズへ引き渡し", st.remaining_len);
        break;
    }
}

fn settled() -> State {
    State { pass1_done: true, ..Default::default() }
}

pub fn select_lower(available: &[Board], palette: &Palette, product: &Product, map: Option<&FatMap>, fatigue: bool, flags: &Flags) -> (Vec<Sel>, Lower) {
    if flags.is_protec_mode {
        let (boards, protec) = protec_lower(available, product, palette);
        if protec.valid {
            return (boards, Lower { state: settled(), protec, ..Default::default() });
        }
        say!(LOW, "SelectLowerBoards [プロテック]: 適合する在庫なし → 通常選定へ");
    } else {
        if let Some(std) = industry_size(product).and_then(|(w, l)| find_size(available, w, l)) {
            let (n, cut, eff) = length_count_with_cut(std.short(), palette.length);
            let board = Sel::new(std.width, std.length, n, TAG_MAIN);
            let mut out = Lower { state: settled(), ..Default::default() };
            if cut {
                out.length_cut_info.set(&format!("L_{}", board.key()), eff);
            }
            say!(LOW, "SelectLowerBoards [業界標準ショートカット]: {} {n}枚 (製品{}x{}、needLengthCut={})", board.key(), product.width, product.length, yes(cut));
            return (vec![board], out);
        }
        if is_5x8(product) {
            if find_size(available, 1030, 1520).is_some() && find_size(available, 450, 1520).is_some() {
                say!(LOW, "SelectLowerBoards [5×8ショートカット]: 1030x1520 2枚 + 450x1520 1枚 (製品{}x{})", product.width, product.length);
                return (vec![Sel::new(1030, 1520, 2, TAG_MAIN), Sel::new(450, 1520, 1, TAG_LENGTH_FILL)], Lower { state: settled(), ..Default::default() });
            }
            say!(LOW, "SelectLowerBoards: 5×8該当だが必要サイズが在庫にない → 一般ロジックへ");
        }
    }
    let mut boards = vec![];
    let mut st = State { remaining_len: palette.length, ..Default::default() };
    let strict = |label: &str| sort_by_width(available, palette.width, true, map, palette.length, flags.stock_aware, label);
    let sorted = sort_by_width(available, palette.width, false, map, palette.length, flags.stock_aware, "下用（PASS1）");
    lower_single(&sorted, &mut boards, &mut st, palette, product, map, fatigue);
    if !st.pass1_done {
        if fatigue {
            lower_pass1_by_fatigue(&sorted, &mut boards, &mut st, palette, product, map, available);
        } else {
            lower_pass1(&sorted, &mut boards, &mut st, palette, product);
        }
    }
    if !st.pass1_done {
        lower_pass23(&strict("下用（PASS2）"), &mut boards, &mut st, palette, product, false);
    }
    if !st.pass1_done {
        lower_pass23(&sorted, &mut boards, &mut st, palette, product, true);
    }
    if st.remaining_len >= 300 && !boards.is_empty() {
        say!(LOW, "丈残{} → 補填フェーズへ引き渡し", st.remaining_len);
    }
    if !st.pass1_done && boards.first().is_none_or(|b| b.long() > palette.length) {
        if let Some(b) = boards.first() {
            say!(LOW, "狭幅判定: 主ボード丈超過 {} > パレット丈{}", b.key(), palette.length);
        }
        say!(LOW, "▼狭幅パレット検出 → 小型ボードで幅方向カバー");
        st.narrow_pallet = true;
        let mut boards = narrow_boards(available, palette.width, product.length, product.width);
        let covered: i64 = boards.iter().map(Sel::short).sum();
        if covered < product.width - 3 {
            say!(NARROW, "[狭幅選定] 幅カバー不足 ({covered}/{}mm) → 配置不可", product.width);
        }
        narrow_lower_fill(&mut boards, palette, product, available);
        return (boards, Lower { state: st, needs_narrow: true, ..Default::default() });
    }
    let sel = measure(&boards, palette, product);
    let mut post = lower_fill_phase(&mut boards, sel, palette, product, available, map, fatigue);
    let (mut retry, mut last) = (0, sel.1);
    while post < product.width - 3 && fatigue && retry < 5 && !st.pass15_used {
        let alts = strict("");
        let alt = alts.iter().filter(|b| !thin(b)).find_map(|b| {
            let (_, w, l) = orientation(b.width, b.length, palette.width, LOWER);
            let ok = w > last && w <= palette.width + 3 && (product.width - w).max(0) <= 100 && simulate_width_fill(w, product.width, &alts) >= product.width - 3;
            ok.then_some((b, w, l))
        });
        let Some((b, w, l)) = alt else { break };
        boards = vec![Sel::new(b.width, b.length, if l > 0 { up(palette.length, l).max(1) } else { 1 }, TAG_MAIN)];
        last = w;
        retry += 1;
        say!(LOW, "[下用] 代替ボード採用: {}x{} effW={w} wGap={}mm fill再実行({retry}回目)", b.width, b.length, (product.width - w).max(0));
        let sel = measure(&boards, palette, product);
        post = lower_fill_phase(&mut boards, sel, palette, product, available, map, fatigue);
    }
    let mut out = Lower { state: st, post_fill_max_w: post, needs_wide_cut: post < product.width - PASS1_TOLERANCE, ..Default::default() };
    if out.needs_wide_cut {
        say!(LOW, "[下用] 幅補填後もカバー不足 -> カット前提選定へ");
        let wide = wide_lower(available, palette, product, map, fatigue);
        boards = wide.boards;
        out.state.cut_info.update(&wide.cut_info);
        out.length_cut_info.update(&wide.length_cut_info);
        out.wide_fallback = wide.fallback;
    }
    (boards, out)
}

// ------------------------------------------------------------------ 上用
fn upper_total_length(boards: &[Sel], product: &Product) -> i64 {
    boards
        .iter()
        .filter(|b| b.tag != TAG_WIDTH_FILL)
        .map(|b| if b.tag == TAG_LENGTH_FILL { b.short() } else { orientation(b.width, b.length, product.width, UPPER).2 } * b.count)
        .sum()
}

fn upper_length_fill(boards: &mut Vec<Sel>, product: &Product, available: &[Board], map: Option<&FatMap>) {
    let mut left = product.length - upper_total_length(boards, product);
    if left <= 3 {
        return;
    }
    say!(UP, "上用丈補填フェーズ: 丈残={left}");
    if left > LENGTH_FILL_THRESHOLD && !boards.is_empty() {
        let main_w = orientation(boards[0].width, boards[0].length, product.width, UPPER).1;
        let sorted = sort_by_width(available, product.width, false, map, 0, false, "");
        for i in 1..=5 {
            if left <= LENGTH_FILL_THRESHOLD {
                break;
            }
            let (mut best, mut best_diff): (Option<&Board>, i64) = (None, 999999);
            for b in &sorted {
                let short = b.short();
                if b.long() != main_w || short < 10 || FILLS.contains(&short) || short > left + 50 {
                    continue;
                }
                let diff = (left - short).abs();
                if best.is_none_or(|x| diff < best_diff || (diff == best_diff && short > left && x.short() <= left)) {
                    (best, best_diff) = (Some(b), diff);
                }
            }
            let Some(b) = best else {
                say!(UP, "上用丈補填(同幅探索)ループ{i}: 適合なし → 終了");
                break;
            };
            boards.push(Sel::new(b.width, b.length, 1, TAG_LENGTH_FILL));
            left -= b.short();
            say!(UP, "上用丈補填(同幅採用): {}x{} 丈残={left}", b.width, b.length);
        }
    }
    fixed_length_fill_100(boards, left, available, UPPER);
}

fn upper_force_add(boards: &mut Vec<Sel>, product: &Product, available: &[Board], map: Option<&FatMap>) {
    if boards.is_empty() {
        return;
    }
    let gap = product.length - upper_total_length(boards, product);
    say!(UP, "上用丈再確認: finalULGap={gap}");
    if gap <= COVERED_TOLERANCE {
        return;
    }
    let (_, main_w, main_l) = orientation(boards[0].width, boards[0].length, product.width, UPPER);
    for c in sort_by_width(available, product.width, true, map, product.length, false, "") {
        let (short, long) = (c.short(), c.long());
        if short < gap || short > gap * 3 || long < NARROW_MIN_SHORT_SIDE || long != main_w || FILLS.contains(&short) {
            continue;
        }
        if boards.iter().any(|b| b.is(c.width, c.length) && b.tag == TAG_LENGTH_FILL && b.count >= LENGTH_FILL_COUNT_CAP) {
            continue;
        }
        match long_fill(boards, c.width, c.length) {
            Some(s) => {
                s.count += 1;
                say!(UP, "上用丈補填(小ボード既存+1): {}x{} lGap={gap}", c.width, c.length);
            }
            None => {
                boards.push(Sel::new(c.width, c.length, 1, TAG_LENGTH_FILL));
                say!(UP, "上用丈補填(小ボード新規): {}x{} lGap={gap}", c.width, c.length);
            }
        }
        return;
    }
    if main_l > 0 {
        let add = up(gap, main_l);
        boards[0].count += add;
        say!(UP, "上用丈不足強制追加: {} +{add}枚 計{}枚", boards[0].key(), boards[0].count);
    }
}

fn upper_width_correction(boards: &mut Vec<Sel>, product: &Product, available: &[Board]) {
    let small = [50, 30, 100];
    for i in (1..boards.len()).rev() {
        let row = boards[i].clone();
        if row.tag == TAG_WIDTH_FILL || small.contains(&row.width) || small.contains(&row.length) {
            continue;
        }
        let (_, eff_w, eff_l) = orientation(row.width, row.length, product.width, UPPER);
        let gap = product.width - eff_w;
        let max_w = boards.iter().filter(|b| !fill(b)).map(|b| orientation(b.width, b.length, product.width, UPPER).1).fold(0, i64::max);
        if gap <= COVERED_TOLERANCE || eff_w >= max_w {
            continue;
        }
        say!(UP, "上用補填幅不足: {} effW={eff_w} widthGap={gap}", row.key());
        let Some(best) = find_small_board(available, &small, gap) else {
            say!(UP, "  上用小ボードなし → 主ボード+1");
            boards[0].count += 1;
            boards.remove(i);
            continue;
        };
        let long = best.long();
        let need = if long > 0 { up(eff_l * row.count, long) } else { 1 }.max(1);
        if need >= LENGTH_FILL_COUNT_CAP {
            say!(UP, "  上用小ボード{need}枚>=4 → 主ボード+1");
            boards[0].count += 1;
            boards.remove(i);
        } else {
            add_or_increment(boards, best.width, best.length, TAG_WIDTH_FILL, need);
            say!(UP, "  上用小ボード補填: {}x{} {need}枚", best.width, best.length);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn select_upper(lower: &[Sel], available: &[Board], palette: &Palette, product: &Product, map: Option<&FatMap>, fatigue: bool, flags: &Flags, protec: &Protec) -> (Vec<Sel>, Upper) {
    let mut out = Upper { mode: "normal".into(), ..Default::default() };
    let shared = !flags.last_hosozai.is_empty() && flags.last_hosozai != "アングル" && flags.last_hosozai != "一致なし";
    if !flags.is_protec_mode && shared && !lower.is_empty() {
        out.mode = "共用".into();
        say!(UP, "SelectUpperBoards [上下共用]: 下用と同サイズ強制 ({})", flags.last_hosozai);
        return (vec![Sel::new(lower[0].width, lower[0].length, lower[0].count, "")], out);
    }
    if flags.is_protec_mode && !lower.is_empty() {
        let main = &lower[0];
        let p = if protec.valid { protec.clone() } else { protec_orientation(main.width, main.length, product.width) };
        if p.valid {
            let (n, cut, eff) = length_count_with_cut(p.eff_length, product.length);
            let tag = if p.need_cut || cut { TAG_CUT_PREMISE } else { TAG_MAIN };
            let boards = vec![Sel::new(main.width, main.length, n, tag)];
            out.mode = "プロテック".into();
            say!(
                UP,
                "SelectUpperBoards [プロテック]: 下用の確定値を踏襲 cutEffW={} needCut={} upperCount={n} needLengthCut={} tag={tag}",
                p.cut_eff_width,
                yes(p.need_cut),
                yes(cut)
            );
            out.protec = Protec { count: n, need_length_cut: cut, length_cut_eff: eff, ..p };
            return (boards, out);
        }
        say!(UP, "SelectUpperBoards [プロテック]: 下用サイズが許容外 → 通常選定へ");
    }
    if !flags.is_protec_mode && !shared {
        if let Some(std) = industry_size(product).and_then(|(w, l)| find_size(available, w, l)) {
            let (n, cut, eff) = length_count_with_cut(std.short(), product.length);
            let board = Sel::new(std.width, std.length, n, TAG_MAIN);
            if cut {
                out.length_cut_info.set(&format!("U_{}", board.key()), eff);
            }
            say!(UP, "SelectUpperBoards [業界標準ショートカット]: {} {n}枚 (製品{}x{}、needLengthCut={})", board.key(), product.width, product.length, yes(cut));
            return (vec![board], out);
        }
        if is_5x8(product) {
            if [(1250, 2500), (100, 2500), (30, 2500)].iter().all(|&(w, l)| find_size(available, w, l).is_some()) {
                say!(UP, "SelectUpperBoards [5×8ショートカット]: 1250x2500 1枚 + 100x2500 2枚 + 30x2500 1枚 (製品{}x{})", product.width, product.length);
                return (vec![Sel::new(1250, 2500, 1, ""), Sel::new(100, 2500, 2, TAG_WIDTH_FILL), Sel::new(30, 2500, 1, TAG_WIDTH_FILL)], out);
            }
            say!(UP, "SelectUpperBoards: 5×8該当だが必要サイズが在庫にない → 一般ロジックへ");
        }
    }
    let mut boards: Vec<Sel> = vec![];
    let mut main_w = 0;
    for b in sort_by_width(available, product.width, true, map, product.length, flags.stock_aware, "上用") {
        let (_, w, l) = orientation(b.width, b.length, product.width, UPPER);
        if w > product.width {
            say!(UP, "却下(幅超過): {}x{} effW={w}", b.width, b.length);
            continue;
        }
        if (w as f64) < product.width as f64 * 0.5 {
            say!(UP, "却下(幅不足): {}x{} effW={w}", b.width, b.length);
            continue;
        }
        if thin(&b) {
            say!(UP, "上用除外(補填専用): {}x{}", b.width, b.length);
            continue;
        }
        let n = if l > 0 { fd((product.length - 5).max(0), l).max(1) } else { 1 };
        boards.push(Sel::new(b.width, b.length, n, ""));
        if l * n > product.length {
            out.length_cut_info.set_default(&format!("U_{}", boards[0].key()), w);
        }
        main_w = w;
        say!(UP, "上用選択: {}x{} {n}枚 effW={w}", b.width, b.length);
        break;
    }
    if boards.is_empty() {
        say!(UP, "▼上用 狭幅パレット検出 → 小型ボードで幅方向カバー");
        out.narrow_pallet = true;
        return (narrow_upper(available, palette, product), out);
    }
    let post = if product.width - main_w > UPPER_WIDTH_TOLERANCE {
        width_fill_phase(&mut boards, main_w, product.width, product.width, product.length, available)
    } else {
        main_w
    };
    if post < product.width - UPPER_WIDTH_TOLERANCE {
        say!(UP, "[上用] 幅補填後もカバー不足({post} < {}) → カット前提選定へ", product.width);
        out.needs_wide_cut = true;
        let wide = wide_upper(available, product, map, fatigue);
        out.wide_fallback = wide.fallback;
        out.cut_info.update(&wide.cut_info);
        out.length_cut_info.update(&wide.length_cut_info);
        return (wide.boards, out);
    }
    upper_length_fill(&mut boards, product, available, map);
    upper_force_add(&mut boards, product, available, map);
    upper_width_correction(&mut boards, product, available);
    (boards, out)
}

// ------------------------------------------------------------------ まとめ
/// 丈カットの記録を作り直す(切る長さ・枚数)
pub fn recalc_length_cut(lower: &[Sel], upper: &[Sel], palette: &Palette, product: &Product, lower_protec: Option<&Protec>, upper_protec: Option<&Protec>) -> (Cuts, Cuts) {
    let (mut info, mut count) = (Cuts::default(), Cuts::default());
    let valid = |p: Option<&Protec>| p.is_some_and(|p| p.valid);
    if valid(lower_protec) || valid(upper_protec) {
        if let (Some(b), Some(p)) = (lower.first(), lower_protec.filter(|p| p.valid && p.need_length_cut)) {
            let key = format!("L_{}", b.key());
            info.set(&key, p.cut_eff_width);
            count.set(&key, p.len_cut_cnt.max(1));
            say!(ALG, "丈カット記録[下用/プロテック確定値]: {key} 通常{}枚+丈カット{}枚(→{}mm)", p.len_normal_cnt, p.len_cut_cnt, p.length_cut_eff);
        } else {
            say!(ALG, "RecalcLengthCutInfo[プロテック]: 丈カットなし");
        }
        return (info, count);
    }
    for (boards, prefix, target, base, category) in [(lower, "L_", palette.width, palette.length, LOWER), (upper, "U_", product.width, product.length, UPPER)] {
        for b in boards.iter().filter(|b| !fill(b) && b.tag != TAG_CUT_PREMISE) {
            let t = adjust_for_coverage(b.width, b.length, target, product.length, orientation(b.width, b.length, target, category), category);
            let key = format!("{prefix}{}", b.key());
            if t.2 > 0 && t.2 * b.count > base && !info.has(&key) {
                info.set(&key, t.1);
                count.set(&key, 1);
                let name = if category == LOWER { "パレット丈" } else { "製品丈" };
                say!(ALG, "丈カット記録[{category}]: {key} effLx{}={} > {name}{base}", b.count, t.2 * b.count);
            }
        }
    }
    length_fill_overshoot(lower, palette.length, "L_", palette.width, LOWER, &mut info, &mut count);
    length_fill_overshoot(upper, product.length, "U_", product.width, UPPER, &mut info, &mut count);
    (info, count)
}

fn length_fill_overshoot(boards: &[Sel], base: i64, prefix: &str, target: i64, category: &str, info: &mut Cuts, count: &mut Cuts) {
    if boards.iter().any(|b| b.tag == TAG_CUT_PREMISE) || info.0.iter().any(|(k, _)| k.starts_with(prefix)) {
        return;
    }
    let Some(last) = boards.iter().rfind(|b| b.tag == TAG_LENGTH_FILL && b.count > 0 && !FILLS.contains(&b.short())) else { return };
    let total: i64 = boards
        .iter()
        .filter(|b| b.tag != TAG_WIDTH_FILL && !(b.tag == TAG_LENGTH_FILL && FILLS.contains(&b.short())))
        .map(|b| if b.tag == TAG_LENGTH_FILL { b.short() } else { orientation(b.width, b.length, target, category).2 } * b.count)
        .sum();
    if total > base {
        let key = format!("{prefix}{}", last.key());
        info.set(&key, last.long());
        count.set(&key, 1);
        say!(ALG, "丈カット記録[{category}/丈補填]: {key} 丈合計{total} > 基準丈{base}({}mm はみ出し)", total - base);
    }
}

pub fn auto_select(available: &[Board], palette: &Palette, product: &Product, maps: Option<(&FatMap, &FatMap)>, fatigue: bool, flags: &Flags) -> Picked {
    let (lower, lower_result) = select_lower(available, palette, product, maps.map(|m| m.0), fatigue, flags);
    let (upper, upper_result) = select_upper(&lower, available, palette, product, maps.map(|m| m.1), fatigue, flags, &lower_result.protec);
    let (mut info, mut count) = recalc_length_cut(&lower, &upper, palette, product, Some(&lower_result.protec), Some(&upper_result.protec));
    for (k, v) in lower_result.length_cut_info.0.iter().chain(&upper_result.length_cut_info.0) {
        if !info.has(k) {
            info.set(k, *v);
            count.set(k, 1);
        }
    }
    let mut cut_info = lower_result.state.cut_info.clone();
    cut_info.update(&upper_result.cut_info);
    say!(ALG, "選定完了 下用:{}種 上用:{}種", lower.len(), upper.len());
    Picked { lower, upper, lower_result, upper_result, cut_info, length_cut_info: info, length_cut_count: count }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Tally {
    pub distance: f64,
    pub carry: f64,
    pub cut: f64,
    pub sheets: i64,
    pub cuts: i64,
    pub low: i64,
}

impl Tally {
    pub fn total(&self) -> f64 {
        self.distance + self.carry + self.cut
    }
    pub fn text(&self) -> String {
        let low = if self.low != 0 { format!(" / 在庫薄 {}枚", self.low) } else { String::new() };
        format!("{:.1}点(歩く {:.1} / 運ぶ {:.1} / 切る {:.1}・{}回 / 板 {}枚{low})", self.total(), self.distance, self.carry, self.cut, self.cuts, self.sheets)
    }
    fn rank(&self) -> (i64, i64, f64) {
        (self.low, self.cuts, format!("{:.6}", self.total()).parse().unwrap())          // Python の round(x, 6) と同じ丸め
    }
}

pub type Sizes = Vec<(i64, i64)>;

pub fn actual_fatigue(r: &Picked, maps: Option<(&FatMap, &FatMap)>, low: &Sizes) -> Tally {
    let (mut t, mut seen) = (Tally::default(), vec![]);
    for b in r.lower.iter().chain(&r.upper) {
        let size = (b.short(), b.long());
        let n = b.count.max(0);
        t.sheets += n;
        if low.contains(&size) {
            t.low += n;
        }
        t.carry += (fat_area_score1(b.width, b.length) + FAT_SHEET_SCORE) * n as f64;
        if !seen.contains(&size) {
            seen.push(size);
            t.distance += maps.and_then(|(l, u)| l.get(&b.key()).or_else(|| u.get(&b.key()))).map_or(FAT_DIST_DEFAULT, |e| e.dist);
        }
        if b.tag.trim() == TAG_CUT_PREMISE && n != 0 {
            t.cut += fat_cut_score1(size.0) * n as f64;
            t.cuts += n;
        }
    }
    for (key, line) in &r.length_cut_info.0 {
        if key.starts_with("L_") || key.starts_with("U_") {
            let n = r.length_cut_count.get(key).filter(|n| *n != 0).unwrap_or(1).max(1);
            t.cut += fat_cut_score1(*line) * n as f64;
            t.cuts += n;
        }
    }
    t
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub normal: Tally,
    pub fatigue: Tally,
    pub used_fatigue: bool,
    pub compared: bool,
}

impl Choice {
    pub fn why(&self) -> String {
        if !self.compared {
            return "プロテックは製品幅に合わせて切るのが決まりなので、比べずに疲労度の選定を採りました".into();
        }
        let (a, b, name) = if self.used_fatigue { (&self.fatigue, &self.normal, "疲労度の選定") } else { (&self.normal, &self.fatigue, "通常の選定") };
        if a.low < b.low {
            return format!("在庫薄の板が少ないので{name}を採りました(在庫考慮)");
        }
        if a.cuts < b.cuts {
            return format!("切る回数が少ないので{name}を採りました(カットは最終手段)");
        }
        if a.total() < b.total() {
            return format!("切る回数が同じで、合計点が低いので{name}を採りました");
        }
        format!("同じなので{name}を採りました")
    }
}

fn lowest_fatigue(available: &[Board], palette: &Palette, product: &Product, maps: (&FatMap, &FatMap), low: &Sizes, flags: &Flags) -> (Picked, Choice) {
    let f = auto_select(available, palette, product, Some(maps), true, flags);
    let ft = actual_fatigue(&f, Some(maps), low);
    if flags.is_protec_mode {
        return (f, Choice { normal: ft.clone(), fatigue: ft, used_fatigue: true, compared: false });
    }
    let n = auto_select(available, palette, product, None, false, flags);
    let nt = actual_fatigue(&n, Some(maps), low);
    let used = ft.rank() <= nt.rank();
    say!(ALG, "疲労度の比べ: 通常 {} / 疲労度 {} → {}", nt.text(), ft.text(), if used { "疲労度" } else { "通常" });
    (if used { f } else { n }, Choice { normal: nt, fatigue: ft, used_fatigue: used, compared: true })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Selection {
    pub result: Picked,
    pub choice: Option<Choice>,
    pub low_sizes: Sizes,
    pub avoided_low: bool,
    pub low_used: Vec<String>,
}

fn usable_without_low(trial: &Picked, full: &Picked) -> bool {
    let short = |p: &Picked| p.lower_result.wide_fallback || p.upper_result.wide_fallback;
    let narrow = |p: &Picked| p.lower_result.needs_narrow || p.upper_result.narrow_pallet;
    !(!full.lower.is_empty() && trial.lower.is_empty()
        || !full.upper.is_empty() && trial.upper.is_empty()
        || short(trial) && !short(full)
        || narrow(trial) && !narrow(full)
        || full.lower_result.protec.valid && !trial.lower_result.protec.valid)
}

/// 1件を選ぶ。疲労度の表があれば、通常の選定と比べて切る回数・点の低い方
pub fn select_boards(available: &[Board], palette: &Palette, product: &Product, maps: Option<(&FatMap, &FatMap)>, flags: &Flags) -> Selection {
    let mut low: Sizes = vec![];
    if flags.stock_aware {
        for b in available.iter().filter(|b| b.low) {
            if !low.contains(&(b.short(), b.long())) {
                low.push((b.short(), b.long()));
            }
        }
    }
    let once = |boards: &[Board]| match maps {
        Some(maps) => {
            let (r, c) = lowest_fatigue(boards, palette, product, maps, &low, flags);
            (r, Some(c))
        }
        None => (auto_select(boards, palette, product, None, false, flags), None),
    };
    let (full, choice) = once(available);
    if !low.is_empty() {
        let rest: Vec<Board> = available.iter().filter(|b| !b.low).cloned().collect();
        if !rest.is_empty() {
            let (trial, c) = once(&rest);
            if usable_without_low(&trial, &full) {
                say!(ALG, "在庫考慮: 在庫薄 {} 種を外して選べた", low.len());
                return Selection { result: trial, choice: c, low_sizes: low, avoided_low: true, low_used: vec![] };
            }
        }
        say!(ALG, "在庫考慮: 在庫薄を外すと選べないので、在庫薄も入れて選んだ");
    }
    let mut used: Vec<String> = vec![];
    for b in full.lower.iter().chain(&full.upper).filter(|b| low.contains(&(b.short(), b.long()))) {
        let name = format!("{}×{}", b.width, b.length);
        if !used.contains(&name) {
            used.push(name);
        }
    }
    Selection { result: full, choice, low_sizes: low, avoided_low: false, low_used: used }
}
