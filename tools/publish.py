#!/usr/bin/env python3
"""Decides what the daily job rebuilds, and merges new and kept files into one release.

Phones download an operator again whenever its file changes, so an operator is only rebuilt
when its timetable changed at the source, its exit sides changed, or its days are running out
while the operator's own timetable runs longer.

    publish.py plan  --prev prev --cache .cache --today 2026-12-14
        prints the operators to rebuild, space-separated (all of them on the first run)
    publish.py merge --prev prev --new dist --out out
        writes out/manifest.json and the files it names: new files for rebuilt operators,
        the previous release's files for the rest

File names carry the first characters of their SHA-256, so a phone that read the previous
manifest can still finish its download while the release is being updated.
"""

import argparse, datetime, hashlib, json, os, shutil, sys

OPERATORS = ['delijn', 'nmbssncb', 'stibmivb', 'tec', 'border']
# Across the border: cut from these feeds, .cache/border-<id>.zip, in src/border.rs's order.
BORDER = 'border'
BORDER_SOURCES = ['de-nv', 'de-rv', 'lu', 'ilevia', 'fluo', 'stibus', 'transvilles', 'tgl']
SIDES_FOR = 'nmbssncb'  # the operator whose file includes the exit sides
EXTRA_FOR = 'nmbssncb'  # the operator whose file includes the ICE and Eurostar (intl.zip, from gtfs.de)
REFRESH_DAYS = 14  # rebuild when fewer days than this are left


def sha256(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for chunk in iter(lambda: f.read(1 << 20), b''):
            h.update(chunk)
    return h.hexdigest()


def sides_sha():
    """Of the exit sides themselves, not of the date they were fetched."""
    with open('platform_sides.json') as f:
        platforms = json.load(f)['platforms']
    return hashlib.sha256(json.dumps(platforms, sort_keys=True).encode()).hexdigest()


def extra_changed(entry, cache):
    """gtfs.de's feed changed since the file was built, or it came in for the first time. Not when
    the download failed tonight: then the file keeps the trains it has."""
    path = os.path.join(cache, 'intl.zip')
    if not os.path.exists(path):
        return False
    return (entry.get('extra') or {}).get('sha256') != sha256(path)


def border_sha(cache):
    """Of all the feeds across the border together, as src/border.rs's sources_sha(); None when one
    did not come in tonight: the file is not rebuilt with a source missing."""
    lines = ''
    for s in BORDER_SOURCES:
        path = os.path.join(cache, f'border-{s}.zip')
        if not os.path.exists(path):
            return None
        lines += f'{s}:{sha256(path)}\n'
    return hashlib.sha256(lines.encode()).hexdigest()


def source_sha(op, cache):
    if op == BORDER:
        return border_sha(cache)
    return sha256(os.path.join(cache, f'{op}.zip'))


def load(path):
    try:
        with open(path) as f:
            return json.load(f)
    except FileNotFoundError:
        return None


def plan(a):
    prev = load(os.path.join(a.prev, 'manifest.json'))
    today = datetime.date.fromisoformat(a.today)
    entries = {e['id']: e for e in (prev or {}).get('operators', [])}
    rebuild = []
    for op in OPERATORS:
        e = entries.get(op)
        why = None
        if op == BORDER and border_sha(a.cache) is None:
            print(f'{op}: a source did not come in, {"kept" if e else "not published yet"}', file=sys.stderr)
            continue
        if not e:
            why = 'not published yet'
        elif e.get('format') != 2:
            why = 'old format'
        elif e['source'].get('sha256') != source_sha(op, a.cache):
            why = 'new timetable at the source'
        elif op == SIDES_FOR and e.get('platformSides') != sides_sha():
            why = 'exit sides changed'
        elif op == EXTRA_FOR and extra_changed(e, a.cache):
            why = 'new ICE and Eurostar timetable'
        else:
            end = datetime.date.fromisoformat((e.get('window') or prev['window'])['end'])
            left = (end - today).days + 1
            # Days the operator's own timetable has beyond ours; a rebuild can't add any when it has none.
            last = e['source'].get('lastDay')
            more = last is None or datetime.date.fromisoformat(last) > end
            if left < REFRESH_DAYS and more:
                why = f'{left} days left'
        print(f'{op}: {why or "unchanged, kept"}', file=sys.stderr)
        if why:
            rebuild.append(op)
    print(' '.join(rebuild))


def merge(a):
    prev = load(os.path.join(a.prev, 'manifest.json')) or {'operators': []}
    new = load(os.path.join(a.new, 'manifest.json')) or {'operators': [], 'window': None}
    os.makedirs(a.out, exist_ok=True)
    built = {e['id']: e for e in new['operators']}
    kept = {e['id']: e for e in prev['operators']}
    entries = []
    for op in OPERATORS:
        if op in built:
            e = dict(built[op])
            e.setdefault('window', new['window'])
            name = f"{op}-{e['sha256'][:12]}.sqlite.gz"
            shutil.copyfile(os.path.join(a.new, e['file']), os.path.join(a.out, name))
            e['file'] = name
            if op == SIDES_FOR:
                e['platformSides'] = sides_sha()
        elif op in kept:
            e = dict(kept[op])
            e.setdefault('window', prev['window'])
            shutil.copyfile(os.path.join(a.prev, e['file']), os.path.join(a.out, e['file']))
        elif op == BORDER:
            print(f'{op}: neither built nor in the previous release, left out', file=sys.stderr)
            continue
        else:
            sys.exit(f'{op}: neither built nor in the previous release')
        if sha256(os.path.join(a.out, e['file'])) != e['sha256']:
            sys.exit(f'{op}: {e["file"]} does not match its SHA-256')
        entries.append(e)
    manifest = {
        'version': 1,
        'built': datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ'),
        # Overall: the days every operator covers.
        'window': {'start': max(e['window']['start'] for e in entries), 'end': min(e['window']['end'] for e in entries)},
        'totalBytes': sum(e['bytes'] for e in entries),
        'operators': entries,
    }
    with open(os.path.join(a.out, 'manifest.json'), 'w') as f:
        json.dump(manifest, f, indent=2)
    for e in entries:
        print(f"{e['id']}: {e['file']} {e['bytes'] / 1e6:.1f} MB, {e['window']['start']} to {e['window']['end']}", file=sys.stderr)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('step', choices=['plan', 'merge'])
    ap.add_argument('--prev', default='prev')
    ap.add_argument('--cache', default='.cache')
    ap.add_argument('--new', default='dist')
    ap.add_argument('--out', default='out')
    ap.add_argument('--today', default=datetime.date.today().isoformat())
    a = ap.parse_args()
    plan(a) if a.step == 'plan' else merge(a)


if __name__ == '__main__':
    main()
