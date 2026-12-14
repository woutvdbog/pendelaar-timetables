use rusqlite::{params, Connection};
use std::{collections::HashMap, fs::File, io::Read, path::Path};
use zip::ZipArchive;
type Res<T> = Result<T, Box<dyn std::error::Error>>;
type Archive = ZipArchive<File>;
fn read(
    z: &mut Archive,
    name: &str,
    fields: &str,
    mut f: impl FnMut(&[&str]) -> Res<()>,
) -> Res<()> {
    let file = z.by_name(&format!("{name}.txt"))?;
    let mut csv = csv::ReaderBuilder::new()
        .buffer_capacity(131072)
        .from_reader(file.take(3_000_000_001));
    let headers = csv.headers()?;
    let idx: Vec<_> = fields
        .split_whitespace()
        .map(|n| {
            headers
                .iter()
                .position(|v| v.trim() == n)
                .unwrap_or(usize::MAX)
        })
        .collect();
    let mut row = csv::StringRecord::new();
    while csv.read_record(&mut row)? {
        let mut a = [""; 12];
        for (i, &j) in idx.iter().enumerate() {
            if j != usize::MAX {
                a[i] = row.get(j).unwrap_or("").trim()
            }
        }
        f(&a)?;
    }
    Ok(())
}
pub fn seconds(t: &str) -> Res<i32> {
    let mut i = t.split(':').map(str::parse::<i32>);
    let h = i.next().ok_or("hour")??;
    let m = i.next().ok_or("minute")??;
    let s = i.next().ok_or("second")??;
    if !(0..72).contains(&h) || !(0..60).contains(&m) || !(0..60).contains(&s) {
        return Err("tijd".into());
    }
    Ok(h * 3600 + m * 60 + s)
}
#[derive(Default, Hash, Eq, PartialEq)]
struct Call {
    seq: i32,
    stop: i32,
    dep: i32,
    arr: i32,
    board: bool,
    alight: bool,
}
#[derive(Hash, Eq, PartialEq)]
struct Pattern {
    route: String,
    head: String,
    shape: String,
    direction: String,
    calls: Vec<Call>,
}
pub fn import(path: &Path, target: &Path, etag: &str, report: impl Fn(&str)) -> Res<()> {
    let mut z = Archive::new(File::open(path)?)?;
    if z.len() > 100
        || z.decompressed_size().unwrap_or(u128::MAX) > 4_000_000_000
        || z.file_names().count() == 0
    {
        return Err("ZIP-limiet".into());
    }
    let mut c = Connection::open(target)?;
    c.execute_batch("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; PRAGMA cache_size=-64000;")?;
    let db = c.transaction()?;
    db.execute_batch(include_str!("schema.sql"))?;
    macro_rules! rows {
        ($name:literal,$fields:literal,$sql:literal,|$a:ident|$args:expr) => {{
            let mut stmt = db.prepare($sql)?;
            read(&mut z, $name, $fields, |$a| {
                stmt.execute($args)?;
                Ok(())
            })?;
        }};
    }
    report("Haltes");
    let mut stops = HashMap::new();
    let mut st = db.prepare("INSERT INTO stops VALUES(?,?,?,?,?,?)")?;
    read(
        &mut z,
        "stops",
        "stop_id stop_name stop_lon stop_lat platform_code",
        |a| {
            let id = stops.len() as i32 + 1;
            stops.insert(a[0].to_owned(), id);
            st.execute(params![
                id,
                a[0],
                a[1],
                a[2].parse::<f64>()?,
                a[3].parse::<f64>()?,
                a[4]
            ])?;
            Ok(())
        },
    )?;
    drop(st);
    db.execute_batch("INSERT INTO geo SELECT id,x,x,y,y FROM stops")?;
    rows!(
        "routes",
        "route_id route_short_name route_long_name route_type route_color",
        "INSERT INTO routes VALUES(?,?,?,?,?)",
        |a| params![a[0], a[1], a[2], a[3], a[4]]
    );
    rows!(
        "calendar",
        "service_id start_date end_date monday tuesday wednesday thursday friday saturday sunday",
        "INSERT INTO calendar VALUES(?,?,?,?)",
        |a| params![a[0], a[1], a[2], a[3..10].join("")]
    );
    rows!(
        "calendar_dates",
        "service_id date exception_type",
        "INSERT OR REPLACE INTO exceptions VALUES(?,?,?)",
        |a| params![a[0], a[1], a[2]]
    );
    if z.file_names().any(|n| n == "shapes.txt") {
        report("Trajecten");
        let mut shapes = HashMap::<String, Vec<(i32, [f64; 2])>>::new();
        read(
            &mut z,
            "shapes",
            "shape_id shape_pt_sequence shape_pt_lon shape_pt_lat",
            |a| {
                if !shapes.contains_key(a[0]) {
                    shapes.insert(a[0].into(), Vec::new());
                }
                shapes
                    .get_mut(a[0])
                    .unwrap()
                    .push((a[1].parse()?, [a[2].parse()?, a[3].parse()?]));
                Ok(())
            },
        )?;
        let mut stmt = db.prepare("INSERT INTO shapes VALUES(?,?)")?;
        for (id, mut pts) in shapes {
            pts.sort_unstable_by_key(|v| v.0);
            stmt.execute(params![
                id,
                serde_json::to_string(&pts.iter().map(|p| p.1).collect::<Vec<_>>())?
            ])?;
        }
    }
    report("Dienstregeling");
    let mut trips = HashMap::new();
    read(
        &mut z,
        "trips",
        "trip_id service_id route_id trip_headsign shape_id direction_id",
        |a| {
            trips.insert(
                a[0].to_string(),
                (
                    a[1].to_owned(),
                    Pattern {
                        route: a[2].into(),
                        head: a[3].into(),
                        shape: a[4].into(),
                        direction: a[5].into(),
                        calls: vec![],
                    },
                ),
            );
            Ok(())
        },
    )?;
    let mut count = 0;
    read(
        &mut z,
        "stop_times",
        "trip_id stop_sequence stop_id departure_time arrival_time pickup_type drop_off_type",
        |a| {
            count += 1;
            if count % 500000 == 0 {
                report(&format!("{} haltemomenten", count))
            }
            let dep = seconds(if a[3].is_empty() { a[4] } else { a[3] })?;
            trips.get_mut(a[0]).ok_or("trip_id")?.1.calls.push(Call {
                seq: a[1].parse()?,
                stop: *stops.get(a[2]).ok_or("stop_id")?,
                dep,
                arr: if a[4].is_empty() { dep } else { seconds(a[4])? },
                board: matches!(a[5], "" | "0"),
                alight: matches!(a[6], "" | "0"),
            });
            Ok(())
        },
    )?;
    report("Lijnvarianten");
    {
        let mut patterns = HashMap::new();
        let mut ps = db.prepare("INSERT INTO patterns VALUES(?,?,?,?,?)")?;
        let mut cs = db.prepare("INSERT INTO calls VALUES(?,?,?,?,?,?,?)")?;
        let mut ts = db.prepare("INSERT INTO trips VALUES(?,?,?,?)")?;
        for (code, (service, mut p)) in trips {
            if p.calls.len() < 2 {
                continue;
            }
            p.calls.sort_unstable_by_key(|v| v.seq);
            let start = p.calls[0].dep;
            for a in &mut p.calls {
                a.dep -= start;
                a.arr -= start;
            }
            p.calls.last_mut().unwrap().board = false;
            let mut id = patterns.len() + 1;
            if let Some(old) = patterns.get(&p) {
                id = *old
            } else {
                ps.execute(params![id, p.route, p.head, p.shape, p.direction])?;
                for a in &p.calls {
                    cs.execute(params![id, a.seq, a.stop, a.dep, a.arr, a.board, a.alight])?;
                }
                patterns.insert(p, id);
            }
            ts.execute(params![id, service, start, code])?;
        }
        if patterns.is_empty() {
            return Err("Geen ritten".into());
        }
    }
    report("Indexen");
    db.execute_batch("CREATE INDEX nearby ON calls(stop,board,pattern); CREATE INDEX timetable ON trips(pattern,start,service); CREATE INDEX names ON stops(name COLLATE NOCASE);")?;
    db.execute("INSERT INTO metadata SELECT unixepoch(),?,(SELECT count(*) FROM routes),(SELECT count(*) FROM stops)",[etag])?;
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM patterns p JOIN routes r ON r.id=p.route JOIN calls c ON c.pattern=p.id WHERE c.board=1)",[],|r|r.get::<_,bool>(0))?{return Err("Geen lijnen".into())}
    db.commit()?;
    Ok(())
}
