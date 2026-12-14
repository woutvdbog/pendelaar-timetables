#!/usr/bin/env python3
"""Which side of a Belgian train platform is: derived from OpenStreetMap, kept only when sure.

Writes platform_sides.json, which the pipeline turns into an exit side ("left" or
"right", looking the way the train goes) for each train stop. Rerun now and then, as OSM
mapping improves:

    python3 -I tools/platform_sides.py --gtfs .cache/nmbssncb.zip [--cache .cache/osm]

For every GTFS stop with a platform number, it looks for the OSM platform carrying that number
within 700 m of the station, then for the track along it:
- a platform edge (railway=platform_edge) with the number: the nearest rail;
- a platform numbered for that track alone: the nearest rail, provided there is no rail as near
  on the platform's other side (that would make it an island numbered wrongly);
- an island platform ("3;4"): only where the rail itself carries railway:track_ref.
It then keeps the side only if the whole platform lies on one side of that track, the track is
straight there, and every platform with that number agrees. Anything less is left out: the app
shows no side rather than a guess.

Data © OpenStreetMap contributors, ODbL.
"""

import argparse, csv, io, json, math, re, sys, time, urllib.parse, urllib.request, zipfile
from collections import Counter, defaultdict

OVERPASS = 'https://overpass-api.de/api/interpreter'
AGENT = 'Pendelaar-pipeline/0.1 (Belgian transit timetables)'
BE = 'area["ISO3166-1"="BE"][admin_level=2]->.be;'
QUERIES = [
    f"""[out:json][timeout:600];{BE}
(way["railway"="platform"](area.be);relation["railway"="platform"](area.be);
 way["public_transport"="platform"]["train"="yes"](area.be););out geom;""",
    f"""[out:json][timeout:900];{BE}
(node["railway"~"^(station|halt)$"](area.be);)->.st;
(way["railway"="platform_edge"](area.be);way["railway"="rail"](around.st:600););out geom;""",
]
R = 6371000
RADIUS = 700  # m from the station to its platforms


def overpass(q):
    for wait in (0, 30, 60, 120, 240):
        time.sleep(wait)
        req = urllib.request.Request(OVERPASS, urllib.parse.urlencode({'data': q}).encode(), {'User-Agent': AGENT})
        try:
            with urllib.request.urlopen(req, timeout=1200) as r:
                return json.load(r)['elements']
        except Exception as e:  # busy server: back off and try again
            print(f'overpass: {e}; retrying', file=sys.stderr)
    sys.exit('overpass: giving up')


def refs(s):
    return [x.strip().upper() for x in re.split(r'[;,/]|-|&', s or '') if x.strip()]


def near(seg, p):
    """Distance to a polyline, its unit direction there, and which side p lies on (+1 left)."""
    best = None
    for i in range(len(seg) - 1):
        (ax, ay), (bx, by) = seg[i], seg[i + 1]
        dx, dy = bx - ax, by - ay
        L2 = dx * dx + dy * dy
        if not L2:
            continue
        u = max(0, min(1, ((p[0] - ax) * dx + (p[1] - ay) * dy) / L2))
        qx, qy = ax + u * dx, ay + u * dy
        dist = math.hypot(p[0] - qx, p[1] - qy)
        if best is None or dist < best[0]:
            L = math.sqrt(L2)
            best = (dist, dx / L, dy / L, 1 if dx * (p[1] - qy) - dy * (p[0] - qx) > 0 else -1, qx, qy)
    return best


def dens(pts, step=4):
    out = []
    for i in range(len(pts) - 1):
        (ax, ay), (bx, by) = pts[i], pts[i + 1]
        n = max(1, int(math.hypot(bx - ax, by - ay) / step))
        out += [(ax + (bx - ax) * j / n, ay + (by - ay) * j / n) for j in range(n)]
    return out or pts


def layer(t):
    """A rail's level: its layer tag, else below ground in a tunnel and above on a bridge."""
    try:
        return int(t['layer'])
    except (KeyError, ValueError):
        return -1 if t.get('tunnel') not in (None, 'no') else 1 if t.get('bridge') not in (None, 'no') else 0


def aligned(h, b):
    """h's side, seen along b's direction."""
    return h[3] if h[1] * b[1] + h[2] * b[2] > 0 else -h[3]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--gtfs', default='.cache/nmbssncb.zip')
    ap.add_argument('--out', default="platform_sides.json")
    ap.add_argument('--cache', help='folder to keep the OSM downloads in, and reuse them from')
    a = ap.parse_args()

    with zipfile.ZipFile(a.gtfs) as z:
        rows = list(csv.DictReader(io.TextIOWrapper(z.open('stops.txt'), 'utf-8-sig')))
    stations = defaultdict(list)
    for r in rows:
        if r.get('location_type', '0') in ('', '0') and r.get('platform_code'):
            stations[r.get('parent_station') or r['stop_name']].append(r)

    def fetch(i):
        import os
        f = a.cache and os.path.join(a.cache, f'osm{i}.json')
        if f and os.path.exists(f):
            return json.load(open(f))['elements']
        els = overpass(QUERIES[i])
        if f:
            os.makedirs(a.cache, exist_ok=True)
            json.dump({'elements': els}, open(f, 'w'))
        return els

    A, B = fetch(0), fetch(1)
    rails, level = {}, {}
    for e in A + B:
        t = e.get('tags', {})
        if e['type'] == 'way' and t.get('railway') == 'rail' and 'geometry' in e and t.get('service') not in ('yard', 'spur'):
            rails[e['id']] = ((t.get('railway:track_ref') or '').strip().upper() or None, [(g['lon'], g['lat']) for g in e['geometry']])
            level[e['id']] = layer(t)
    plats = []
    for e in A:
        t = e.get('tags', {})
        if e['type'] == 'way' and 'geometry' in e:
            pts = [(g['lon'], g['lat']) for g in e['geometry']]
        elif e['type'] == 'relation':
            pts = [(g['lon'], g['lat']) for m in e.get('members', []) if m.get('role') == 'outer' for g in m.get('geometry', [])]
        else:
            continue
        r = refs(t.get('ref') or t.get('local_ref'))
        if pts and r and all(len(x) <= 3 for x in r):
            plats.append((r, pts))
    edges = [(refs(e['tags'].get('ref')), [(g['lon'], g['lat']) for g in e['geometry']]) for e in B if e['tags'].get('railway') == 'platform_edge' and 'geometry' in e]

    out, why = [], Counter()
    for ss in stations.values():
        lon0, lat0 = float(ss[0]['stop_lon']), float(ss[0]['stop_lat'])
        k = math.cos(math.radians(lat0))
        P = lambda lon, lat: (math.radians(lon - lon0) * R * k, math.radians(lat - lat0) * R)
        loc = lambda pts: [P(*q) for q in pts]
        ids = [i for i, (ref, pts) in rails.items() if any(abs(x) < 900 and abs(y) < 900 for x, y in loc(pts[:: max(1, len(pts) // 10)] + [pts[-1]]))]
        stacked = [(level[i], loc(rails[i][1])) for i in ids]
        rl = [(ref, loc(pts)) for ref, pts in rails.values() if any(abs(x) < 900 and abs(y) < 900 for x, y in loc(pts[:: max(1, len(pts) // 10)] + [pts[-1]]))]
        pl = [(r, loc(pts)) for r, pts in plats if math.hypot(*P(*pts[0])) < RADIUS]
        ed = [(r, loc(pts)) for r, pts in edges if math.hypot(*P(*pts[0])) < RADIUS]
        for s in ss:
            p = s['platform_code'].strip().upper()
            cands = [('edge', pts) for r, pts in ed if p in r] + [('single' if len(r) == 1 else 'island', pts) for r, pts in pl if p in r]
            verdicts, reason = [], 'no OSM platform with that number'
            for kind, pts in cands:
                mine = [t for ref, t in rl if ref == p] if kind == 'island' else None
                if kind == 'island' and not mine:
                    reason = 'island platform, track not numbered'
                    continue
                votes, dirs, other_side, far, at = Counter(), [], 0, 0, []
                for q in dens(pts):
                    hits = sorted((x for x in (near(t, q) for _, t in rl) if x and x[0] < 14), key=lambda x: x[0])
                    if not hits:
                        far += 1
                        continue
                    if mine is not None:
                        m = min((x for x in (near(t, q) for t in mine) if x), default=None, key=lambda x: x[0])
                        if not m or m[0] > 14 or hits[0][0] < m[0] - 0.5:
                            far += 1
                            continue
                        b = m
                    else:
                        b = hits[0]
                        if any(aligned(h, b) != b[3] and h[0] < 9 for h in hits[1:]):
                            other_side += 1
                    votes[b[3]] += 1
                    dirs.append((b[1], b[2]))
                    at.append((b[4], b[5]))
                tot = sum(votes.values())
                if tot < 4:
                    reason = 'platform not next to a track'
                    continue
                side, c = votes.most_common(1)[0]
                if c / tot < 0.97:
                    reason = 'platform crosses the track'
                    continue
                if other_side > tot * 0.1:
                    reason = 'rails on both sides'
                    continue
                if far > (tot + far) * 0.3:
                    reason = 'platform partly away from the track'
                    continue
                bx, by = dirs[0]
                sx = sy = 0
                for x, y in dirs:
                    if x * bx + y * by < 0:
                        x, y = -x, -y
                    sx += x
                    sy += y
                L = math.hypot(sx, sy)
                if L / len(dirs) < 0.92:
                    reason = 'track curves too much'
                    continue
                verdicts.append((side, sx / L, sy / L, sum(q[0] for q in at) / len(at), sum(q[1] for q in at) / len(at)))
            if not verdicts:
                why[reason] += 1
                continue
            s0, dx0, dy0 = verdicts[0][:3]
            # Tracks stacked on several levels (Antwerpen-Centraal): routes there may be matched
            # to the wrong level, so their direction cannot be trusted. Any rail on another level
            # running alongside within 30 m rules the platform out.
            here = (verdicts[0][3], verdicts[0][4])
            hits = sorted(((x, lv) for lv, t in stacked for x in [near(t, here)] if x and x[0] < 30), key=lambda h: h[0][0])
            if hits and any(lv != hits[0][1] and abs(x[1] * dx0 + x[2] * dy0) > 0.8 for x, lv in hits):
                why['tracks on several levels'] += 1
                continue
            if not all((v[0] if v[1] * dx0 + v[2] * dy0 > 0 else -v[0]) == s0 for v in verdicts):
                why['matching platforms disagree'] += 1
                continue
            why['ok'] += 1
            # The platform is on side s0 (+1 left) of a train going along (dx, dy), east/north metres.
            # And a point on that track beside the platform, to check a train really uses it.
            tx, ty = verdicts[0][3], verdicts[0][4]
            tlon, tlat = lon0 + math.degrees(tx / (R * k)), lat0 + math.degrees(ty / R)
            out.append({'x': float(s['stop_lon']), 'y': float(s['stop_lat']), 'p': p, 'dx': round(dx0, 4), 'dy': round(dy0, 4), 'side': s0, 'tx': round(tlon, 6), 'ty': round(tlat, 6)})

    out.sort(key=lambda o: (o['y'], o['x'], o['p']))
    json.dump({'source': 'OpenStreetMap contributors (ODbL)', 'built': time.strftime('%Y-%m-%d'), 'platforms': out}, open(a.out, 'w'), separators=(',', ':'))
    total = sum(why.values())
    for k, v in why.most_common():
        print(f'{v:5d} {v * 100 / total:5.1f}%  {k}', file=sys.stderr)
    print(f'{a.out}: {len(out)} platforms', file=sys.stderr)


if __name__ == '__main__':
    main()
