//! "Over de grens": the buses, trams and trains just across Belgium's borders, from the open
//! timetables of Germany, Luxembourg and France, cut to a strip along the border so the file stays
//! small. Out comes one GTFS feed (every id prefixed with its source), which the pipeline then
//! builds like any operator's.
//!
//! - The strip: within STRIP_M of a Belgian stop. A trip keeps its calls in the strip and needs two.
//! - A trip a Belgian operator already runs (the same stops at the same minutes: a TEC bus to
//!   Luxembourg, a CFL train to Liège) is left out where it overlaps, so it isn't listed twice.
//! - Shapes are cut to the part of the route that is kept.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs::File,
    io::Write,
    path::Path,
};
type Res<T> = Result<T, Box<dyn std::error::Error>>;

#[allow(dead_code)] // licence and attribution: for whoever reads the list
pub struct Source {
    /// The file is `<input>/border-<id>.zip`.
    pub id: &'static str,
    pub url: &'static str,
    pub licence: &'static str,
    pub attribution: &'static str,
}

const GTFS_DE: &str = "GTFS.DE, data by DELFI e.V.";
/// Only sources whose licence lets anyone republish them. Not the Netherlands (no stated licence;
/// access needs a signed agreement), nor French feeds under ODbL with extra conditions or none stated.
pub const SOURCES: &[Source] = &[
    Source { id: "de-nv", url: "https://download.gtfs.de/germany/nv_free/latest.zip", licence: "CC BY 4.0", attribution: GTFS_DE },
    Source { id: "de-rv", url: "https://download.gtfs.de/germany/rv_free/latest.zip", licence: "CC BY 4.0", attribution: GTFS_DE },
    Source {
        id: "lu",
        url: "https://data.public.lu/en/datasets/horaires-et-arrets-des-transport-publics-gtfs/",
        licence: "CC BY 4.0",
        attribution: "Administration des transports publics (Luxembourg)",
    },
    Source { id: "ilevia", url: "https://media.ilevia.fr/opendata/gtfs.zip", licence: "Licence Ouverte 2.0", attribution: "Ilévia (MEL)" },
    Source {
        id: "fluo",
        url: "https://transport.data.gouv.fr/resources/83635/download",
        licence: "Licence Ouverte 2.0",
        attribution: "Région Grand Est (Fluo)",
    },
    Source { id: "stibus", url: "https://transport.data.gouv.fr/resources/84240/download", licence: "Licence Ouverte 2.0", attribution: "Stibus (Maubeuge)" },
    Source {
        id: "transvilles",
        url: "https://www.data.gouv.fr/api/1/datasets/r/982e0826-4118-42d9-9b73-c3d3b455cd4f",
        licence: "Licence Ouverte 2.0",
        attribution: "SIMOUV (Transvilles, Valenciennes)",
    },
    Source {
        id: "tgl",
        url: "https://www.data.gouv.fr/api/1/datasets/r/4f11e16d-e326-44fe-b18a-d83e7d041806",
        licence: "Licence Ouverte 2.0",
        attribution: "Grand Longwy Agglomération (TGL)",
    },
];
pub const ATTRIBUTION: &str = "Across the border: GTFS.DE, data by DELFI e.V. (CC BY 4.0); Administration des transports publics, Luxembourg (CC BY 4.0); Ilévia, Fluo Grand Est, Stibus, Transvilles and TGL via transport.data.gouv.fr (Licence Ouverte 2.0)";

/// How far beyond Belgium: Aachen, Lille and Luxembourg city lie within it.
pub const STRIP_M: f64 = 20_000.0;
/// A line is kept when it comes this close to Belgium (a city's own lines that never do are not).
pub const NEAR_M: f64 = 5_000.0;
/// A foreign stop and a Belgian one this close are the same place, for telling a trip listed twice.
pub const SAME_STOP_M: f64 = 300.0;
const BELGIAN: [&str; 4] = ["delijn", "nmbssncb", "stibmivb", "tec"];

fn metres(y1: f64, x1: f64, y2: f64, x2: f64) -> f64 {
    let k = (y1.to_radians() / 2.0 + y2.to_radians() / 2.0).cos();
    let (dy, dx) = ((y2 - y1) * 111_195.0, (x2 - x1) * 111_195.0 * k);
    (dy * dy + dx * dx).sqrt()
}

/// The places within some metres of a set of points, on a grid of about a kilometre.
pub struct Strip {
    cells: HashSet<(i32, i32)>,
}
const CY: f64 = 0.01;
const CX: f64 = 0.015;
fn cell(y: f64, x: f64) -> (i32, i32) {
    ((y / CY).floor() as i32, (x / CX).floor() as i32)
}
impl Strip {
    pub fn new(points: &[(f64, f64)], r: f64) -> Strip {
        let own: HashSet<(i32, i32)> = points.iter().map(|&(y, x)| cell(y, x)).collect();
        let mut cells = HashSet::new();
        for &(cy, cx) in &own {
            let y = (cy as f64 + 0.5) * CY;
            let (my, mx) = (111_195.0 * CY, 111_195.0 * CX * y.to_radians().cos());
            // One cell more than the radius: a point anywhere in a cell is within the cell's reach.
            let (ny, nx) = ((r / my).ceil() as i32 + 1, (r / mx).ceil() as i32 + 1);
            for dy in -ny..=ny {
                for dx in -nx..=nx {
                    let (fy, fx) = ((dy.abs() - 1).max(0) as f64 * my, (dx.abs() - 1).max(0) as f64 * mx);
                    if fy * fy + fx * fx <= r * r {
                        cells.insert((cy + dy, cx + dx));
                    }
                }
            }
        }
        Strip { cells }
    }
    pub fn has(&self, y: f64, x: f64) -> bool {
        self.cells.contains(&cell(y, x))
    }
}

/// Belgium's outline (lon, lat), from Natural Earth (public domain), simplified to about 300 m: which
/// stops of Belgian operators are in Belgium (TEC and De Lijn also run into Luxembourg city and Lille).
#[rustfmt::skip]
const BELGIUM: [[f64; 2]; 347] = [
    [2.5218, 51.0875], [2.5420, 51.0969], [2.5799, 51.1048], [2.7157, 51.1695], [2.9236, 51.2465], [3.1248, 51.3297],
    [3.3494, 51.3752], [3.3581, 51.3367], [3.3532, 51.2886], [3.3674, 51.2635], [3.3917, 51.2468], [3.4219, 51.2380],
    [3.4539, 51.2356], [3.5012, 51.2403], [3.5034, 51.2740], [3.5143, 51.2810], [3.6095, 51.2904], [3.7573, 51.2623],
    [3.7762, 51.2545], [3.7814, 51.2199], [3.8087, 51.2053], [3.9270, 51.2063], [3.9495, 51.2108], [3.9950, 51.2332],
    [4.1190, 51.2724], [4.1686, 51.2969], [4.2079, 51.3306], [4.2215, 51.3680], [4.2411, 51.3566], [4.2561, 51.3284],
    [4.3030, 51.2961], [4.3081, 51.2836], [4.2967, 51.2676], [4.3164, 51.2768], [4.3308, 51.2961], [4.2893, 51.3091],
    [4.2831, 51.3501], [4.2611, 51.3694], [4.2901, 51.3688], [4.3456, 51.3523], [4.3922, 51.3504], [4.4112, 51.3567],
    [4.4162, 51.3740], [4.3799, 51.4095], [4.3892, 51.4346], [4.3771, 51.4429], [4.4294, 51.4620], [4.5126, 51.4774],
    [4.5252, 51.4759], [4.5332, 51.4676], [4.5215, 51.4286], [4.5406, 51.4201], [4.5827, 51.4226], [4.6301, 51.4182],
    [4.6539, 51.4262], [4.7312, 51.4856], [4.7642, 51.4962], [4.8136, 51.4841], [4.8239, 51.4756], [4.8261, 51.4606],
    [4.8154, 51.4311], [4.8227, 51.4137], [4.7791, 51.4264], [4.7678, 51.4254], [4.7621, 51.4134], [4.7833, 51.4076],
    [4.8533, 51.4061], [4.9103, 51.3919], [4.9319, 51.3956], [4.9571, 51.4110], [4.9958, 51.4467], [5.0121, 51.4743],
    [5.0275, 51.4768], [5.0603, 51.4620], [5.0799, 51.4385], [5.0653, 51.4059], [5.0617, 51.3843], [5.0681, 51.3745],
    [5.1026, 51.3507], [5.1229, 51.3134], [5.1402, 51.3074], [5.1973, 51.3083], [5.2149, 51.2943], [5.2154, 51.2587],
    [5.2330, 51.2559], [5.2707, 51.2618], [5.3891, 51.2587], [5.4716, 51.2881], [5.4932, 51.2865], [5.5167, 51.2772],
    [5.5352, 51.2620], [5.5455, 51.2199], [5.5684, 51.2077], [5.6250, 51.1969], [5.6590, 51.1791], [5.7308, 51.1838],
    [5.7814, 51.1524], [5.8291, 51.1565], [5.8405, 51.1389], [5.8264, 51.1302], [5.8232, 51.1187], [5.8460, 51.1034],
    [5.8267, 51.0969], [5.8049, 51.0966], [5.8118, 51.0823], [5.7988, 51.0615], [5.7913, 51.0550], [5.7796, 51.0613],
    [5.7715, 51.0581], [5.7640, 51.0352], [5.7776, 51.0236], [5.7224, 50.9594], [5.7447, 50.9632], [5.7640, 50.9594],
    [5.7224, 50.9117], [5.6945, 50.9037], [5.6223, 50.8527], [5.6245, 50.8303], [5.6407, 50.8150], [5.7005, 50.7956],
    [5.6884, 50.7608], [5.7066, 50.7542], [5.7278, 50.7542], [5.7524, 50.7734], [5.7932, 50.7521], [5.9949, 50.7499],
    [5.9942, 50.7426], [6.0108, 50.7371], [6.0115, 50.7085], [6.0810, 50.7135], [6.1002, 50.7013], [6.1611, 50.6422],
    [6.1478, 50.6368], [6.1594, 50.6224], [6.1800, 50.6155], [6.2491, 50.6144], [6.2513, 50.6084], [6.2329, 50.5871],
    [6.1791, 50.5620], [6.1607, 50.5436], [6.1773, 50.5302], [6.1708, 50.5180], [6.1906, 50.5152], [6.1826, 50.5066],
    [6.2072, 50.4863], [6.2556, 50.4946], [6.2754, 50.4880], [6.3369, 50.4810], [6.3233, 50.4660], [6.3316, 50.4469],
    [6.3512, 50.4336], [6.3377, 50.3681], [6.3725, 50.3294], [6.3745, 50.3155], [6.3620, 50.3070], [6.3355, 50.3039],
    [6.2995, 50.3089], [6.2860, 50.3039], [6.2694, 50.2865], [6.2718, 50.2674], [6.2534, 50.2568], [6.1896, 50.2427],
    [6.1572, 50.2227], [6.1468, 50.2140], [6.1602, 50.2045], [6.1651, 50.1819], [6.1517, 50.1693], [6.1232, 50.1649],
    [6.1158, 50.1455], [6.1295, 50.1340], [6.1175, 50.1205], [6.1026, 50.1247], [6.0971, 50.1513], [6.0842, 50.1593],
    [6.0386, 50.1484], [6.0141, 50.1536], [5.9983, 50.1750], [5.9829, 50.1671], [5.9616, 50.1656], [5.9411, 50.1283],
    [5.8724, 50.0969], [5.8644, 50.0675], [5.8377, 50.0474], [5.8364, 50.0185], [5.8027, 50.0025], [5.8015, 49.9887],
    [5.8126, 49.9776], [5.8016, 49.9638], [5.7637, 49.9468], [5.7190, 49.8914], [5.7149, 49.8819], [5.7488, 49.8673],
    [5.7581, 49.8582], [5.7319, 49.8600], [5.7269, 49.8452], [5.7365, 49.8394], [5.7246, 49.8343], [5.7202, 49.8247],
    [5.7277, 49.8002], [5.7383, 49.7888], [5.7592, 49.7845], [5.7785, 49.7730], [5.8021, 49.7429], [5.8054, 49.7219],
    [5.8317, 49.7136], [5.8502, 49.7140], [5.8573, 49.7004], [5.8423, 49.6739], [5.8458, 49.6666], [5.8799, 49.6577],
    [5.8855, 49.6435], [5.8300, 49.5828], [5.8469, 49.5767], [5.8374, 49.5611], [5.8145, 49.5451], [5.7907, 49.5378],
    [5.7463, 49.5494], [5.7103, 49.5311], [5.6446, 49.5438], [5.6197, 49.5355], [5.6023, 49.5137], [5.5789, 49.5139],
    [5.5476, 49.5234], [5.4777, 49.4952], [5.4561, 49.4989], [5.4499, 49.5078], [5.4502, 49.5458], [5.4021, 49.6025],
    [5.3835, 49.6133], [5.3349, 49.6258], [5.3217, 49.6126], [5.2979, 49.6133], [5.2907, 49.6264], [5.2938, 49.6405],
    [5.3064, 49.6475], [5.2994, 49.6625], [5.2592, 49.6913], [5.1925, 49.6828], [5.1694, 49.6872], [5.1364, 49.7053],
    [5.0819, 49.7527], [5.0263, 49.7667], [4.9710, 49.7971], [4.8842, 49.7841], [4.8580, 49.7866], [4.8490, 49.7942],
    [4.8492, 49.8316], [4.8349, 49.8530], [4.8594, 49.8917], [4.8602, 49.9133], [4.8446, 49.9317], [4.7973, 49.9443],
    [4.7839, 49.9583], [4.8267, 50.0360], [4.8272, 50.0641], [4.8460, 50.0907], [4.8629, 50.0841], [4.8705, 50.1223],
    [4.8719, 50.1398], [4.8627, 50.1476], [4.8314, 50.1434], [4.8201, 50.1464], [4.8156, 50.1613], [4.7886, 50.1534],
    [4.6819, 50.0839], [4.6734, 50.0662], [4.6806, 50.0483], [4.6729, 50.0164], [4.6567, 49.9891], [4.6458, 49.9845],
    [4.6042, 49.9802], [4.4648, 49.9356], [4.4351, 49.9323], [4.2776, 49.9602], [4.2011, 49.9530], [4.1317, 49.9750],
    [4.1396, 49.9745], [4.1282, 50.0058], [4.1373, 50.0251], [4.1629, 50.0418], [4.2100, 50.0602], [4.1806, 50.1272],
    [4.1706, 50.1305], [4.1399, 50.1236], [4.1258, 50.1282], [4.1527, 50.2045], [4.1679, 50.2225], [4.2013, 50.2415],
    [4.1976, 50.2585], [4.1628, 50.2730], [4.1503, 50.2695], [4.1510, 50.2563], [4.1437, 50.2516], [4.1253, 50.2571],
    [4.0979, 50.2948], [4.0559, 50.3146], [4.0227, 50.3381], [4.0033, 50.3441], [3.9821, 50.3426], [3.9186, 50.3255],
    [3.8959, 50.3253], [3.8402, 50.3452], [3.7550, 50.3463], [3.7334, 50.3372], [3.6969, 50.2982], [3.6617, 50.3193],
    [3.6444, 50.4455], [3.6083, 50.4765], [3.5637, 50.4865], [3.4991, 50.4868], [3.4867, 50.4927], [3.4980, 50.5119],
    [3.4771, 50.5199], [3.4629, 50.5191], [3.4292, 50.5018], [3.3611, 50.4898], [3.2999, 50.5075], [3.2710, 50.5269],
    [3.2643, 50.5702], [3.2298, 50.6554], [3.2438, 50.6721], [3.2324, 50.6959], [3.2244, 50.7052], [3.1969, 50.7092],
    [3.1890, 50.7151], [3.1462, 50.7689], [3.1292, 50.7791], [3.1033, 50.7841], [2.9714, 50.7578], [2.9302, 50.7362],
    [2.9001, 50.7031], [2.8869, 50.6966], [2.7867, 50.7234], [2.7682, 50.7332], [2.7438, 50.7662], [2.7066, 50.7888],
    [2.6919, 50.8088], [2.6204, 50.8165], [2.6066, 50.8348], [2.5867, 50.8454], [2.5967, 50.8676], [2.5769, 50.9115],
    [2.6117, 50.9412], [2.6084, 50.9611], [2.5570, 51.0012], [2.5370, 51.0646], [2.5218, 51.0875],
];

/// Whether a place is in Belgium.
pub fn in_belgium(y: f64, x: f64) -> bool {
    let mut inside = false;
    let mut j = BELGIUM.len() - 1;
    for i in 0..BELGIUM.len() {
        let ([xi, yi], [xj, yj]) = (BELGIUM[i], BELGIUM[j]);
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// A stop's name without the codes German timetables add for the bay or direction ("lw", "sw", "H11").
pub fn tidy(name: &str) -> String {
    // "Kullen -> Uniklinik": the stop, for buses towards Uniklinik.
    let name = match name.find("->") {
        Some(i) => name[..i].trim_end().trim_end_matches('(').trim_end(),
        None => name,
    };
    let code = |w: &str| w == "lw" || w == "sw" || (w.len() > 1 && w.starts_with('H') && w[1..].chars().all(|c| c.is_ascii_digit()));
    name.split(' ').filter(|w| !code(w)).collect::<Vec<_>>().join(" ")
}

/// Long-distance coaches and trains: booked on their own, not local transport (and the ICE through
/// Belgium is in NMBS's file already).
pub fn long_distance(agency: &str) -> bool {
    let a = agency.to_lowercase();
    ["flixbus", "fernverkehr", "blablacar"].iter().any(|w| a.contains(w))
}

/// Who runs a line: its agency, or the feed's only one when the line names none.
pub fn line_operator(agency_id: &str, agencies: &HashMap<String, String>) -> Option<String> {
    match agencies.get(agency_id) {
        Some(n) => Some(n.clone()),
        None if agencies.len() == 1 => agencies.values().next().cloned(),
        None => None,
    }
}

/// An operator as its buses and stops name it: "RGTR", not "Régime Général des Transports Routiers".
pub fn shown_name(raw: &str) -> String {
    // A code some German feeds put first ("8003A5 DB Regio AG NRW").
    let raw = match raw.split_once(' ') {
        Some((code, rest)) if code.len() == 6 && code.chars().all(|c| c.is_ascii_hexdigit()) && code.chars().any(|c| c.is_ascii_digit()) => rest,
        _ => raw,
    };
    let known = [
        ("Aachener Straßenbahn", "ASEAG"),
        ("Régime Général des Transports Routiers", "RGTR"),
        ("Société Nationale des Chemins de Fer Luxembourgeois", "CFL"),
        ("Chemins de Fer Luxembourgeois", "CFL"),
        ("ILEVIA", "Ilévia"),
        ("stibus", "Stibus"),
        ("DB Regio AG NRW", "DB Regio NRW"),
        ("AVV Handeingabe", "AVV"),
    ];
    known.iter().find(|(k, _)| k.eq_ignore_ascii_case(raw)).map(|(_, v)| v.to_string()).unwrap_or_else(|| raw.to_string())
}

/// Writes who runs each line into the finished file (table operators: route, name), for the lines in it.
pub fn label(db: &rusqlite::Connection, lines: &[(String, String)]) -> Res<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS operators(route TEXT PRIMARY KEY, name TEXT NOT NULL) WITHOUT ROWID")?;
    let mut ins = db.prepare("INSERT OR REPLACE INTO operators SELECT id, ?2 FROM routes WHERE id=?1")?;
    for (route, name) in lines {
        ins.execute([route, name])?;
    }
    Ok(())
}

/// Whether a line's stops come near the border (`near`: the strip of NEAR_M).
pub fn comes_near(near: &Strip, stops: &[(f64, f64)]) -> bool {
    stops.iter().any(|&(y, x)| near.has(y, x))
}

/// GTFS's extended route types as the basic ones the app knows (coaches are buses).
pub fn basic(t: i32) -> Option<i32> {
    Some(match t {
        0..=7 | 11 | 12 => t,
        100..=199 => 2,
        200..=299 | 700..=799 | 800 => 3,
        400..=405 => 1,
        900..=999 => 0,
        1000..=1099 | 1200 => 4,
        1300 => 6,
        1400 => 7,
        _ => return None,
    })
}

/// The longest stretch of a trip that isn't listed twice: `dup[i]` says call i is also a Belgian
/// operator's (the same place, the same minute). A hop between two such calls is theirs; the stretch
/// keeps the calls on either side of the hops that are not. None when nothing is left.
pub fn longest_own(dup: &[bool]) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    let mut start = None;
    for i in 0..dup.len().saturating_sub(1) {
        let own = !(dup[i] && dup[i + 1]);
        match (own, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                if best.is_none_or(|(a, b)| i - s > b - a) {
                    best = Some((s, i));
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        let e = dup.len() - 1;
        if best.is_none_or(|(a, b)| e - s > b - a) {
            best = Some((s, e));
        }
    }
    best
}

/// The part of a route's line between two of its stops: from the point nearest the first to the
/// point nearest the last after it. None when that leaves less than a stretch.
pub fn clip(points: &[[f64; 2]], from: (f64, f64), to: (f64, f64)) -> Option<(usize, usize)> {
    let near = |p: &[f64; 2], (y, x): (f64, f64)| metres(p[1], p[0], y, x);
    let i0 = (0..points.len()).min_by(|&a, &b| near(&points[a], from).total_cmp(&near(&points[b], from)))?;
    let i1 = (i0..points.len()).min_by(|&a, &b| near(&points[a], to).total_cmp(&near(&points[b], to)))?;
    (i1 > i0).then_some((i0, i1))
}

fn seconds(t: &str) -> Option<i32> {
    let mut i = t.trim().split(':').map(|v| v.parse::<i32>().ok());
    Some(i.next()?? * 3600 + i.next()?? * 60 + i.next()??)
}

/// Reads one table of a feed, the named columns of each row ("" where the feed has no such column).
/// false when the feed has no such table.
fn each(z: &mut zip::ZipArchive<File>, name: &str, cols: &[&str], mut f: impl FnMut(&[&str]) -> Res<()>) -> Res<bool> {
    let file = match z.by_name(&format!("{name}.txt")) {
        Ok(f) => f,
        Err(zip::result::ZipError::FileNotFound) => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let mut csv = csv::ReaderBuilder::new().flexible(true).buffer_capacity(1 << 20).from_reader(file);
    let head: Vec<String> = csv.headers()?.iter().map(|h| h.trim_start_matches('\u{feff}').trim().to_string()).collect();
    let idx: Vec<Option<usize>> = cols.iter().map(|c| head.iter().position(|h| h == c)).collect();
    let mut row = csv::StringRecord::new();
    while csv.read_record(&mut row)? {
        let a: Vec<&str> = idx.iter().map(|i| i.and_then(|i| row.get(i)).unwrap_or("").trim()).collect();
        f(&a)?;
    }
    Ok(true)
}

struct Stop {
    id: String,
    name: String,
    y: f64,
    x: f64,
}
struct Call {
    stop: u32,
    arr: String,
    dep: String,
    board: bool,
    alight: bool,
}
struct Trip {
    id: String,
    route: String,
    service: String,
    head: String,
    shape: String,
    dir: String,
    calls: Vec<Call>,
}
struct Feed {
    src: &'static str,
    /// Who runs each line (route id → agency name).
    runs: HashMap<String, String>,
    stops: Vec<Stop>,
    trips: Vec<Trip>,
}

pub struct Built {
    pub sources: Vec<(&'static str, usize)>,
    /// Who runs each line, for label().
    pub operators: Vec<(String, String)>,
    pub trips: usize,
    pub calls: usize,
    pub twice: usize,
}

fn minute(c: &Call) -> Option<i32> {
    seconds(if c.dep.is_empty() { &c.arr } else { &c.dep }).map(|s| (s / 60) % 1440)
}

/// One source's trips in the strip.
fn read_feed(src: &'static str, path: &Path, strip: &Strip, near: &Strip) -> Res<Feed> {
    let mut z = zip::ZipArchive::new(File::open(path)?)?;
    let mut stops = Vec::new();
    let mut stop_ix = HashMap::<String, u32>::new();
    let mut inside = Vec::<bool>::new();
    each(&mut z, "stops", &["stop_id", "stop_name", "stop_lat", "stop_lon", "location_type"], |a| {
        let (Ok(y), Ok(x)) = (a[2].parse::<f64>(), a[3].parse::<f64>()) else { return Ok(()) };
        stop_ix.insert(a[0].to_string(), stops.len() as u32);
        inside.push(matches!(a[4], "" | "0") && strip.has(y, x));
        stops.push(Stop { id: a[0].to_string(), name: tidy(a[1]), y, x });
        Ok(())
    })?;
    // Who runs each line; the lines of long-distance coaches and trains are left out.
    let mut agencies = HashMap::<String, String>::new();
    each(&mut z, "agency", &["agency_id", "agency_name"], |a| {
        agencies.insert(a[0].to_string(), a[1].to_string());
        Ok(())
    })?;
    let mut far_lines = HashSet::<String>::new();
    let mut runs = HashMap::<String, String>::new();
    each(&mut z, "routes", &["route_id", "agency_id"], |a| {
        if let Some(name) = line_operator(a[1], &agencies) {
            if long_distance(&name) {
                far_lines.insert(a[0].to_string());
            } else {
                runs.insert(a[0].to_string(), shown_name(&name));
            }
        }
        Ok(())
    })?;
    let mut trips = Vec::new();
    let mut trip_ix = HashMap::<String, u32>::new();
    each(&mut z, "trips", &["trip_id", "route_id", "service_id", "trip_headsign", "shape_id", "direction_id"], |a| {
        if far_lines.contains(a[1]) {
            return Ok(());
        }
        trip_ix.insert(a[0].to_string(), trips.len() as u32);
        trips.push(Trip {
            id: a[0].into(),
            route: a[1].into(),
            service: a[2].into(),
            head: a[3].into(),
            shape: a[4].into(),
            dir: a[5].into(),
            calls: vec![],
        });
        Ok(())
    })?;
    // Every trip's last stop (where it really goes, when it gives no headsign) and its calls in the strip.
    let mut last = vec![(-1i64, u32::MAX); trips.len()];
    let mut seqs = HashMap::<u32, Vec<(i64, Call)>>::new();
    each(
        &mut z,
        "stop_times",
        &["trip_id", "stop_sequence", "stop_id", "arrival_time", "departure_time", "pickup_type", "drop_off_type"],
        |a| {
            let (Some(&t), Some(&s), Ok(seq)) = (trip_ix.get(a[0]), stop_ix.get(a[2]), a[1].parse::<i64>()) else { return Ok(()) };
            if seq > last[t as usize].0 {
                last[t as usize] = (seq, s);
            }
            if inside[s as usize] && !(a[3].is_empty() && a[4].is_empty()) {
                let call = Call { stop: s, arr: a[3].into(), dep: a[4].into(), board: matches!(a[5], "" | "0"), alight: matches!(a[6], "" | "0") };
                seqs.entry(t).or_default().push((seq, call));
            }
            Ok(())
        },
    )?;
    let mut kept = Vec::new();
    let mut seqs: Vec<_> = seqs.into_iter().collect();
    seqs.sort_unstable_by_key(|v| v.0);
    for (t, mut calls) in seqs {
        calls.sort_unstable_by_key(|c| c.0);
        // Two stops of one place in a row (a trip that waits): one call.
        let mut cs: Vec<Call> = Vec::with_capacity(calls.len());
        for (_, c) in calls {
            match cs.last_mut() {
                Some(p) if p.stop == c.stop => {
                    p.dep = c.dep;
                    p.board = c.board;
                }
                _ => cs.push(c),
            }
        }
        if cs.len() < 2 {
            continue;
        }
        let mut trip = std::mem::replace(
            &mut trips[t as usize],
            Trip { id: String::new(), route: String::new(), service: String::new(), head: String::new(), shape: String::new(), dir: String::new(), calls: vec![] },
        );
        if trip.head.is_empty() {
            if let Some(s) = stops.get(last[t as usize].1 as usize) {
                trip.head = s.name.clone();
            }
        }
        trip.calls = cs;
        kept.push(trip);
    }
    // Only the lines that come near the border: Lille's or Luxembourg's own city lines don't.
    let lines: HashSet<String> = kept
        .iter()
        .filter(|t| comes_near(near, &t.calls.iter().map(|c| (stops[c.stop as usize].y, stops[c.stop as usize].x)).collect::<Vec<_>>()))
        .map(|t| t.route.clone())
        .collect();
    kept.retain(|t| lines.contains(&t.route));
    Ok(Feed { src, runs, stops, trips: kept })
}

/// Leaves out the stretches a Belgian operator already lists: returns how many trips lost a stretch.
fn drop_twice(feeds: &mut [Feed], input: &Path) -> Res<usize> {
    // The foreign stops trips call at, on a grid of about 500 m.
    let mut grid = HashMap::<(i32, i32), Vec<(usize, u32)>>::new();
    let g = |y: f64, x: f64| ((y / 0.005).floor() as i32, (x / 0.005).floor() as i32);
    let mut used = BTreeSet::new();
    for (f, feed) in feeds.iter().enumerate() {
        for t in &feed.trips {
            for c in &t.calls {
                used.insert((f, c.stop));
            }
        }
    }
    for &(f, s) in &used {
        let st = &feeds[f].stops[s as usize];
        grid.entry(g(st.y, st.x)).or_default().push((f, s));
    }
    // (foreign stop, minute of the day) at which a Belgian operator calls there.
    let mut belgian = HashSet::<((usize, u32), i32)>::new();
    for op in BELGIAN {
        let path = input.join(format!("{op}.zip"));
        if !path.exists() {
            continue;
        }
        let mut z = zip::ZipArchive::new(File::open(&path)?)?;
        let mut near = HashMap::<String, Vec<(usize, u32)>>::new();
        each(&mut z, "stops", &["stop_id", "stop_lat", "stop_lon"], |a| {
            let (Ok(y), Ok(x)) = (a[1].parse::<f64>(), a[2].parse::<f64>()) else { return Ok(()) };
            let (cy, cx) = g(y, x);
            let mut hits = vec![];
            for dy in -1..=1 {
                for dx in -1..=1 {
                    for &(f, s) in grid.get(&(cy + dy, cx + dx)).into_iter().flatten() {
                        let st = &feeds[f].stops[s as usize];
                        if metres(y, x, st.y, st.x) <= SAME_STOP_M {
                            hits.push((f, s));
                        }
                    }
                }
            }
            if !hits.is_empty() {
                near.insert(a[0].to_string(), hits);
            }
            Ok(())
        })?;
        if near.is_empty() {
            continue;
        }
        each(&mut z, "stop_times", &["stop_id", "arrival_time", "departure_time"], |a| {
            if let Some(hits) = near.get(a[0]) {
                for t in [a[1], a[2]] {
                    if let Some(s) = seconds(t) {
                        for &h in hits {
                            belgian.insert((h, (s / 60) % 1440));
                        }
                    }
                }
            }
            Ok(())
        })?;
    }
    let mut twice = 0;
    for (f, feed) in feeds.iter_mut().enumerate() {
        feed.trips.retain_mut(|t| {
            let dup: Vec<bool> = t
                .calls
                .iter()
                .map(|c| minute(c).is_some_and(|m| (-1..=1).any(|d| belgian.contains(&((f, c.stop), (m + d).rem_euclid(1440))))))
                .collect();
            if !dup.iter().any(|&d| d) {
                return true;
            }
            match longest_own(&dup) {
                Some((a, b)) if (a, b) == (0, t.calls.len() - 1) => true,
                Some((a, b)) => {
                    twice += 1;
                    t.calls.truncate(b + 1);
                    t.calls.drain(..a);
                    true
                }
                None => {
                    twice += 1;
                    false
                }
            }
        });
    }
    Ok(twice)
}

fn table(name: &str, head: &[&str], rows: impl IntoIterator<Item = Vec<String>>) -> Res<(String, Vec<u8>)> {
    let mut w = csv::Writer::from_writer(vec![]);
    w.write_record(head)?;
    for r in rows {
        w.write_record(&r)?;
    }
    Ok((format!("{name}.txt"), w.into_inner()?))
}

/// Builds `out`, one GTFS feed of every source found in `input`, cut to the strip along the border.
pub fn build(input: &Path, out: &Path) -> Res<Built> {
    // Belgium, as the stops of its operators there (not those abroad: NMBS's stations, TEC in Luxembourg).
    let mut points = vec![];
    for op in BELGIAN {
        let path = input.join(format!("{op}.zip"));
        let mut z = zip::ZipArchive::new(File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?)?;
        each(&mut z, "stops", &["stop_id", "stop_lat", "stop_lon"], |a| {
            if let (Ok(y), Ok(x)) = (a[1].parse(), a[2].parse()) {
                if in_belgium(y, x) {
                    points.push((y, x));
                }
            }
            Ok(())
        })?;
    }
    let strip = Strip::new(&points, STRIP_M);
    let near = Strip::new(&points, NEAR_M);
    let mut feeds = vec![];
    for s in SOURCES {
        let path = input.join(format!("border-{}.zip", s.id));
        if !path.exists() {
            eprintln!("  border: {} missing, left out", s.id);
            continue;
        }
        let feed = read_feed(s.id, &path, &strip, &near).map_err(|e| format!("{}: {e}", s.id))?;
        eprintln!("  border: {} {} trips in the strip", s.id, feed.trips.len());
        feeds.push(feed);
    }
    let twice = drop_twice(&mut feeds, input)?;

    let (mut stops, mut routes, mut trips, mut times, mut cal, mut dates, mut shapes) = (vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    let mut sources = vec![];
    let mut operators = vec![];
    let (mut n_trips, mut n_calls) = (0, 0);
    for feed in &feeds {
        let p = |id: &str| format!("{}:{id}", feed.src);
        let path = input.join(format!("border-{}.zip", feed.src));
        let mut z = zip::ZipArchive::new(File::open(&path)?)?;
        let want_routes: HashSet<&str> = feed.trips.iter().map(|t| t.route.as_str()).collect();
        let want_services: HashSet<&str> = feed.trips.iter().map(|t| t.service.as_str()).collect();
        let want_shapes: HashSet<&str> = feed.trips.iter().map(|t| t.shape.as_str()).filter(|s| !s.is_empty()).collect();
        let mut modes = HashMap::<String, i32>::new();
        each(&mut z, "routes", &["route_id", "route_short_name", "route_long_name", "route_type", "route_color"], |a| {
            if !want_routes.contains(a[0]) {
                return Ok(());
            }
            let Some(mode) = a[3].parse().ok().and_then(basic) else { return Ok(()) };
            modes.insert(a[0].to_string(), mode);
            let short = if a[1].is_empty() { a[2] } else { a[1] };
            routes.push(vec![p(a[0]), "border".into(), short.into(), a[2].into(), mode.to_string(), a[4].into()]);
            if let Some(name) = feed.runs.get(a[0]) {
                operators.push((p(a[0]), name.clone()));
            }
            Ok(())
        })?;
        each(
            &mut z,
            "calendar",
            &["service_id", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday", "start_date", "end_date"],
            |a| {
                if want_services.contains(a[0]) {
                    let mut r = vec![p(a[0])];
                    r.extend(a[1..].iter().map(|v| v.to_string()));
                    cal.push(r);
                }
                Ok(())
            },
        )?;
        each(&mut z, "calendar_dates", &["service_id", "date", "exception_type"], |a| {
            if want_services.contains(a[0]) {
                dates.push(vec![p(a[0]), a[1].into(), a[2].into()]);
            }
            Ok(())
        })?;
        let mut points = HashMap::<String, Vec<(i64, [f64; 2])>>::new();
        if !want_shapes.is_empty() {
            each(&mut z, "shapes", &["shape_id", "shape_pt_sequence", "shape_pt_lon", "shape_pt_lat"], |a| {
                if want_shapes.contains(a[0]) {
                    if let (Ok(q), Ok(x), Ok(y)) = (a[1].parse(), a[2].parse(), a[3].parse()) {
                        points.entry(a[0].to_string()).or_default().push((q, [x, y]));
                    }
                }
                Ok(())
            })?;
        }
        let points: HashMap<String, Vec<[f64; 2]>> = points
            .into_iter()
            .map(|(k, mut v)| {
                v.sort_unstable_by_key(|p| p.0);
                (k, v.into_iter().map(|p| p.1).collect())
            })
            .collect();
        let mut cut = HashSet::<String>::new();
        let mut used = BTreeSet::new();
        let mut count = 0;
        for t in &feed.trips {
            if !modes.contains_key(&t.route) {
                continue;
            }
            let (a, b) = (&feed.stops[t.calls[0].stop as usize], &feed.stops[t.calls.last().unwrap().stop as usize]);
            let mut shape = String::new();
            if let Some((i0, i1)) = points.get(&t.shape).and_then(|pts| clip(pts, (a.y, a.x), (b.y, b.x))) {
                shape = format!("{}:{}:{i0}-{i1}", feed.src, t.shape);
                if cut.insert(shape.clone()) {
                    for (k, pt) in points[&t.shape][i0..=i1].iter().enumerate() {
                        shapes.push(vec![shape.clone(), format!("{:.6}", pt[1]), format!("{:.6}", pt[0]), k.to_string()]);
                    }
                }
            }
            trips.push(vec![p(&t.id), p(&t.route), p(&t.service), t.head.clone(), shape, t.dir.clone()]);
            let n = t.calls.len();
            for (k, c) in t.calls.iter().enumerate() {
                used.insert(c.stop);
                // The first call boards and the last alights, whatever the full trip did there.
                times.push(vec![
                    p(&t.id),
                    k.to_string(),
                    p(&feed.stops[c.stop as usize].id),
                    if c.arr.is_empty() { c.dep.clone() } else { c.arr.clone() },
                    if c.dep.is_empty() { c.arr.clone() } else { c.dep.clone() },
                    if c.board || k == 0 { "0" } else { "1" }.into(),
                    if c.alight || k == n - 1 { "0" } else { "1" }.into(),
                ]);
            }
            count += 1;
            n_calls += n;
        }
        for s in used {
            let s = &feed.stops[s as usize];
            stops.push(vec![p(&s.id), s.name.clone(), format!("{:.6}", s.y), format!("{:.6}", s.x)]);
        }
        n_trips += count;
        sources.push((feed.src, count));
    }
    let files = [
        table("agency", &["agency_id", "agency_name", "agency_url", "agency_timezone"], [vec![
            "border".into(),
            "Over de grens".into(),
            "https://github.com/woutvdbog/pendelaar-timetables".into(),
            "Europe/Brussels".into(),
        ]])?,
        table("stops", &["stop_id", "stop_name", "stop_lat", "stop_lon"], stops)?,
        table("routes", &["route_id", "agency_id", "route_short_name", "route_long_name", "route_type", "route_color"], routes)?,
        table("trips", &["trip_id", "route_id", "service_id", "trip_headsign", "shape_id", "direction_id"], trips)?,
        table(
            "stop_times",
            &["trip_id", "stop_sequence", "stop_id", "arrival_time", "departure_time", "pickup_type", "drop_off_type"],
            times,
        )?,
        table(
            "calendar",
            &["service_id", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday", "start_date", "end_date"],
            cal,
        )?,
        table("calendar_dates", &["service_id", "date", "exception_type"], dates)?,
        table("shapes", &["shape_id", "shape_pt_lat", "shape_pt_lon", "shape_pt_sequence"], shapes)?,
    ];
    let mut w = zip::ZipWriter::new(File::create(out)?);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored).large_file(true);
    for (name, bytes) in files {
        w.start_file(name, opts)?;
        w.write_all(&bytes)?;
    }
    w.finish()?;
    Ok(Built { sources, operators, trips: n_trips, calls: n_calls, twice })
}

/// What the published file was built from: each source's SHA-256 ("-" when it was missing), in one
/// hash, as tools/publish.py computes it to tell whether anything changed.
pub fn sources_sha(input: &Path, sha: impl Fn(&Path) -> Res<String>) -> Res<String> {
    use sha2::{Digest, Sha256};
    let mut all = String::new();
    for s in SOURCES {
        let path = input.join(format!("border-{}.zip", s.id));
        let h = if path.exists() { sha(&path)? } else { "-".into() };
        all.push_str(&format!("{}:{h}\n", s.id));
    }
    Ok(format!("{:x}", Sha256::digest(all.as_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strip_reaches_aachen_and_lille_but_not_cologne_or_paris() {
        // Belgian stops near the borders: Eupen, Menen, Sterpenich.
        let s = Strip::new(&[(50.6286, 6.0372), (50.7969, 3.1210), (49.6544, 5.8906)], STRIP_M);
        assert!(s.has(50.7676, 6.0911), "Aachen Hbf");
        assert!(s.has(50.6367, 3.0700), "Lille Flandres");
        assert!(s.has(49.6000, 6.1337), "Luxembourg Gare");
        assert!(!s.has(50.9430, 6.9589), "Köln Hbf");
        assert!(!s.has(48.8809, 2.3553), "Paris Nord");
    }

    #[test]
    fn stop_names_lose_their_internal_codes() {
        assert_eq!(tidy("Aachen Bushof H11"), "Aachen Bushof");
        assert_eq!(tidy("Vaals Grenze lw (Püngelerstr.)"), "Vaals Grenze (Püngelerstr.)");
        assert_eq!(tidy("Breinig Entengasse sw"), "Breinig Entengasse");
        assert_eq!(tidy("Vaals, Busstation"), "Vaals, Busstation");
        assert_eq!(tidy("Hotel H2O"), "Hotel H2O");
        // The direction some German stops add to their name.
        assert_eq!(tidy("Kullen -> Uniklinik"), "Kullen");
        assert_eq!(tidy("Pannesheide -> Li.34,54"), "Pannesheide");
        assert_eq!(tidy("Aachen Kaiserplatz ->WIBR (Li.47)"), "Aachen Kaiserplatz");
        assert_eq!(tidy("Abzweigung Rohren/Alzen (-> Rothe Kreuz)"), "Abzweigung Rohren/Alzen");
    }

    #[test]
    fn long_distance_coaches_and_trains_are_left_out() {
        // Their own tickets, their own booking; the ICE through Belgium comes with NMBS's file already.
        for a in ["Flixbus", "FlixBus DACH GmbH", "DB Fernverkehr AG", "DB Fernverkehr (Codesharing)", "BlaBlaCar Bus"] {
            assert!(long_distance(a), "{a}");
        }
        for a in ["ASEAG", "DB Regio NRW", "RGTR", "Ilévia", "Fluo Grand Est 08"] {
            assert!(!long_distance(a), "{a}");
        }
    }

    #[test]
    fn a_line_is_run_by_its_agency_or_the_feeds_only_one() {
        let two: HashMap<String, String> = [("a".into(), "ASEAG".into()), ("b".into(), "DB Regio NRW".into())].into();
        assert_eq!(line_operator("b", &two).as_deref(), Some("DB Regio NRW"));
        assert_eq!(line_operator("", &two), None);
        let one: HashMap<String, String> = [("x".into(), "Ilévia".into())].into();
        assert_eq!(line_operator("", &one).as_deref(), Some("Ilévia"));
    }

    #[test]
    fn operators_go_by_the_name_on_their_buses() {
        for (raw, shown) in [
            ("Aachener Straßenbahn", "ASEAG"),
            ("Régime Général des Transports Routiers", "RGTR"),
            ("Société Nationale des Chemins de Fer Luxembourgeois", "CFL"),
            ("Chemins de Fer Luxembourgeois", "CFL"),
            ("ILEVIA", "Ilévia"),
            ("stibus", "Stibus"),
            ("8003A5 DB Regio AG NRW", "DB Regio NRW"),
            ("DB Regio AG NRW", "DB Regio NRW"),
            ("AVV Handeingabe", "AVV"),
            ("Fluo Grand Est 08", "Fluo Grand Est 08"),
            ("TICE", "TICE"),
        ] {
            assert_eq!(shown_name(raw), shown, "{raw}");
        }
    }

    #[test]
    fn the_file_says_who_runs_each_line() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE routes(id TEXT PRIMARY KEY,num TEXT,name TEXT,mode INT,color TEXT); INSERT INTO routes VALUES('de-nv:1','3B','',3,'');").unwrap();
        label(&db, &[("de-nv:1".into(), "ASEAG".into()), ("de-nv:gone".into(), "X".into())]).unwrap();
        let rows: Vec<(String, String)> =
            db.prepare("SELECT route,name FROM operators").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(rows, vec![("de-nv:1".to_string(), "ASEAG".to_string())]);
    }

    #[test]
    fn belgium_is_belgium() {
        for (name, y, x) in [("Brussel-Zuid", 50.8357, 4.3365), ("Moeskroen", 50.7440, 3.2140), ("Arlon", 49.6833, 5.8167), ("Eupen", 50.6286, 6.0372), ("Knokke", 51.3390, 3.2860)] {
            assert!(in_belgium(y, x), "{name}");
        }
        for (name, y, x) in [("Lille", 50.6367, 3.0700), ("Luxembourg", 49.6000, 6.1337), ("Aachen", 50.7676, 6.0911), ("Maastricht", 50.8497, 5.7058), ("Roosendaal", 51.5402, 4.4580)] {
            assert!(!in_belgium(y, x), "{name}");
        }
    }

    #[test]
    fn a_line_counts_when_it_comes_near_the_border() {
        // Menen, at the border; a line through Halluin (just across) and one only inside Lille's south.
        let near = Strip::new(&[(50.7969, 3.1210)], NEAR_M);
        let halluin = [(50.6250, 3.0600), (50.7840, 3.1260)];
        let lille_south = [(50.6250, 3.0600), (50.6050, 3.0500)];
        assert!(comes_near(&near, &halluin));
        assert!(!comes_near(&near, &lille_south));
    }

    #[test]
    fn coaches_are_buses_and_unknown_kinds_are_left_out() {
        assert_eq!(basic(3), Some(3));
        assert_eq!(basic(204), Some(3));
        assert_eq!(basic(713), Some(3));
        assert_eq!(basic(106), Some(2));
        assert_eq!(basic(900), Some(0));
        assert_eq!(basic(401), Some(1));
        assert_eq!(basic(1500), None);
    }

    #[test]
    fn a_trip_listed_by_a_belgian_operator_keeps_only_its_own_stretch() {
        // All its own.
        assert_eq!(longest_own(&[false, false, false]), Some((0, 2)));
        // The last two stops are also TEC's at the same minutes: only the hop before them stays.
        assert_eq!(longest_own(&[false, false, true, true]), Some((0, 2)));
        // One call that matches by chance takes nothing away.
        assert_eq!(longest_own(&[false, true, false]), Some((0, 2)));
        // Listed twice from end to end.
        assert_eq!(longest_own(&[true, true, true]), None);
        // The longer of two own stretches.
        assert_eq!(longest_own(&[false, true, true, false, false, false]), Some((2, 5)));
    }

    #[test]
    fn a_line_is_cut_to_the_kept_stops() {
        let line = [[6.00, 50.00], [6.01, 50.00], [6.02, 50.00], [6.03, 50.00], [6.04, 50.00]];
        assert_eq!(clip(&line, (50.0, 6.0101), (50.0, 6.0299)), Some((1, 3)));
        // The other way round: nothing after the first stop's point.
        assert_eq!(clip(&line, (50.0, 6.04), (50.0, 6.00)), None);
    }
}
