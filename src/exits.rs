//! The side to get out on at each train stop, from `platform_sides.json`.
//!
//! That file (built by `tools/platform_sides.py` from OpenStreetMap) gives, per station
//! platform, the direction of its track and which side of it the platform lies on. Here each
//! call's direction of travel comes from its pattern's shape around the station, so the side
//! follows from which way along that track the train runs. A call gets no row unless the shape
//! passes close by and runs clearly along the platform's track.

use rusqlite::{params, Transaction};
use serde_json::Value;
use std::collections::HashMap;

type Point = [f64; 2];

const SIDES: &str = include_str!("../platform_sides.json");
const NEAR_M: f64 = 150.0; // the shape must pass this close to the station
const SPAN_M: f64 = 60.0; // direction of travel over this far either side of the station
const ALONG: f64 = 0.85; // |cos| between travel and track: about 30° at most

fn key(x: f64, y: f64, p: &str) -> String {
    format!("{x:.5},{y:.5},{}", p.trim().to_uppercase())
}

/// The direction a train arrives in along `line` at `at`, as a unit vector in local metres.
/// None at the start of the line (nothing to arrive along), where it bends on the way in, and
/// where the train turns back or swerves on leaving (a reversal: arriving and leaving disagree).
fn travel(line: &[Point], at: Point) -> Option<(f64, f64)> {
    let k = at[1].to_radians().cos();
    let m = |p: &Point| ((p[0] - at[0]) * 111_320.0 * k, (p[1] - at[1]) * 110_540.0);
    let xy: Vec<_> = line.iter().map(m).collect();
    let (i, d) = xy.iter().enumerate().map(|(i, p)| (i, p.0.hypot(p.1))).min_by(|a, b| a.1.total_cmp(&b.1))?;
    if d > NEAR_M {
        return None;
    }
    let dist = |a: usize, b: usize| (xy[a].0 - xy[b].0).hypot(xy[a].1 - xy[b].1);
    let unit = |a: usize, b: usize| {
        let (x, y) = (xy[b].0 - xy[a].0, xy[b].1 - xy[a].1);
        let l = x.hypot(y);
        (l > 1.0).then(|| (x / l, y / l))
    };
    // Back along the way in, at least SPAN_M, and the way in must be straight.
    let mut a = i;
    while a > 0 && dist(i, a) < SPAN_M {
        a -= 1;
    }
    if dist(i, a) < SPAN_M / 2.0 {
        return None;
    }
    let path: f64 = (a..i).map(|j| dist(j, j + 1)).sum();
    if path > dist(a, i) * 1.1 {
        return None;
    }
    let arrive = unit(a, i)?;
    // Onwards, if the line goes on: leaving must carry on the same way.
    let mut b = i;
    while b + 1 < xy.len() && dist(b, i) < SPAN_M {
        b += 1;
    }
    if dist(b, i) >= SPAN_M / 2.0 {
        let leave = unit(i, b)?;
        if arrive.0 * leave.0 + arrive.1 * leave.1 < 0.7 {
            return None;
        }
    }
    Some(arrive)
}

pub fn write(tx: &Transaction, shapes: &HashMap<i64, Vec<Point>>, patterns: &[(i64, i64)]) -> rusqlite::Result<usize> {
    let data: Value = serde_json::from_str(SIDES).expect("platform_sides.json");
    let mut sides = HashMap::new();
    for p in data["platforms"].as_array().into_iter().flatten() {
        let f = |k: &str| p[k].as_f64().unwrap_or(0.0);
        sides.insert(key(f("x"), f("y"), p["p"].as_str().unwrap_or("")), (f("dx"), f("dy"), f("side")));
    }
    let mut stops = HashMap::new();
    {
        let mut q = tx.prepare("SELECT id,x,y,platform FROM stops WHERE platform<>''")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let (x, y): (f64, f64) = (r.get(1)?, r.get(2)?);
            if let Some(&s) = sides.get(&key(x, y, &r.get::<_, String>(3)?)) {
                stops.insert(r.get::<_, i64>(0)?, ([x, y], s));
            }
        }
    }
    // Never the first stop: nobody gets out where the train starts.
    let mut calls = tx.prepare("SELECT seq,stop FROM calls WHERE pattern=? AND alight=1 AND seq>(SELECT min(seq) FROM calls WHERE pattern=?1)")?;
    let mut put = tx.prepare("INSERT INTO exits VALUES(?,?,?)")?;
    let mut n = 0;
    for &(pid, sid) in patterns {
        let Some(line) = shapes.get(&sid).filter(|l| l.len() > 1) else { continue };
        let rows: Vec<(i64, i64)> = calls.query_map([pid], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        for (seq, stop) in rows {
            let Some(&(at, (dx, dy, side))) = stops.get(&stop) else { continue };
            let Some((tx_, ty)) = travel(line, at) else { continue };
            let along = tx_ * dx + ty * dy;
            if along.abs() < ALONG {
                continue;
            }
            put.execute(params![pid, seq, if along > 0.0 { side } else { -side } as i64])?;
            n += 1;
        }
    }
    Ok(n)
}

#[cfg(test)]
mod test {
    use super::*;
    #[test]
    fn travel_follows_the_line() {
        // A line running east through the station: travel is +x.
        let line: Vec<Point> = (0..20).map(|i| [4.0 + i as f64 * 0.0005, 51.0]).collect();
        let (x, y) = travel(&line, [4.005, 51.0]).unwrap();
        assert!(x > 0.99 && y.abs() < 0.01);
        // Far from the line: unknown.
        assert!(travel(&line, [4.005, 51.01]).is_none());
        // At the start of the line there is no way in.
        assert!(travel(&line, [4.0, 51.0]).is_none());
        // In, then straight back out (a reversal): unknown.
        let back: Vec<Point> = (0..10).map(|i| [4.0 + i as f64 * 0.0005, 51.0]).chain((0..10).rev().map(|i| [4.0 + i as f64 * 0.0005, 51.00001])).collect();
        assert!(travel(&back, [4.0045, 51.0]).is_none());
    }
}
