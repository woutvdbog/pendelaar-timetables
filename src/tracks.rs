//! Offline inference from OSM railways. No claim about the actual assigned track.
use serde_json::{json, Value};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    sync::{LazyLock, Mutex},
};
type Point = [f64; 2];
type Grid = (i32, i32);
type Segment = Vec<Point>;
struct Graph {
    points: Vec<Point>,
    edges: Vec<Vec<(usize, u32)>>,
    cells: HashMap<Grid, Vec<usize>>,
    cache: Mutex<HashMap<(Grid, Grid), Segment>>,
}
fn xy(p: Point) -> Grid {
    (
        (p[0] * 70000.).round() as i32,
        (p[1] * 111200.).round() as i32,
    )
}
fn meters(a: Point, b: Point) -> u32 {
    ((a[0] - b[0]) * 70000.)
        .hypot((a[1] - b[1]) * 111200.)
        .round() as u32
}
static GRAPH: LazyLock<Graph> = LazyLock::new(Graph::load);
impl Graph {
    fn load() -> Self {
        let mut g = Self {
            points: vec![],
            edges: vec![],
            cells: HashMap::new(),
            cache: Mutex::default(),
        };
        let mut ids = HashMap::new();
        let mut data = include_bytes!("../rail.bin")
            .chunks_exact(4)
            .map(|w| i32::from_le_bytes(w.try_into().unwrap()));
        while let Some(n) = data.next() {
            let mut prev: Option<usize> = None;
            for _ in 0..n {
                let pair = (data.next().unwrap(), data.next().unwrap());
                let i = *ids.entry(pair).or_insert_with(|| {
                    let p = [pair.0 as f64 / 1e7, pair.1 as f64 / 1e7];
                    let id = g.points.len();
                    g.points.push(p);
                    g.edges.push(vec![]);
                    let (x, y) = xy(p);
                    g.cells.entry((x / 256, y / 256)).or_default().push(id);
                    id
                });
                if let Some(j) = prev {
                    let len = meters(g.points[i], g.points[j]).max(1);
                    g.edges[i].push((j, len));
                    g.edges[j].push((i, len));
                }
                prev = Some(i);
            }
        }
        g
    }
    /// Track points near `p` with their endpoint penalty (metres off the track). Some stations abroad
    /// have only rough positions in the timetable (to the minute of arc: Lille Flandres, Ascq, Capellen,
    /// Clervaux lie 400-800 m from any track): with nothing within 220 m, the nearest track within 800 m,
    /// its penalty counted from the nearest point, so the rough position doesn't fail the detour bound.
    fn candidates(&self, p: Point) -> Vec<(u32, usize)> {
        let near = self.around(p, 1, 220);
        if !near.is_empty() {
            return near;
        }
        let mut far = self.around(p, 4, 800);
        let nearest = far.first().map_or(0, |c| c.0);
        for c in &mut far {
            c.0 -= nearest
        }
        far
    }
    fn around(&self, p: Point, cells: i32, max: u32) -> Vec<(u32, usize)> {
        let (x, y) = xy(p);
        let mut a = vec![];
        for i in x / 256 - cells..=x / 256 + cells {
            for j in y / 256 - cells..=y / 256 + cells {
                for &v in self.cells.get(&(i, j)).into_iter().flatten() {
                    let d = meters(self.points[v], p);
                    if d <= max {
                        a.push((d, v))
                    }
                }
            }
        }
        a.sort_unstable();
        a.truncate(20);
        a
    }
    fn route(&self, a: Point, b: Point) -> Segment {
        let key = (xy(a), xy(b));
        if let Some(s) = self.cache.lock().unwrap().get(&key) {
            return s.clone();
        }
        let path = self.solve(a, b);
        let mut cache = self.cache.lock().unwrap();
        if cache.len() > 12000 {
            cache.clear()
        }
        cache.insert(key, path.clone());
        path
    }
    fn solve(&self, a: Point, b: Point) -> Segment {
        let mut heap = BinaryHeap::new();
        let mut best = HashMap::new();
        let ends: HashMap<usize, u32> = self
            .candidates(b)
            .into_iter()
            .map(|(d, i)| (i, d * 4))
            .collect();
        if ends.is_empty() {
            return vec![];
        }
        for (d, i) in self.candidates(a) {
            heap.push(Reverse((d * 4 + meters(self.points[i], b), d * 4, i)));
            best.insert(i, (d * 4, i));
        }
        let mut limit = meters(a, b) * 3 + 1800;
        let mut target = None;
        while let Some(Reverse((estimate, cost, i))) = heap.pop() {
            if estimate > limit {
                break;
            }
            if best[&i].0 < cost {
                continue;
            }
            if let Some(penalty) = ends.get(&i) {
                if cost + penalty <= limit {
                    limit = cost + penalty;
                    target = Some(i)
                }
            }
            for &(j, d) in &self.edges[i] {
                let next = cost + d;
                if best.get(&j).is_none_or(|v| next < v.0) {
                    best.insert(j, (next, i));
                    heap.push(Reverse((next + meters(self.points[j], b), next, j)));
                }
            }
        }
        let mut out = vec![];
        if let Some(mut i) = target {
            loop {
                out.push(self.points[i]);
                let parent = best[&i].1;
                if parent == i {
                    break;
                }
                i = parent
            }
        }
        if out.len() < 2 {
            return vec![];
        }
        out.reverse();
        out
    }
}
pub fn match_stops(stops: &[Value]) -> Value {
    let mut matched = vec![];
    let mut gaps = vec![];
    let point = |s: &Value| {
        [
            s["x"].as_f64().unwrap_or_default(),
            s["y"].as_f64().unwrap_or_default(),
        ]
    };
    for pair in stops.windows(2) {
        let (a, b) = (point(&pair[0]), point(&pair[1]));
        let segment = GRAPH.route(a, b);
        if segment.is_empty() {
            gaps.push([a, b])
        } else {
            matched.push(segment)
        }
    }
    json!({"tracks":matched,"gaps":gaps})
}
#[test]
fn tielt() {
    let s = GRAPH.route([3.330341, 50.990842], [3.534432, 50.978258]);
    assert!(s.len() > 20);
    assert!(GRAPH.route([0., 0.], [3.534432, 50.978258]).is_empty());
}
#[test]
fn abroad() {
    // Track across the border: Mouscron to Tourcoing and on to Lille.
    assert!(GRAPH.route([3.2341, 50.7417], [3.1681, 50.7166]).len() > 10);
    // Stations with rough positions in the NMBS timetable, 400-600 m off the track.
    assert!(GRAPH.route([3.1275, 50.6242], [3.0667, 50.6333]).len() > 10); // Pont de Bois - Lille Flandres
    assert!(GRAPH.route([3.1089, 50.6269], [3.0991, 50.6205]).len() > 2); // Hellemmes - Lezennes
    assert!(GRAPH.route([6.1061, 49.7489], [6.1042, 49.8475]).len() > 10); // Mersch - Ettelbruck
    assert!(GRAPH.route([5.9908, 49.645], [6.0201, 49.6259]).len() > 2); // Capellen - Mamer
}
