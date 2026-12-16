#!/usr/bin/env python3
"""Adds the rail track just across Belgium's borders to rail.bin.

rail.bin holds the OSM rail network of Belgium only, so NMBS trains that run on abroad (Lille,
Luxembourg, Roosendaal-Rotterdam, Maastricht-Heerlen, Aachen-Cologne, Paris) had no track there:
the pipeline left those stretches as gaps and the app's map line stopped at the border.

This fetches the main-line track (railway=rail without a service tag: no sidings, yards or
crossovers) in the areas NMBS trains reach, from Overpass, and appends every way that isn't
already in rail.bin. Far corridors (Paris, the Rhine) take only usage=main, to stay small.

rail.bin format (read by tracks.rs): per way, an i32 count n, then n pairs of i32 (lon, lat) * 1e7,
all little-endian. Ways join where they share a coordinate, so new track meets the Belgian track at
the OSM nodes both use.

Usage: python3 -I tools/rail_border.py ../rail.bin [--cache .cache/rail-border]
Data © OpenStreetMap contributors, ODbL.
"""

import argparse, json, os, struct, sys, time, urllib.parse, urllib.request

OVERPASS = 'https://overpass-api.de/api/interpreter'
AGENT = 'Pendelaar-pipeline/0.1 (Belgian transit timetables)'

# (name, south, west, north, east, main lines only)
AREAS = [
    ('lille', 50.50, 2.90, 50.80, 3.40, False),  # Mouscron-Tourcoing-Roubaix-Lille, Tournai-Baisieux-Ascq-Lille
    ('maubeuge', 50.10, 3.70, 50.40, 4.25, False),  # Quévy/Erquelinnes-Maubeuge-Aulnoye
    ('paris', 48.84, 2.30, 50.15, 4.00, True),  # Aulnoye-Saint-Quentin-Paris Nord
    ('luxembourg', 49.40, 5.70, 50.20, 6.55, False),  # Gouvy/Sterpenich/Athus-Luxembourg
    ('netherlands', 50.75, 4.30, 51.95, 6.15, False),  # Essen/Meer-Roosendaal-Breda-Rotterdam, Visé-Maastricht-Heerlen
    ('aachen', 50.60, 5.95, 50.95, 6.25, False),  # Hergenrath-Aachen-Herzogenrath
    ('rhine', 50.30, 6.10, 51.00, 7.70, True),  # Aachen-Cologne-Bonn-Koblenz
]


def overpass(q):
    for wait in (0, 30, 60, 120, 240):
        time.sleep(wait)
        req = urllib.request.Request(OVERPASS, urllib.parse.urlencode({'data': q}).encode(), {'User-Agent': AGENT})
        try:
            with urllib.request.urlopen(req, timeout=600) as r:
                return json.load(r)['elements']
        except Exception as e:  # busy server: back off and try again
            print(f'overpass: {e}; retrying', file=sys.stderr)
    sys.exit('overpass: giving up')


def ways(area, cache):
    name, s, w, n, e, main = area
    path = os.path.join(cache, f'{name}.json')
    if os.path.exists(path):
        return json.load(open(path))
    usage = '["usage"="main"]' if main else ''
    els = overpass(f'[out:json][timeout:300];way["railway"="rail"][!"service"]{usage}({s},{w},{n},{e});out geom;')
    json.dump(els, open(path, 'w'))
    time.sleep(5)
    return els


def read(path):
    data = open(path, 'rb').read()
    vals = struct.unpack(f'<{len(data) // 4}i', data)
    out, i = [], 0
    while i < len(vals):
        k = vals[i]
        out.append([(vals[i + 1 + 2 * j], vals[i + 2 + 2 * j]) for j in range(k)])
        i += 1 + 2 * k
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('rail')
    ap.add_argument('--cache', default='.cache/rail-border')
    a = ap.parse_args()
    os.makedirs(a.cache, exist_ok=True)
    old = read(a.rail)
    known = {p for way in old for p in way}
    have = {tuple(way) for way in old}
    added = []
    for area in AREAS:
        n = 0
        for el in ways(area, a.cache):
            pts = [(round(g['lon'] * 1e7), round(g['lat'] * 1e7)) for g in el.get('geometry') or []]
            # Already in rail.bin (Belgian track inside the area), or this way taken from another area.
            if len(pts) < 2 or all(p in known for p in pts) or tuple(pts) in have:
                continue
            have.add(tuple(pts))
            added.append(pts)
            n += 1
        print(f'{area[0]}: {n} ways added', file=sys.stderr)
    with open(a.rail, 'ab') as f:
        for pts in added:
            f.write(struct.pack('<i', len(pts)))
            f.write(struct.pack(f'<{2 * len(pts)}i', *[v for p in pts for v in p]))
    print(f'{len(old)} ways before, {len(old) + len(added)} after', file=sys.stderr)


if __name__ == '__main__':
    main()
