//! 業4・業5 ボードの選定・自動配置・敷き詰めが、いまの Python の答えと同じか

mod common;

use common::golden;
use pt_biz::board_select::{apply_protec_rules, recalc_length_cut, select_boards, Flags, Tally};
use pt_biz::boards::{build_fatigue_map, Board, Palette, Product, Protec, Sel, LOWER, UPPER, Picked};
use pt_biz::placement::{auto_place, PlaceFlags, Placed, Plan};
use pt_biz::tiling;
use serde_json::{json, Value as J};

fn n(v: &J) -> i64 {
    v.as_i64().unwrap()
}
fn sels(v: &J) -> Vec<Sel> {
    v.as_array().unwrap().iter().map(|b| Sel::new(n(&b[0]), n(&b[1]), n(&b[2]), b[3].as_str().unwrap())).collect()
}
fn rows(v: &[Sel]) -> J {
    v.iter().map(Sel::json).collect()
}
fn crc32(text: &str) -> u32 {
    !text.bytes().fold(!0u32, |c, b| (0..8).fold(c ^ b as u32, |c, _| if c & 1 == 1 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 }))
}
fn tally(t: &Tally) -> J {
    json!([t.distance, t.carry, t.cut, t.sheets, t.cuts, t.low, t.text()])
}

fn picked(r: &Picked) -> J {
    let (lo, up) = (&r.lower_result, &r.upper_result);
    let st = &lo.state;
    json!({
        "lower": rows(&r.lower), "upper": rows(&r.upper), "cut_info": r.cut_info.json(), "length_cut_info": r.length_cut_info.json(), "length_cut_count": r.length_cut_count.json(),
        "lower_result": [st.remaining_len, st.selected_count, st.pass1_done, st.pass15_used, st.narrow_pallet, st.cut_info.json(), lo.post_fill_max_w, lo.needs_wide_cut, lo.needs_narrow, lo.wide_fallback,
                         lo.length_cut_info.json(), lo.protec.json()],
        "upper_result": [up.mode, up.narrow_pallet, up.needs_wide_cut, up.wide_fallback, up.cut_info.json(), up.length_cut_info.json(), up.protec.json()],
    })
}

#[test]
fn 選定と配置はpythonと同じ() {
    let g = golden("業4_選定と配置.json");
    let (mut bad, mut tiles) = (vec![], 0);
    let cases = g["cases"].as_array().unwrap();
    for (i, c) in cases.iter().enumerate() {
        let (_, said) = pt_biz::log::collect(|| {
        let stock = &g["stocks"][n(&c["stock"]) as usize];
        let boards: Vec<Board> = stock["rows"].as_array().unwrap().iter().map(|r| Board { width: n(&r[0]), length: n(&r[1]), low: r[2].as_bool().unwrap() }).collect();
        let (palette, product) = (Palette::new(n(&c["palette"][0]), n(&c["palette"][1])), Product { width: n(&c["product"][0]), length: n(&c["product"][1]) });
        let f = &c["flags"];
        let flags = Flags { stock_aware: f[0] == true, is_protec_mode: f[1] == true, is_protec_1p1216: f[2] == true, last_hosozai: f[3].as_str().unwrap() };
        let dist = |w: i64, l: i64| Ok::<_, ()>(stock["dist"][format!("{}x{}", w.min(l), w.max(l))].as_f64());
        let map = |w, l, category| build_fatigue_map(&boards, w, l, category, dist).unwrap();
        let maps = (c["map"] == true).then(|| (map(palette.width, palette.length, LOWER), map(product.width, product.length, UPPER)));
        let got = select_boards(&boards, &palette, &product, maps.as_ref().map(|m| (&m.0, &m.1)), &flags);
        let mut out = picked(&got.result);
        out["choice"] = got.choice.as_ref().map_or(J::Null, |c| json!([tally(&c.normal), tally(&c.fatigue), c.used_fatigue, c.compared, c.why()]));
        let mut low = got.low_sizes.clone();
        low.sort();
        out["low"] = json!([low, got.avoided_low, got.low_used]);
        let mut check = |what: &str, mine: J, want: &J| {
            if mine != *want {
                bad.push(format!("{i} {what}\n  Rust   {mine}\n  Python {want}"));
            }
        };
        for (k, want) in c["out"].as_object().unwrap() {
            check(k, out[k].clone(), want);
        }
        let (lo, up) = (&got.result.lower_result, &got.result.upper_result);
        let (lower, upper) = (sels(&c["placing"][0]), sels(&c["placing"][1]));
        let how = PlaceFlags { narrow_lower: lo.needs_narrow, narrow_upper: up.narrow_pallet, protec: lo.protec.clone(), is_protec_mode: flags.is_protec_mode };
        let plan = auto_place(&lower, &upper, &palette, &product, &how).json();
        for (k, want) in c["plan"].as_object().unwrap() {
            check(k, plan[k].clone(), want);
        }
        let mut hand = sels(&c["hand"]);
        let p: Protec = apply_protec_rules(&mut hand, &product, &palette);
        check("手で足した行のプロテック", json!([p.json(), rows(&hand)]), &c["hand_out"]);
        let (info, count) = recalc_length_cut(&lower, &upper, &palette, &product, None, None);
        check("丈カットの作り直し", json!([info.json(), count.json()]), &c["recalc"]);
        for (t, (is_upper, share)) in c["tiling"].as_array().into_iter().flatten().zip([(true, false), (true, true), (false, false)]) {
            let cands = tiling::solve(&tiling::build_stock(&boards), &tiling::bounds(is_upper, share, &product, &palette));
            let axes: Vec<J> = tiling::pick_axes(&cands)
                .into_iter()
                .map(|c| {
                    let Some(c) = c else { return J::Null };
                    tiles += 1;
                    let mut plan = Plan::new(palette.clone(), product);
                    tiling::place(&mut plan, c, if is_upper { UPPER } else { LOWER });
                    let mut v = c.json();
                    v.as_array_mut().unwrap().extend([rows(&tiling::selected(c)), plan.placed.iter().map(Placed::json).collect()]);
                    v
                })
                .collect();
            check("敷き詰め", json!([cands.len(), axes]), t);
        }
        });
        let said: Vec<String> = said.iter().map(|r| format!("{}|{}", r["name"].as_str().unwrap().trim_start_matches("packaging_tool."), r["message"].as_str().unwrap())).collect();
        if json!([said.len(), crc32(&said.join("\n"))]) != c["log"] {
            let want: Vec<&str> = c["log_text"].as_array().into_iter().flatten().map(|t| t.as_str().unwrap()).collect();
            let at = (0..said.len().max(want.len())).find(|&k| said.get(k).map(String::as_str) != want.get(k).copied()).unwrap_or(0);
            let near = |v: Vec<&str>| v.iter().skip(at.saturating_sub(1)).take(3).copied().collect::<Vec<_>>().join(" / ");
            bad.push(format!("{i} 記録 {}行 / {} の {at}行目\n  Rust   {}\n  Python {}", said.len(), c["log"], near(said.iter().map(String::as_str).collect()), near(want)));
        }
    }
    println!("{} 場面・敷き詰めの案 {tiles}", cases.len());
    assert!(cases.len() > 300 && tiles > 200);
    assert!(bad.is_empty(), "違い {} 件\n{}", bad.len(), bad.iter().take(6).map(|b| b.chars().take(1500).collect::<String>()).collect::<Vec<_>>().join("\n"));
}
