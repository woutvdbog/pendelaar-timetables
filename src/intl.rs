//! International trains NMBS's own timetable leaves out: the ICE (Brussels–Liège–Aachen–Frankfurt,
//! Antwerp–Brussels Airport–Cologne) and Eurostar (Paris–Brussels–Liège–Cologne, Brussels–Rotterdam–
//! Amsterdam). They come from gtfs.de's long-distance feed (CC BY 4.0, data by DELFI e.V.) and are
//! folded into NMBS's GTFS before it is imported, so to the app they are trains like any other,
//! at the same stations: a change at Bruxelles-Midi or Liège-Guillemins just works.
//!
//! Only their calls at stations NMBS also lists are kept (Belgium, and the border stations NMBS
//! goes to: Aachen Hbf, Paris Nord, Roosendaal, …), and only trains that stop in Belgium.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Read, Write},
    path::Path,
};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// Where the trains come from, for the manifest and the app's credits.
pub const SOURCE: &str = "https://download.gtfs.de/germany/fv_free/latest.zip";
pub const ATTRIBUTION: &str = "ICE and Eurostar: GTFS.DE, data by DELFI e.V.";

/// A stop as near as this to an NMBS station is that station (gtfs.de and NMBS place them a little apart).
const SAME_STATION_M: f64 = 400.0;

/// The name iRail gives these trains ("ICE 18", "EUR 9316"): the app's live data looks them up by it.
/// None for every other train: NMBS's own timetable has its EuroCity and the rest already.
pub fn kind_of(short: &str) -> Option<&'static str> {
    let first = short.split_whitespace().next().unwrap_or("");
    match first {
        "ICE" => Some("ICE"),
        "THA" | "EST" | "EUR" => Some("EUR"),
        // European Sleeper, the night train to Berlin and Prague.
        "ES" => Some("ES"),
        _ => None,
    }
}

/// A point where the train crosses a border, as gtfs.de names it ("Quevy(fr)", "Aachen Süd(Gr)"):
/// NMBS has a point there too, but nobody gets on or off.
pub fn border(name: &str) -> bool {
    name.ends_with("(fr)") || name.ends_with("(Gr)") || name.contains("[Grenze]")
}

/// An NMBS station, as a stop trains call at: `gs:nmbssncb:8814001`, not one of its platforms.
#[derive(Clone, Debug)]
pub struct Station {
    pub id: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
}

fn metres(y1: f64, x1: f64, y2: f64, x2: f64) -> f64 {
    let k = (y1.to_radians()).cos();
    111_320.0 * ((y2 - y1).powi(2) + ((x2 - x1) * k).powi(2)).sqrt()
}

/// The NMBS station at a stop's spot, if there is one.
pub fn nearest(stations: &[Station], y: f64, x: f64) -> Option<&Station> {
    stations
        .iter()
        .map(|s| (metres(y, x, s.y, s.x), s))
        .filter(|(d, _)| *d <= SAME_STATION_M)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, s)| s)
}

/// What is left of a trip: its calls (by index) at NMBS stations, and where it really goes.
#[derive(Debug, PartialEq)]
pub struct Kept {
    pub calls: Vec<usize>,
    pub head: String,
}

/// A trip's calls as (its own stop name, NMBS station) in order. None when fewer than two NMBS
/// stations are left or none of them is in Belgium (UIC 88…): then it's no train for the app.
pub fn trim(calls: &[(&str, Option<&str>)]) -> Option<Kept> {
    let mut kept: Vec<usize> = vec![];
    for (i, (_, st)) in calls.iter().enumerate() {
        let Some(st) = st else { continue };
        // Two of its stops on one NMBS station: one call.
        if kept.last().is_some_and(|&j| calls[j].1 == Some(*st)) {
            continue;
        }
        kept.push(i);
    }
    let belgian = kept.iter().any(|&i| calls[i].1.is_some_and(|s| s.trim_start_matches("gs:nmbssncb:").starts_with("88")));
    if kept.len() < 2 || !belgian {
        return None;
    }
    Some(Kept { calls: kept, head: calls.last()?.0.to_string() })
}

type Row = HashMap<String, String>;

/// Every row of one file in a GTFS zip, by column name.
fn rows(z: &mut zip::ZipArchive<File>, name: &str) -> Res<Vec<Row>> {
    let Ok(file) = z.by_name(name) else { return Ok(vec![]) };
    let mut rd = csv::Reader::from_reader(file);
    let h: Vec<String> = rd.headers()?.iter().map(|c| c.trim().trim_start_matches('\u{feff}').to_string()).collect();
    let mut out = vec![];
    for r in rd.records() {
        let r = r?;
        out.push(h.iter().cloned().zip(r.iter().map(|v| v.trim().to_string())).collect());
    }
    Ok(out)
}

/// How many trains and calls were folded in.
pub struct Merged {
    pub trips: usize,
    pub calls: usize,
}

/// NMBS's GTFS (`nmbs`) with the international trains of gtfs.de's feed (`intl`) added, as `out`.
pub fn merge(nmbs: &Path, intl: &Path, out: &Path) -> Res<Merged> {
    let mut nz = zip::ZipArchive::new(File::open(nmbs)?)?;
    let mut iz = zip::ZipArchive::new(File::open(intl)?)?;

    // NMBS's stations: the stops its trains call at that aren't a platform (no `_10`).
    let stations: Vec<Station> = rows(&mut nz, "stops.txt")?
        .into_iter()
        .filter(|r| r.get("location_type").map_or(true, |t| t.is_empty() || t == "0") && !r["stop_id"].contains('_'))
        .filter_map(|r| Some(Station { id: r["stop_id"].clone(), name: r["stop_name"].clone(), x: r["stop_lon"].parse().ok()?, y: r["stop_lat"].parse().ok()? }))
        .collect();
    let names: HashMap<String, String> = stations.iter().map(|s| (s.id.clone(), s.name.clone())).collect();

    // Its own stops: their NMBS station, and the name of the station they belong to.
    let istops = rows(&mut iz, "stops.txt")?;
    let own_name: HashMap<String, String> = istops.iter().map(|r| (r["stop_id"].clone(), r["stop_name"].clone())).collect();
    let mut at: HashMap<String, (String, Option<String>)> = HashMap::new();
    for r in &istops {
        let parent = r.get("parent_station").filter(|p| !p.is_empty());
        let name = parent.and_then(|p| own_name.get(p)).unwrap_or(&r["stop_name"]).clone();
        let (Ok(y), Ok(x)) = (r["stop_lat"].parse::<f64>(), r["stop_lon"].parse::<f64>()) else { continue };
        let station = if border(&r["stop_name"]) { None } else { nearest(&stations, y, x).map(|s| s.id.clone()) };
        at.insert(r["stop_id"].clone(), (name, station));
    }

    let routes: HashMap<String, Row> = rows(&mut iz, "routes.txt")?.into_iter().map(|r| (r["route_id"].clone(), r)).collect();
    let trips: HashMap<String, Row> = rows(&mut iz, "trips.txt")?
        .into_iter()
        .filter(|t| routes.get(&t["route_id"]).and_then(|r| kind_of(&r["route_short_name"])).is_some())
        .map(|t| (t["trip_id"].clone(), t))
        .collect();
    let mut times: HashMap<String, Vec<Row>> = HashMap::new();
    for r in rows(&mut iz, "stop_times.txt")? {
        if trips.contains_key(&r["trip_id"]) {
            times.entry(r["trip_id"].clone()).or_default().push(r);
        }
    }

    // The rows to add, file by file, by column name.
    let mut add: HashMap<&str, Vec<Row>> = HashMap::new();
    let row = |pairs: &[(&str, String)]| -> Row { pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect() };
    let mut services = HashSet::new();
    let mut route_names: HashMap<String, String> = HashMap::new();
    let (mut n_trips, mut n_calls) = (0, 0);
    let mut ids: Vec<&String> = times.keys().collect();
    ids.sort();
    for id in ids {
        let mut calls = times[id].clone();
        calls.sort_by_key(|c| c["stop_sequence"].parse::<i64>().unwrap_or(0));
        let named: Vec<(&str, Option<&str>)> = calls
            .iter()
            .map(|c| at.get(&c["stop_id"]).map_or(("", None), |(n, s)| (n.as_str(), s.as_deref())))
            .collect();
        let Some(kept) = trim(&named) else { continue };
        let t = &trips[id];
        let route = &routes[&t["route_id"]];
        let kind = kind_of(&route["route_short_name"]).unwrap();
        let rid = format!("intl:{kind}:{}", t["route_id"]);
        // The destination as NMBS names it when it's one of its stations ("Paris Nord (FR)").
        let last = named.last().and_then(|c| c.1).and_then(|s| names.get(s)).cloned().unwrap_or(kept.head.clone());
        let first = named.first().and_then(|c| c.1).and_then(|s| names.get(s)).cloned().unwrap_or(named[0].0.to_string());
        route_names.entry(rid.clone()).or_insert(format!("{first} -- {last}"));
        let tid = format!("intl:{id}");
        add.entry("trips.txt").or_default().push(row(&[
            ("route_id", rid.clone()),
            ("service_id", format!("intl:{}", t["service_id"])),
            ("trip_id", tid.clone()),
            ("trip_headsign", last.clone()),
        ]));
        services.insert(t["service_id"].clone());
        for &i in &kept.calls {
            let c = &calls[i];
            add.entry("stop_times.txt").or_default().push(row(&[
                ("trip_id", tid.clone()),
                ("arrival_time", c["arrival_time"].clone()),
                ("departure_time", c["departure_time"].clone()),
                ("stop_id", named[i].1.unwrap().to_string()),
                ("stop_sequence", c["stop_sequence"].clone()),
                ("pickup_type", c.get("pickup_type").cloned().unwrap_or_default()),
                ("drop_off_type", c.get("drop_off_type").cloned().unwrap_or_default()),
            ]));
            n_calls += 1;
        }
        n_trips += 1;
    }
    let mut rids: Vec<_> = route_names.into_iter().collect();
    rids.sort();
    for (rid, long) in rids {
        let kind = rid.split(':').nth(1).unwrap_or("").to_string();
        add.entry("routes.txt").or_default().push(row(&[
            ("route_id", rid),
            ("agency_id", "intl".into()),
            ("route_short_name", kind),
            ("route_long_name", long),
            ("route_type", "2".into()),
            ("route_color", "016AB3".into()),
            ("route_text_color", "FFFFFF".into()),
        ]));
    }
    add.entry("agency.txt").or_default().push(row(&[
        ("agency_id", "intl".into()),
        ("agency_name", "ICE / Eurostar".into()),
        ("agency_timezone", "Europe/Brussels".into()),
        ("agency_url", "https://gtfs.de".into()),
    ]));
    for r in rows(&mut iz, "calendar.txt")? {
        if services.contains(&r["service_id"]) {
            let mut r = r.clone();
            r.insert("service_id".into(), format!("intl:{}", r["service_id"]));
            add.entry("calendar.txt").or_default().push(r);
        }
    }
    for r in rows(&mut iz, "calendar_dates.txt")? {
        if services.contains(&r["service_id"]) {
            let mut r = r.clone();
            r.insert("service_id".into(), format!("intl:{}", r["service_id"]));
            add.entry("calendar_dates.txt").or_default().push(r);
        }
    }

    // NMBS's files as they are, the new rows after theirs in their own column order.
    let mut w = zip::ZipWriter::new(File::create(out)?);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored).large_file(true);
    for i in 0..nz.len() {
        let mut f = nz.by_index(i)?;
        let name = f.name().to_string();
        let mut bytes = vec![];
        f.read_to_end(&mut bytes)?;
        w.start_file(name.as_str(), opts)?;
        w.write_all(&bytes)?;
        let Some(extra) = add.get(name.as_str()) else { continue };
        let header: Vec<String> = csv::Reader::from_reader(bytes.as_slice()).headers()?.iter().map(|c| c.trim().trim_start_matches('\u{feff}').to_string()).collect();
        if !bytes.ends_with(b"\n") {
            w.write_all(b"\n")?;
        }
        let mut cw = csv::WriterBuilder::new().terminator(csv::Terminator::CRLF).from_writer(vec![]);
        for r in extra {
            cw.write_record(header.iter().map(|c| r.get(c).map(String::as_str).unwrap_or("")))?;
        }
        w.write_all(&cw.into_inner().map_err(|e| e.to_string())?)?;
    }
    w.finish()?;
    Ok(Merged { trips: n_trips, calls: n_calls })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trains_are_named_as_irail_names_them() {
        assert_eq!(kind_of("ICE 79"), Some("ICE"));
        assert_eq!(kind_of("ICE"), Some("ICE"));
        assert_eq!(kind_of("THA"), Some("EUR"));
        // European Sleeper, the night train Brussels–Berlin–Prague: not a Eurostar.
        assert_eq!(kind_of("ES"), Some("ES"));
        // Trains NMBS's own timetable has already (EuroCity to the Netherlands) aren't taken twice.
        assert_eq!(kind_of("EC EC"), None);
        assert_eq!(kind_of("IC"), None);
        assert_eq!(kind_of("RJ"), None);
    }

    fn station(id: &str, name: &str, y: f64, x: f64) -> Station {
        Station { id: id.into(), name: name.into(), x, y }
    }

    #[test]
    fn a_stop_is_nmbs_s_station_at_the_same_spot() {
        let nmbs = vec![
            station("gs:nmbssncb:8814001", "Bruxelles-Midi", 50.83571, 4.33653),
            station("gs:nmbssncb:8841004", "Liège-Guillemins", 50.624551, 5.566698),
        ];
        // gtfs.de puts Bruxelles Midi a few tens of metres away from NMBS.
        assert_eq!(nearest(&nmbs, 50.835377, 4.335694).map(|s| s.id.as_str()), Some("gs:nmbssncb:8814001"));
        // Aachen Süd, a border point NMBS doesn't list: no station.
        assert!(nearest(&nmbs, 50.731915, 6.04541).is_none());
    }

    #[test]
    fn a_trip_keeps_its_nmbs_stations_and_its_real_destination() {
        let calls = vec![
            ("Bruxelles Midi", Some("gs:nmbssncb:8814001")),
            ("Liège-Guillemins", Some("gs:nmbssncb:8841004")),
            ("Aachen Süd(Gr)", None),
            ("Aachen, Hbf", Some("gs:nmbssncb:8015345")),
            ("Köln Hbf", None),
            ("Frankfurt(Main)Hbf", None),
        ];
        let kept = trim(&calls).unwrap();
        assert_eq!(kept.calls, vec![0, 1, 3]);
        assert_eq!(kept.head, "Frankfurt(Main)Hbf");
    }

    #[test]
    fn a_trip_without_a_belgian_station_or_with_one_station_left_is_dropped() {
        // Only Aachen is NMBS's: one call left.
        assert!(trim(&[("Köln Hbf", None), ("Aachen, Hbf", Some("gs:nmbssncb:8015345")), ("Aachen Süd(Gr)", None)]).is_none());
        // Two NMBS stations, neither in Belgium (88…).
        assert!(trim(&[("Paris Nord", Some("gs:nmbssncb:8727100")), ("Aachen, Hbf", Some("gs:nmbssncb:8015345"))]).is_none());
    }

    #[test]
    fn a_border_point_is_never_a_station() {
        // gtfs.de marks where a train crosses a border; NMBS has a point there too, where nobody gets on.
        assert!(border("Quevy(fr)"));
        assert!(border("Aachen Süd(Gr)"));
        assert!(border("Flensburg [Grenze]"));
        assert!(!border("Bruxelles Midi"));
        assert!(!border("Roosendaal"));
    }

    #[test]
    fn two_stops_on_one_station_are_one_call() {
        let kept = trim(&[
            ("Aachen, Hbf", Some("gs:nmbssncb:8015345")),
            ("Aachen Hbf", Some("gs:nmbssncb:8015345")),
            ("Liège-Guillemins", Some("gs:nmbssncb:8841004")),
        ])
        .unwrap();
        assert_eq!(kept.calls, vec![0, 2]);
    }
}
