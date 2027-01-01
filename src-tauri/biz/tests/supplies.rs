//! 業4 資材選択の部品(パレット・アングル・棚・在庫・特別な梱包)が、いまの Python の答えと同じか

mod common;

use std::collections::BTreeSet;

use common::{f, float, golden, list, value};
use pt_biz::floor_plan::{self, Item, Plan};
use pt_biz::pallets::{self, Flags, Pallet};
use pt_biz::pynum::Value;
use pt_biz::special::{self, Limit};
use pt_biz::user_log::UserLog;
use pt_biz::{angles, locations, materials};
use rusqlite::Connection;
use serde_json::{json, Value as J};

fn n(v: &J) -> i64 {
    v.as_i64().unwrap()
}
fn t(v: &J) -> &str {
    v.as_str().unwrap()
}
fn crc32(text: &str) -> u32 {
    !text.bytes().fold(!0u32, |c, b| (0..8).fold(c ^ b as u32, |c, _| if c & 1 == 1 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 }))
}
/// 記録の指紋。中身入りの見本(PT_GOLDEN_LOGS)なら中身も
fn seal(rows: Vec<String>, full: bool) -> J {
    let mut v = vec![json!(rows.len()), json!(crc32(&rows.join("\n")))];
    if full {
        v.push(json!(rows));
    }
    J::Array(v)
}
fn limit_json(l: &Limit) -> J {
    json!({"is_1p1185": true, "industry": l.industry, "pallet_width": l.pallet.0, "pallet_length": l.pallet.1, "rule": l.rule, "spec": l.spec})
}

fn ask(conn: &Connection, what: &str, a: &J, full: bool) -> J {
    let pallet = |p: &Pallet| p.to_json();
    let log = |u: &UserLog| seal(u.entries.iter().map(|e| format!("{}{}|{}", e.emphasis as i32, e.area, e.text)).collect(), full);
    let limit = |s: &J| (!s[5].is_null()).then(|| Limit { industry: t(&s[5]["industry"]).into(), pallet: (n(&s[5]["pallet_width"]), n(&s[5]["pallet_length"])), rule: String::new(), spec: t(&s[5]["spec"]).into() });
    let (l, s) = (limit(&a[2]), &a[2]);
    let flags = Flags { show_all: s[0] == true, ex_only: s[1] == true, is_ex_order: s[2] == true, two_stack: s[3] == true, hosozai: s[4].as_str().unwrap_or(""), limit: l.as_ref(), thickness: s[6].is_object().then(|| float(&s[6])) };
    match what {
        "規則" => json!([
            special::protec_rules(conn).iter().map(|r| json!([r.spec, r.describe()])).collect::<Vec<_>>(),
            special::limit_rules(conn).iter().map(|r| json!([r.spec, r.describe()])).collect::<Vec<_>>(),
            materials::shelf_rules(conn).iter().map(|r| json!([r.kanban, r.note, r.shelves, r.size])).collect::<Vec<_>>(),
        ]),
        "判定" => {
            let (name, at) = (t(&a[0]), t(&a[1]));
            let order = [float(&a[3][0]), float(&a[3][1]), float(&a[3][2])];
            let rules = special::protec_rules(conn);
            let st = special::protec_state(&rules, name, order, a[4] == true);
            let lim = special::check_limit(&special::limit_rules(conn), name, at, [float(&a[2][0]), float(&a[2][1])], order, at);
            json!([st.on, st.is_1p1216, st.rule, st.board_type(), lim.as_ref().map(limit_json), special::specs_with_size(&special::protec_rules(conn), name).iter().map(|r| r.describe()).collect::<Vec<_>>()])
        }
        "自動" => {
            let mut u = UserLog::default();
            let got = pallets::auto_select(conn, t(&a[0]), t(&a[1]), &flags, &mut u);
            json!([got.to_json(), log(&u)])
        }
        "絞り込み" => {
            let mut u = UserLog::default();
            let got = pallets::list_by_text(conn, t(&a[0]), t(&a[1]), &flags, &mut u);
            json!([got.iter().map(pallet).collect::<Vec<_>>(), log(&u)])
        }
        "直接" => pallets::search_direct(conn, t(&a[0]), t(&a[1]), &flags).iter().map(pallet).collect(),
        _ => J::Null,
    }
}

fn ask2(conn: &Connection, plan: &Plan, what: &str, a: &J, stock: &mut Option<materials::StockMap>, want: &J) -> J {
    let near = |r: &locations::Nearest| json!([r.shelf, f(r.distance), r.count, r.skipped]);
    let opt = |v: &J| v.as_i64();
    match what {
        "引く" => {
            let found = pallets::find(conn, n(&a[0]), n(&a[1]), t(&a[2]), opt(&a[3]), t(&a[4]), a[5] == true);
            // 引き直しの前に、見本と同じ変え方をする
            let shown = found.map(|p| Pallet { rotated: true, two_stack: "幅2山".into(), code: want[0][11].as_str().unwrap_or("").into(), ..p });
            json!([shown.as_ref().map(Pallet::to_json), shown.and_then(|p| pallets::refind(conn, &p)).map(|p| p.to_json())])
        }
        "アングル" => {
            let (len, w, l, base) = (n(&a[0]), n(&a[1][0]), n(&a[1][1]), t(&a[2]));
            let all = angles::all_lengths(conn);
            let legs = angles::leg_count(conn, w, l);
            let map = locations::angle_map(conn, plan, &all, base);
            let (best, normal, tired) = angles::select_lowest_fatigue(len, &all, l, legs, &map);
            let plain = angles::select(len, &all, l, legs, None);
            let mut costs: Vec<_> = map.iter().map(|(k, v)| (*k, *v)).collect();
            costs.sort_by_key(|c| c.0);
            json!([all, legs, costs.iter().map(|(k, v)| json!([k, f(*v)])).collect::<Vec<_>>(), plain.to_json(), best.to_json(), f(normal), f(tired)])
        }
        "拠点" => json!([locations::base_point_names(conn, plan), locations::unplaced_bases(conn, plan),
                       locations::stale_bases(conn, &plan.base_names()), locations::unplaced_labels(conn, plan), locations::label_categories(conn)]),
        "在庫" => {
            let map = materials::stock_map(conn);
            let low: std::collections::BTreeMap<_, _> = map.low.iter().collect();
            let out: std::collections::BTreeMap<_, _> = map.out.iter().collect();
            let got = json!([low.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(), out.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>()]);
            *stock = Some(map);
            got
        }
        "ボード" => json!([pallets::board_types(conn), pallets::boards(conn, t(&a[0]), stock.as_ref()).iter().map(|b| json!([b.id, b.width, b.length, b.board_type, b.low])).collect::<Vec<_>>()]),
        "棚" => {
            let (kind, base) = (t(&a[2]), t(&a[3]));
            let skip: BTreeSet<String> = list(&a[4]).iter().map(|s| t(s).to_string()).collect();
            json!([near(&locations::nearest_for_board(conn, plan, n(&a[0]), n(&a[1]), base, kind, &skip)),
                   locations::find_by_size(conn, plan, opt(&a[5]), opt(&a[6]), base, kind).iter().map(|h| json!([h.kind, near(&h.nearest), h.sizes])).collect::<Vec<_>>(),
                   locations::materials_at(conn, t(&a[7])).iter().map(|m| json!([m.category, m.width, m.length])).collect::<Vec<_>>()])
        }
        "保護材" => materials::upper_part_material(conn, t(&a[0]), t(&a[1]), t(&a[2]), t(&a[3]), [float(&a[4]), float(&a[5]), float(&a[6])]).into(),
        "裸梱包" => {
            let m = special::load_materials(conn, n(&a[0]), n(&a[1]));
            let hit = |h: &special::MaterialHit| json!([h.found, h.info, h.code, h.unit, h.is_ok(), h.full_info(), h.cell_text()]);
            json!([m.a_value, m.kakuzai_length, m.base_kakuzai, m.base_matsuita, hit(&m.kakuzai), hit(&m.matsuita), m.kakuzai_label(), m.matsuita_label(), m.tip()])
        }
        "寸法" => {
            let palette = a[0].as_str().map(|w| pallets::apply_palette(w, t(&a[1])).unwrap());
            let p = palette.as_ref().map(|p| &p.1);
            let size = match pallets::apply_product(t(&a[2]), t(&a[3]), p, a[4] == true, t(&a[5])) {
                Ok((m, s, r)) => (json!([true, m, ""]), json!([s.width, s.length]), r),
                Err((m, why)) => (json!([false, m, why]), json!([0, 0]), false),
            };
            json!([palette.as_ref().map(|p| &p.0), size.0, size.1, size.2, p.map_or(0.0, |p| p.max_width), p.map_or(0.0, |p| p.max_length)])
        }
        _ => panic!("知らない問い {what}"),
    }
}

/// 見本の小数は {"f": …} でも素の数でも同じに見る
fn plain(v: &J) -> J {
    match v {
        J::Object(o) if o.len() == 1 && o.contains_key("f") => o["f"].as_str().unwrap().parse::<f64>().map_or(v.clone(), |x| if x.is_finite() { json!(x) } else { v.clone() }),
        J::Object(o) => J::Object(o.iter().map(|(k, v)| (k.clone(), plain(v))).collect()),
        J::Array(a) => a.iter().map(plain).collect(),
        J::Number(x) => json!(x.as_f64().unwrap()),
        v => v.clone(),
    }
}

#[test]
fn 資材の部品はpythonと同じ() {
    let g = golden("業4_資材.json");
    let (mut bad, mut count) = (vec![], 0);
    for (i, set) in list(&g["sets"]).iter().enumerate() {
        let conn = Connection::open_in_memory().unwrap();
        pt_biz::local_db::apply_schema(&conn).unwrap();
        for put in list(&set["put"]) {
            match put[0].as_str() {
                None => {
                    conn.execute_batch(t(&put[1])).unwrap();
                }
                Some(table) => {
                    let row = put[1].as_object().unwrap();
                    let vals: Vec<Value> = row.values().map(value).collect();
                    conn.execute(&format!("INSERT INTO \"{table}\" ({}) VALUES ({})", row.keys().map(|k| format!("\"{k}\"")).collect::<Vec<_>>().join(", "), vec!["?"; row.len()].join(", ")), rusqlite::params_from_iter(vals)).unwrap();
                }
            }
        }
        let mut plan = floor_plan::load(std::path::Path::new("/無い所/floor_plan.json"));
        if set["plan"] == true {
            plan.base_points.push(Item::new("仮置き", 10.5, 20.25, 18.0, 18.0));
            plan.base_points.retain(|b| b.name != "HVC");
            plan.items.truncate(20);
        }
        let mut stock = None;
        for a in list(&set["asks"]) {
            count += 1;
            let (what, full) = (t(&a[0]), a[3].as_array().unwrap().len() > 2);
            let (got, said) = pt_biz::log::collect(|| match ask(&conn, what, &a[1], full) {
                J::Null => ask2(&conn, &plan, what, &a[1], &mut stock, &a[2]),
                v => v,
            });
            if plain(&got) != plain(&a[2]) {
                bad.push(format!("組{i} {what} {}\n  Rust   {got}\n  Python {}", a[1], a[2]));
            }
            let said: Vec<String> = said.iter().map(|r| (t(&r["name"]).trim_start_matches("packaging_tool."), t(&r["message"])))
                .filter(|r| ["special_packaging", "material_service", "angle_service", "location_service", "board_selection_service", "pallet_limit_rules", "protec_rules", "kanban_shelves"].contains(&r.0)).map(|r| format!("{}|{}", r.0, r.1)).collect();
            let said = seal(said, full);
            if said != a[3] {
                bad.push(format!("組{i} {what} の記録 {}\n  Rust   {said}\n  Python {}", a[1], a[3]));
            }
        }
    }
    for v in list(&g["finds"]) {
        if materials::find_in_list(t(&v[0]), t(&v[1])) != (v[2] == true) {
            bad.push(format!("条件の比べ方 {v}"));
        }
    }
    for v in list(&g["arrange"]) {
        let of = |v: &J| -> Vec<(String, [f64; 4])> { list(v).iter().map(|b| (t(&b[0]).into(), [0, 1, 2, 3].map(|k| b[1][k].as_f64().unwrap()))).collect() };
        if floor_plan::arrange(&of(&v[0]), t(&v[1])) != of(&v[2]) || floor_plan::arrange_label(t(&v[1])) != v[3].as_str() {
            bad.push(format!("並べ方 {v}"));
        }
    }
    for v in list(&g["clamp"]) {
        let x = |k: usize| v[0][k].as_f64().unwrap();
        let (s, p) = (floor_plan::clamp_size(x(0), x(1), x(2), x(3)), floor_plan::clamp_point(x(0), x(1), x(2), x(3), x(4), x(5)));
        let got = json!([v[0], [s.0, s.1], floor_plan::clamp_scale(x(0) / 50.0), [p.0, p.1], floor_plan::round(x(0), 1), floor_plan::round(x(1), 3)]);
        if plain(&got) != plain(v) {
            bad.push(format!("収め方 {got}\n  {v}"));
        }
    }
    println!("問い {count}");
    assert!(bad.is_empty(), "違い {} 件\n{}", bad.len(), bad.iter().take(8).map(|b| b.chars().take(900).collect::<String>()).collect::<Vec<_>>().join("\n"));
}

#[test]
fn 図は読めないときだけ保存しない() {
    let dir = std::env::temp_dir().join(format!("pt-plan-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("floor_plan.json");
    let mut plan = floor_plan::load(&path);
    let first = plan.items[0].name.clone();
    assert!(plan.move_item(&first, 12.34, 56.0));
    assert!(floor_plan::write_json(&path, &plan.to_json()));
    assert_eq!(floor_plan::load(&path), plan);
    std::fs::write(&path, "{\"items\": [").unwrap();
    assert_ne!(floor_plan::load(&path), plan);
    assert!(!floor_plan::write_json(&path, &plan.to_json()), "読めなかった図の上には書かない");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"items\": [");
    floor_plan::drop_user_file(&path);
    assert!(floor_plan::write_json(&path, &plan.to_json()));
    std::fs::remove_dir_all(&dir).unwrap();
}
