//! Line simplification and Google encoded polylines (precision 1e5, lat/lon order).

type Point = [f64; 2]; // [lon, lat]

/// Approximate metres in a local equirectangular projection (enough for Belgium at 3 m tolerance).
fn local(p: Point, lat0: f64) -> (f64, f64) {
    (p[0] * 111_320.0 * lat0.to_radians().cos(), p[1] * 110_540.0)
}

fn segment_distance(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx * dx + dy * dy;
    let t = if len == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len).clamp(0.0, 1.0) };
    (p.0 - a.0 - t * dx).hypot(p.1 - a.1 - t * dy)
}

/// Douglas–Peucker with a tolerance in metres. Keeps first and last points.
pub fn simplify(points: &[Point], tolerance: f64) -> Vec<Point> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let lat0 = points[0][1];
    let xy: Vec<_> = points.iter().map(|&p| local(p, lat0)).collect();
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut stack = vec![(0, points.len() - 1)];
    while let Some((s, e)) = stack.pop() {
        let (mut best, mut idx) = (0.0, 0);
        for i in s + 1..e {
            let d = segment_distance(xy[i], xy[s], xy[e]);
            if d > best {
                best = d;
                idx = i;
            }
        }
        if best > tolerance {
            keep[idx] = true;
            stack.push((s, idx));
            stack.push((idx, e));
        }
    }
    points.iter().zip(keep).filter(|(_, k)| *k).map(|(p, _)| *p).collect()
}

fn push(out: &mut String, v: i64) {
    let mut v = if v < 0 { !(v << 1) } else { v << 1 };
    while v >= 0x20 {
        out.push(char::from_u32(((0x20 | (v & 0x1f)) + 63) as u32).unwrap());
        v >>= 5;
    }
    out.push(char::from_u32((v + 63) as u32).unwrap());
}

pub fn encode(points: &[Point]) -> String {
    let mut out = String::new();
    let (mut plat, mut plon) = (0i64, 0i64);
    for p in points {
        let (lat, lon) = ((p[1] * 1e5).round() as i64, (p[0] * 1e5).round() as i64);
        push(&mut out, lat - plat);
        push(&mut out, lon - plon);
        plat = lat;
        plon = lon;
    }
    out
}

#[cfg(test)]
mod test {
    use super::*;
    #[test]
    fn google_example() {
        // Reference from the polyline algorithm documentation: (38.5,-120.2),(40.7,-120.95),(43.252,-126.453)
        let pts = [[-120.2, 38.5], [-120.95, 40.7], [-126.453, 43.252]];
        assert_eq!(encode(&pts), "_p~iF~ps|U_ulLnnqC_mqNvxq`@");
    }
    #[test]
    fn straight_line_collapses() {
        let pts: Vec<_> = (0..50).map(|i| [3.0 + i as f64 * 1e-4, 51.0]).collect();
        assert_eq!(simplify(&pts, 3.0).len(), 2);
    }
}
