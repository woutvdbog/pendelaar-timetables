//! Builds compact per-operator SQLite databases for Pendelaar mobile.
//!
//! Reuses the desktop GTFS importer (`import.rs`) and OSM rail matcher (`tracks.rs`), then:
//! - keeps only trips whose service runs in a rolling window (default 14 days),
//! - simplifies GTFS shapes (Douglas–Peucker, 3 m) and stores them as encoded polylines,
//! - precomputes NMBS rail geometry so the phone never runs A*,
//! - adds the side to get out on at train stops, from `platform_sides.json` (see tools/),
//! - VACUUMs, gzips and writes `manifest.json` with sizes and SHA-256 hashes.
//!
//! Usage: pendelaar-pipeline --input .cache --out dist [--date 2026-12-13] [--days 14] [--ops delijn,tec]
//! Input: `<op>.zip` per operator (optional `<op>.etag`). Output: `<op>.sqlite.gz` + `manifest.json`.

// import.rs and tracks.rs are copies of the Pendelaar desktop app's GTFS importer and rail tracks.
#[allow(dead_code)]
mod import;
mod tracks;
mod exits;
mod geometry;
mod border;
mod intl;

use chrono::{Datelike, Duration, NaiveDate, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const OPERATORS: [(&str, &str); 5] = [
    ("border", "Over de grens"),
    ("delijn", "De Lijn"),
    ("nmbssncb", "NMBS/SNCB"),
    ("stibmivb", "MIVB/STIB"),
    ("tec", "TEC"),
];
const SOURCE: &str = "https://api-management-discovery-production.azure-api.net/api/gtfs/feed/{op}/static";

struct Args {
    input: PathBuf,
    out: PathBuf,
    date: NaiveDate,
    days: i64,
    ops: Vec<String>,
    reuse: bool,
}

fn args() -> Res<Args> {
    let mut a = Args {
        input: ".cache".into(),
        out: "dist".into(),
        date: Utc::now().with_timezone(&chrono_tz::Europe::Brussels).date_naive(),
        days: 14,
        ops: OPERATORS.iter().map(|o| o.0.to_string()).collect(),
        reuse: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().ok_or(format!("missing value for {k}"));
        match k.as_str() {
            "--input" => a.input = v()?.into(),
            "--out" => a.out = v()?.into(),
            "--date" => a.date = NaiveDate::parse_from_str(&v()?, "%Y-%m-%d")?,
            "--days" => a.days = v()?.parse()?,
            "--ops" => a.ops = v()?.split(',').map(str::to_string).collect(),
            "--reuse" => a.reuse = true,
            _ => return Err(format!("unknown argument {k}").into()),
        }
    }
    Ok(a)
}

fn ymd(d: NaiveDate) -> i64 {
    d.format("%Y%m%d").to_string().parse().unwrap()
}

struct Stats {
    op: String,
    routes: i64,
    stops: i64,
    patterns: i64,
    trips: i64,
    shapes: i64,
    rail_matched: i64,
    rail_gaps: i64,
    /// The last day in the window with any service: the window's real end when the timetable stops sooner.
    last: NaiveDate,
    /// The last day the operator's own timetable runs.
    feed_end: NaiveDate,
}

// Approximate language border, west to east: stations north of it are in Flanders.
const LANGUAGE_BORDER: [(f64, f64); 17] = [
    (2.50, 50.82), (2.90, 50.80), (3.10, 50.79), (3.30, 50.76), (3.45, 50.76), (3.60, 50.73), (3.80, 50.735),
    (4.00, 50.73), (4.15, 50.71), (4.30, 50.725), (4.45, 50.75), (4.60, 50.76), (4.80, 50.77), (5.05, 50.74),
    (5.30, 50.72), (5.68, 50.75), (6.40, 50.76),
];

fn in_flanders(x: f64, y: f64) -> bool {
    let w = LANGUAGE_BORDER.windows(2).find(|w| x >= w[0].0 && x <= w[1].0);
    match w {
        Some(w) => y > w[0].1 + (w[1].1 - w[0].1) * (x - w[0].0) / (w[1].0 - w[0].0),
        None => y > 50.75,
    }
}

fn in_brussels(x: f64, y: f64) -> bool {
    (4.25..=4.48).contains(&x) && (50.77..=50.92).contains(&y)
}

/// NMBS and STIB name stops in French and put Dutch in translations.txt. Use the local name:
/// Dutch in Flanders, French in Wallonia, both in Brussels ("Zuidstation / GARE DU MIDI": the app
/// shows the one in its language). Headsigns follow their stop, or their own translation.
/// `brussels_heads`: a network all in Brussels (STIB), whose headsigns get both names too.
fn localise_names(db: &Connection, zip: &Path, brussels_heads: bool) -> Res<usize> {
    let mut archive = zip::ZipArchive::new(fs::File::open(zip)?)?;
    let Ok(file) = archive.by_name("translations.txt") else { return Ok(0) };
    let mut nl = HashMap::<String, String>::new();
    // Headsigns that are not a stop's name ("STOCKEL" for the stop "STOCKEL", but also "ROI BAUDOUIN"),
    // translated on their own: in Brussels, both.
    let mut heads = HashMap::<String, String>::new();
    let mut rd = csv::Reader::from_reader(file);
    let h = rd.headers()?.clone();
    let col = |n: &str| h.iter().position(|c| c == n);
    let (Some(t), Some(f), Some(v), Some(l), Some(tr)) = (col("table_name"), col("field_name"), col("field_value"), col("language"), col("translation")) else {
        return Ok(0);
    };
    for r in rd.records() {
        let r = r?;
        if &r[t] == "stops" && &r[f] == "stop_name" && &r[l] == "nl" && r[v] != r[tr] {
            nl.insert(r[v].to_string(), r[tr].to_string());
        }
        if &r[t] == "trips" && &r[f] == "trip_headsign" && &r[l] == "nl" && !r[v].eq_ignore_ascii_case(&r[tr]) {
            heads.insert(r[v].to_string(), r[tr].to_string());
        }
    }
    let mut renamed = HashMap::<String, String>::new();
    {
        let mut q = db.prepare("SELECT DISTINCT name,avg(x),avg(y) FROM stops GROUP BY name")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, f64>(2)?)))?;
        for row in rows {
            let (fr, x, y) = row?;
            let Some(du) = nl.get(&fr) else { continue };
            let local = if in_brussels(x, y) {
                format!("{du} / {fr}")
            } else if in_flanders(x, y) {
                du.clone()
            } else {
                continue;
            };
            renamed.insert(fr, local);
        }
    }
    let mut stop = db.prepare("UPDATE stops SET name=?2 WHERE name=?1")?;
    let mut head = db.prepare("UPDATE patterns SET head=?2 WHERE head=?1")?;
    for (fr, local) in &renamed {
        stop.execute(params![fr, local])?;
        head.execute(params![fr, local])?;
    }
    // Headsigns left in French: their own translation. On a Brussels network (STIB), both names, as its
    // stops have.
    if brussels_heads {
        for (fr, du) in &heads {
            if !renamed.contains_key(fr) {
                head.execute(params![fr, format!("{du} / {fr}")])?;
            }
        }
        return Ok(renamed.len());
    }
    // Trains: each station's (and headsign's) name in both languages, by the one it has here, for the app
    // to show in its language. Not for Brussels: its names hold both.
    // Its own table, in the trains' file only (not in schema.sql: the other files stay as they were, and
    // their small updates with them). Apps that don't know it ignore it.
    db.execute_batch("CREATE TABLE IF NOT EXISTS station_names(name TEXT PRIMARY KEY,nl TEXT NOT NULL,fr TEXT NOT NULL) WITHOUT ROWID")?;
    let mut name = db.prepare("INSERT OR IGNORE INTO station_names(name,nl,fr) VALUES(?1,?2,?3)")?;
    for (fr, du) in nl.iter().chain(heads.iter()) {
        let here = renamed.get(fr).unwrap_or(fr);
        if !here.contains(" / ") {
            name.execute(params![here, du, fr])?;
        }
    }
    Ok(renamed.len())
}

/// Train numbers by trip_id, from trips.txt's trip_short_name: NMBS's "2843" for IC 2843, which live data uses.
fn train_numbers(db: &Connection, zip: &Path) -> Res<usize> {
    db.execute_batch("CREATE TEMP TABLE tnum(code TEXT PRIMARY KEY,num INT) WITHOUT ROWID")?;
    let mut archive = zip::ZipArchive::new(fs::File::open(zip)?)?;
    let mut rd = csv::Reader::from_reader(archive.by_name("trips.txt")?);
    let h = rd.headers()?.clone();
    let (Some(id), Some(short)) = (h.iter().position(|c| c == "trip_id"), h.iter().position(|c| c == "trip_short_name")) else {
        return Ok(0);
    };
    let mut put = db.prepare("INSERT OR IGNORE INTO tnum VALUES(?1,?2)")?;
    let mut n = 0;
    for r in rd.records() {
        let r = r?;
        if let Ok(num) = r[short].trim().parse::<i64>() {
            n += put.execute(params![&r[id], num])?;
        }
    }
    Ok(n)
}

/// NMBS's minimum change times (transfers.txt, all of type 2) into `stations` and `changes`; see
/// schema.sql. Stop codes look like `gs:nmbssncb:8892007` (a station) or `gs:nmbssncb:8892007_10`
/// (its platform 10). Run after the stops and the `tnum` train numbers are in.
fn change_rules(db: &Connection, zip: &Path) -> Res<usize> {
    let station = |code: &str| -> Option<i64> { code.strip_prefix("gs:nmbssncb:")?.split('_').next()?.parse().ok() };
    let mut codes = HashMap::<String, i64>::new();
    {
        let mut q = db.prepare("SELECT s.id,s.code FROM src.stops s JOIN stops m ON m.id=s.id")?;
        let mut put = db.prepare("INSERT INTO stations VALUES(?1,?2)")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let (id, code): (i64, String) = (r.get(0)?, r.get(1)?);
            if let Some(st) = station(&code) {
                put.execute(params![id, st])?;
            }
            codes.insert(code, id);
        }
    }
    let mut archive = zip::ZipArchive::new(fs::File::open(zip)?)?;
    let Ok(file) = archive.by_name("transfers.txt") else { return Ok(0) };
    let mut rd = csv::Reader::from_reader(file);
    let h = rd.headers()?.clone();
    let col = |n: &str| h.iter().position(|c| c == n);
    let (Some(fs_), Some(ts), Some(ty), Some(mt)) = (col("from_stop_id"), col("to_stop_id"), col("transfer_type"), col("min_transfer_time")) else {
        return Ok(0);
    };
    let (ft, tt) = (col("from_trip_id"), col("to_trip_id"));
    let mut num = db.prepare("SELECT num FROM tnum WHERE code=?1")?;
    let mut num_of = |trip: &str| -> Option<i64> { num.query_row([trip], |r| r.get(0)).ok() };
    let mut put = db.prepare("INSERT INTO changes VALUES(?1,?2,?3,?4,?5,?6,?7)")?;
    let mut n = 0;
    for r in rd.records() {
        let r = r?;
        if &r[ty] != "2" {
            continue;
        }
        let (Some(a), Some(b), Ok(min)) = (station(&r[fs_]), station(&r[ts]), r[mt].trim().parse::<i64>()) else { continue };
        // A platform: only when the rule names one, and only if trains still stop there.
        let platform = |code: &str| -> Result<Option<i64>, ()> {
            if !code.contains('_') {
                return Ok(None);
            }
            codes.get(code).map(|&id| Some(id)).ok_or(())
        };
        let (Ok(fp), Ok(tp)) = (platform(&r[fs_]), platform(&r[ts])) else { continue };
        let trip = |c: Option<usize>| c.map(|i| r[i].trim().to_string()).filter(|s| !s.is_empty());
        let (fn_, tn) = (trip(ft), trip(tt));
        let fnum = match &fn_ {
            Some(t) => match num_of(t) {
                Some(x) => Some(x),
                None => continue,
            },
            None => None,
        };
        let tnum = match &tn {
            Some(t) => match num_of(t) {
                Some(x) => Some(x),
                None => continue,
            },
            None => None,
        };
        n += put.execute(params![a, b, fp, tp, fnum, tnum, min])?;
    }
    // The same rule once: per-trip rules repeat for every day a train runs.
    db.execute_batch(
        "CREATE TEMP TABLE ch AS SELECT DISTINCT * FROM changes; DELETE FROM changes; INSERT INTO changes SELECT * FROM ch; DROP TABLE ch;
         CREATE INDEX changes_at ON changes(from_station,to_station);",
    )?;
    Ok(n)
}

/// The other names a stop goes by, from translations.txt: "ZUIDSTATION" for STIB's "GARE DU MIDI",
/// "Gand-Saint-Pierre" for "Gent-Sint-Pieters". Search looks them up too. Run after localise_names.
fn keep_aliases(db: &Connection, zip: &Path) -> Res<usize> {
    let mut archive = zip::ZipArchive::new(fs::File::open(zip)?)?;
    let Ok(file) = archive.by_name("translations.txt") else { return Ok(0) };
    let mut rd = csv::Reader::from_reader(file);
    let h = rd.headers()?.clone();
    let col = |n: &str| h.iter().position(|c| c == n);
    let (Some(t), Some(f), Some(v), Some(tr)) = (col("table_name"), col("field_name"), col("field_value"), col("translation")) else {
        return Ok(0);
    };
    // Every spelling of one stop name, in one group.
    let mut groups: Vec<Vec<String>> = vec![];
    let mut group_of = HashMap::<String, usize>::new();
    for r in rd.records() {
        let r = r?;
        if &r[t] != "stops" || &r[f] != "stop_name" || r[v].is_empty() || r[tr].is_empty() {
            continue;
        }
        let g = *group_of.entry(r[v].to_string()).or_insert_with(|| {
            groups.push(vec![r[v].to_string()]);
            groups.len() - 1
        });
        if !groups[g].contains(&r[tr].to_string()) {
            groups[g].push(r[tr].to_string());
        }
        group_of.entry(r[tr].to_string()).or_insert(g);
    }
    let names: Vec<String> = db.prepare("SELECT DISTINCT name FROM stops")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut put = db.prepare("INSERT OR IGNORE INTO aliases(alias,name) VALUES(?1,?2)")?;
    let mut n = 0;
    for name in &names {
        let Some(&g) = group_of.get(name) else { continue };
        for alias in &groups[g] {
            if !alias.eq_ignore_ascii_case(name) {
                n += put.execute(params![alias, name])?;
            }
        }
    }
    Ok(n)
}

fn compact(full: &Path, target: &Path, op: &str, etag: &str, a: &Args, zip: &Path) -> Res<Stats> {
    if target.exists() {
        fs::remove_file(target)?;
    }
    let db = Connection::open(target)?;
    db.execute_batch("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; PRAGMA page_size=4096;")?;
    db.execute_batch(include_str!("../schema.sql"))?;
    db.execute("ATTACH ?1 AS src", [full.to_str().unwrap()])?;

    // The phone's query looks two days back for after-midnight trips and one day ahead.
    let window_start = a.date;
    let window_end = a.date + Duration::days(a.days - 1);
    // A day runs when any service runs on it: its calendar says so and no exception takes it away, or an exception adds it.
    let runs = |d: NaiveDate| -> Res<bool> {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM src.calendar c LEFT JOIN src.exceptions e ON e.service=c.service AND e.day=?1 \
             WHERE coalesce(e.kind=1,?1 BETWEEN start AND end AND substr(days,?2,1)='1')) OR EXISTS(SELECT 1 FROM src.exceptions WHERE day=?1 AND kind=1)",
            params![ymd(d), d.weekday().number_from_monday()],
            |r| r.get(0),
        )?)
    };
    let mut last = window_start - Duration::days(1);
    let mut d = window_start;
    while d <= window_end {
        if runs(d)? {
            last = d;
        }
        d += Duration::days(1);
    }
    let feed_end: i64 = db.query_row(
        "SELECT max(day) FROM (SELECT max(end) day FROM src.calendar UNION ALL SELECT max(day) FROM src.exceptions WHERE kind=1)",
        [],
        |r| r.get(0),
    )?;
    let feed_end = NaiveDate::parse_from_str(&feed_end.to_string(), "%Y%m%d")?;
    // Never promise days the operator's timetable doesn't have.
    let window_end = last.max(window_start);
    db.execute_batch("CREATE TEMP TABLE keep(service TEXT PRIMARY KEY) WITHOUT ROWID")?;
    {
        let mut d = window_start - Duration::days(2);
        while d <= window_end {
            db.execute(
                "INSERT OR IGNORE INTO keep SELECT c.service FROM src.calendar c LEFT JOIN src.exceptions e ON e.service=c.service AND e.day=?1 \
                 WHERE coalesce(e.kind=1,?1 BETWEEN start AND end AND substr(days,?2,1)='1') \
                 UNION SELECT service FROM src.exceptions WHERE day=?1 AND kind=1",
                params![ymd(d), d.weekday().number_from_monday()],
            )?;
            d += Duration::days(1);
        }
    }
    let lo = ymd(window_start - Duration::days(2));
    let hi = ymd(window_end + Duration::days(1));

    // Only trains have numbers worth keeping: live data finds a train by its number.
    if op == "nmbssncb" {
        let n = train_numbers(&db, zip)?;
        eprintln!("  {op}: {n} train numbers");
    } else {
        db.execute_batch("CREATE TEMP TABLE tnum(code TEXT PRIMARY KEY,num INT) WITHOUT ROWID")?;
    }
    let tx = db.unchecked_transaction()?;
    tx.execute_batch(
        "CREATE TEMP TABLE svc(old TEXT PRIMARY KEY,id INTEGER) WITHOUT ROWID;
         INSERT INTO svc SELECT service,row_number() OVER (ORDER BY service) FROM keep;
         INSERT INTO calendar SELECT s.id,c.start,c.end,c.days FROM src.calendar c JOIN svc s ON s.old=c.service;
         CREATE TEMP TABLE kp(id INTEGER PRIMARY KEY);
         INSERT OR IGNORE INTO kp SELECT t.pattern FROM src.trips t JOIN svc s ON s.old=t.service;
         INSERT INTO trips SELECT t.pattern,s.id,t.start,n.num FROM src.trips t JOIN svc s ON s.old=t.service LEFT JOIN tnum n ON n.code=t.code ORDER BY t.pattern,t.start;
         INSERT INTO calls SELECT c.* FROM src.calls c JOIN kp ON kp.id=c.pattern;
         INSERT INTO stops SELECT id,name,x,y,coalesce(platform,'') FROM src.stops WHERE id IN (SELECT DISTINCT stop FROM calls);
         INSERT INTO routes SELECT * FROM src.routes WHERE id IN (SELECT route FROM src.patterns WHERE id IN (SELECT id FROM kp));",
    )?;
    tx.execute(
        "INSERT INTO exceptions SELECT s.id,e.day,e.kind FROM src.exceptions e JOIN svc s ON s.old=e.service WHERE e.day BETWEEN ?1 AND ?2",
        params![lo, hi],
    )?;

    // Geometry: simplified GTFS shapes, or precomputed rail paths for trains without shapes.
    let mut shape_ids = HashMap::<String, i64>::new();
    let mut rail_ids = HashMap::<String, i64>::new();
    let (mut rail_matched, mut rail_gaps) = (0, 0);
    let mut shape_points = HashMap::<i64, Vec<[f64; 2]>>::new();
    let mut pattern_shape = Vec::<(i64, i64)>::new();
    {
        let mut pats = tx.prepare(
            "SELECT p.id,p.route,p.head,p.shape,p.direction,r.mode,s.points FROM src.patterns p JOIN kp ON kp.id=p.id \
             JOIN src.routes r ON r.id=p.route LEFT JOIN src.shapes s ON s.id=p.shape ORDER BY p.id",
        )?;
        let mut stops_of = tx.prepare(
            "SELECT group_concat(s.id),json_group_array(json_object('x',s.x,'y',s.y)) FROM (SELECT * FROM src.calls WHERE pattern=? ORDER BY seq) c JOIN src.stops s ON s.id=c.stop",
        )?;
        let mut put_shape = tx.prepare("INSERT INTO shapes VALUES(?,?,?)")?;
        let mut put_pattern = tx.prepare("INSERT INTO patterns VALUES(?,?,?,?,?)")?;
        let mut rows = pats.query([])?;
        let mut next = 1i64;
        while let Some(r) = rows.next()? {
            let pid: i64 = r.get(0)?;
            let shape: String = r.get::<_, Option<String>>(3)?.unwrap_or_default();
            let mode: i64 = r.get::<_, Option<i64>>(5)?.unwrap_or(-1);
            let points: Option<String> = r.get(6)?;
            let mut sid: Option<i64> = None;
            if let Some(points) = points {
                sid = Some(match shape_ids.get(&shape) {
                    Some(&i) => i,
                    None => {
                        let pts: Vec<[f64; 2]> = serde_json::from_str(&points)?;
                        let simple = geometry::simplify(&pts, 3.0);
                        let line = geometry::encode(&simple);
                        put_shape.execute(params![next, line, Option::<String>::None])?;
                        shape_points.insert(next, simple);
                        shape_ids.insert(shape.clone(), next);
                        next += 1;
                        next - 1
                    }
                });
            } else if mode == 2 {
                let (key, stops): (String, String) = stops_of.query_row([pid], |r| Ok((r.get(0)?, r.get(1)?)))?;
                sid = Some(match rail_ids.get(&key) {
                    Some(&i) => i,
                    None => {
                        let stops: Vec<Value> = serde_json::from_str(&stops)?;
                        let m = tracks::match_stops(&stops);
                        let simple = |v: &Value| -> Vec<Vec<[f64; 2]>> {
                            v.as_array()
                                .into_iter()
                                .flatten()
                                .map(|seg| geometry::simplify(&serde_json::from_value::<Vec<[f64; 2]>>(seg.clone()).unwrap_or_default(), 3.0))
                                .collect()
                        };
                        let (on_track, off_track) = (simple(&m["tracks"]), simple(&m["gaps"]));
                        let tracks: Vec<String> = on_track.iter().map(|p| geometry::encode(p)).collect();
                        let gaps: Vec<String> = off_track.iter().map(|p| geometry::encode(p)).collect();
                        // Only the stretches matched to real track tell which way a train runs.
                        shape_points.insert(next, on_track.concat());
                        rail_matched += tracks.len() as i64;
                        rail_gaps += gaps.len() as i64;
                        put_shape.execute(params![
                            next,
                            tracks.join(" "),
                            if gaps.is_empty() { None } else { Some(gaps.join(" ")) }
                        ])?;
                        rail_ids.insert(key, next);
                        next += 1;
                        next - 1
                    }
                });
            }
            if let Some(sid) = sid {
                pattern_shape.push((pid, sid));
            }
            put_pattern.execute(params![pid, r.get::<_, String>(1)?, r.get::<_, String>(2)?, sid, r.get::<_, String>(4)?])?;
        }
    }
    if op == "stibmivb" {
        let n = localise_names(&tx, zip, true)?;
        eprintln!("  {op}: {n} stop names in Dutch and French");
    }
    if op == "nmbssncb" {
        change_rules(&tx, zip)?;
        let n: i64 = tx.query_row("SELECT count(*) FROM changes", [], |r| r.get(0))?;
        eprintln!("  {op}: {n} change times");
        let n = exits::write(&tx, &shape_points, &pattern_shape)?;
        eprintln!("  {op}: exit side known at {n} train stops");
        let n = localise_names(&tx, zip, false)?;
        eprintln!("  {op}: {n} station names localised");
    }
    let n = keep_aliases(&tx, zip)?;
    eprintln!("  {op}: {n} stop names in other languages");
    tx.execute_batch(
        "CREATE INDEX nearby ON calls(stop,board,pattern);
         CREATE INDEX timetable ON trips(pattern,start,service);
         CREATE INDEX names ON stops(name COLLATE NOCASE);
         CREATE INDEX aliases_by_alias ON aliases(alias COLLATE NOCASE);
         CREATE INDEX lonlat ON stops(x,y);",
    )?;
    let count = |t: &str| -> rusqlite::Result<i64> { tx.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0)) };
    let s = Stats {
        op: op.into(),
        routes: count("routes")?,
        stops: count("stops")?,
        patterns: count("patterns")?,
        trips: count("trips")?,
        shapes: count("shapes")?,
        rail_matched,
        rail_gaps,
        last,
        feed_end,
    };
    tx.execute(
        "INSERT INTO metadata VALUES(?,unixepoch(),?,?,?,?,?,?,?)",
        params![op, ymd(window_start), ymd(window_end), etag, s.routes, s.stops, s.patterns, s.trips],
    )?;
    if s.trips == 0 {
        return Err(format!("{op}: no trips in window").into());
    }
    tx.commit()?;
    db.execute_batch("DETACH src; VACUUM; PRAGMA optimize;")?;
    Ok(s)
}

fn sha256(path: &Path) -> Res<String> {
    let mut h = Sha256::new();
    let mut f = BufReader::new(fs::File::open(path)?);
    let mut buf = vec![0; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}

fn gzip(src: &Path, dst: &Path) -> Res<()> {
    let mut input = BufReader::new(fs::File::open(src)?);
    let mut enc = flate2::write::GzEncoder::new(BufWriter::new(fs::File::create(dst)?), flate2::Compression::best());
    std::io::copy(&mut input, &mut enc)?;
    enc.finish()?.flush()?;
    Ok(())
}

fn main() -> Res<()> {
    let a = args()?;
    fs::create_dir_all(a.out.join("work"))?;
    let mut entries = vec![];
    for op in &a.ops {
        let name = OPERATORS.iter().find(|o| o.0 == op).ok_or(format!("unknown operator {op}"))?.1;
        let mut zip = a.input.join(format!("{op}.zip"));
        let mut runs = vec![];
        // Across the border: not one operator's feed but a strip of several, cut out here (see border.rs).
        if op == "border" {
            zip = a.out.join("work").join("border.zip");
            let b = border::build(&a.input, &zip)?;
            let per: Vec<String> = b.sources.iter().map(|(s, n)| format!("{s} {n}")).collect();
            eprintln!("  {op}: {} trips, {} calls ({}); {} listed by a Belgian operator too, cut", b.trips, b.calls, per.join(", "), b.twice);
            runs = b.operators;
        }
        let etag = fs::read_to_string(a.input.join(format!("{op}.etag"))).unwrap_or_default().trim().to_string();
        let full = a.out.join("work").join(format!("{op}.full.sqlite"));
        let t = Instant::now();
        // NMBS's own timetable with the ICE and Eurostar folded in, when their feed is there (see intl.rs).
        let intl_zip = a.input.join("intl.zip");
        let extra = op == "nmbssncb" && intl_zip.exists();
        let feed = if extra { a.out.join("work").join("nmbssncb.merged.zip") } else { zip.clone() };
        if extra {
            let m = intl::merge(&zip, &intl_zip, &feed)?;
            eprintln!("  {op}: {} ICE and Eurostar trips folded in ({} calls)", m.trips, m.calls);
        }
        if !(a.reuse && full.exists()) {
            if full.exists() {
                fs::remove_file(&full)?;
            }
            import::import(&feed, &full, &etag, |s| eprintln!("  {op}: {s}"))?;
        }
        let imported = t.elapsed();
        let db = a.out.join(format!("{op}.sqlite"));
        let s = compact(&full, &db, op, &etag, &a, &feed)?;
        // Across the border: who runs each line (ASEAG, RGTR, Ilévia…), shown with it in the app.
        if !runs.is_empty() {
            let c = Connection::open(&db)?;
            border::label(&c, &runs)?;
            c.execute_batch("VACUUM")?;
        }
        let gz = a.out.join(format!("{op}.sqlite.gz"));
        gzip(&db, &gz)?;
        let (zip_bytes, full_bytes, db_bytes, gz_bytes) = (
            fs::metadata(&zip)?.len(),
            fs::metadata(&full)?.len(),
            fs::metadata(&db)?.len(),
            fs::metadata(&gz)?.len(),
        );
        eprintln!(
            "{op}: gtfs {:.1} MB · full {:.1} MB · compact {:.1} MB · gz {:.1} MB · {} routes, {} stops, {} patterns, {} trips, {} shapes, rail {} legs matched / {} gaps · import {:.1}s total {:.1}s",
            zip_bytes as f64 / 1e6, full_bytes as f64 / 1e6, db_bytes as f64 / 1e6, gz_bytes as f64 / 1e6,
            s.routes, s.stops, s.patterns, s.trips, s.shapes, s.rail_matched, s.rail_gaps,
            imported.as_secs_f64(), t.elapsed().as_secs_f64()
        );
        let mut entry = json!({
            "id": s.op, "name": name,
            "file": format!("{op}.sqlite.gz"),
            "bytes": gz_bytes, "sha256": sha256(&gz)?,
            "sqliteBytes": db_bytes, "sqliteSha256": sha256(&db)?,
            "format": 2,
            "counts": {"routes": s.routes, "stops": s.stops, "patterns": s.patterns, "trips": s.trips, "shapes": s.shapes},
            "measured": {"gtfsBytes": zip_bytes, "fullSqliteBytes": full_bytes},
            // Per operator, so the daily job can rebuild one operator and keep the others' files.
            // Up to the last day with service, which is sooner when the operator's timetable ends inside the window.
            "window": {"start": a.date.to_string(), "end": s.last.max(a.date).to_string()},
            "source": {"url": SOURCE.replace("{op}", op), "etag": etag, "sha256": sha256(&zip)?, "lastDay": s.feed_end.to_string(), "licence": "CC BY 4.0", "attribution": format!("{name} via Belgian Mobility open data")},
        });
        if op == "border" {
            let urls: Vec<&str> = border::SOURCES.iter().map(|s| s.url).collect();
            entry["source"] = json!({"url": urls, "etag": "", "sha256": border::sources_sha(&a.input, |p| sha256(p))?, "lastDay": s.feed_end.to_string(),
                "licence": "CC BY 4.0; Licence Ouverte 2.0", "attribution": border::ATTRIBUTION});
        }
        // The second source in this file: a new feed of it rebuilds the file too (tools/publish.py).
        if extra {
            entry["extra"] = json!({"url": intl::SOURCE, "sha256": sha256(&intl_zip)?, "licence": "CC BY 4.0", "attribution": intl::ATTRIBUTION});
        }
        entries.push(entry);
    }
    let window_end = entries.iter().filter_map(|e| e["window"]["end"].as_str()).min().unwrap_or_default().to_string();
    let total: u64 = entries.iter().map(|e| e["bytes"].as_u64().unwrap()).sum();
    let manifest = json!({
        "version": 1,
        "built": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "window": {"start": a.date.to_string(), "end": window_end},
        "totalBytes": total,
        "operators": entries,
    });
    fs::write(a.out.join("manifest.json"), serde_json::to_string_pretty(&manifest)?)?;
    eprintln!("total compressed {:.1} MB", total as f64 / 1e6);
    Ok(())
}

