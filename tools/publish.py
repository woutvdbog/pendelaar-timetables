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

A rebuilt operator also gets small updates (tools/delta.py): its new file takes the previous
version's numbers for whatever is unchanged, and the rows that changed are published as a delta
from the previous version. Its entry lists the latest deltas (`deltas`, newest first), so a phone a
few versions behind applies them one after another instead of downloading the whole file, and the
new file's content fingerprint (`content`), which the phone checks the result against.
"""

import argparse, datetime, gzip, hashlib, json, os, shutil, sys

# Run with -I (isolated), which leaves this folder off the import path.
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import delta as rows  # noqa: E402

OPERATORS = ['delijn', 'nmbssncb', 'stibmivb', 'tec', 'border']
# Across the border: cut from these feeds, .cache/border-<id>.zip, in src/border.rs's order.
BORDER = 'border'
BORDER_SOURCES = ['de-nv', 'de-rv', 'lu', 'ilevia', 'fluo', 'stibus', 'transvilles', 'tgl']
SIDES_FOR = 'nmbssncb'  # the operator whose file includes the exit sides
EXTRA_FOR = 'nmbssncb'  # the operator whose file includes the ICE and Eurostar (intl.zip, from gtfs.de)
REFRESH_DAYS = 14  # rebuild when fewer days than this are left
DELTAS = 10  # deltas kept per operator: a phone further behind downloads the whole file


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


def gz(src, dst):
    """gzip without a time in the header: the same file gives the same bytes."""
    with open(src, 'rb') as f, open(dst, 'wb') as raw, gzip.GzipFile(fileobj=raw, mode='wb', compresslevel=9, mtime=0, filename='') as out:
        shutil.copyfileobj(f, out, 1 << 20)


def ungz(src, dst):
    with gzip.open(src, 'rb') as f, open(dst, 'wb') as out:
        shutil.copyfileobj(f, out, 1 << 20)


def small_updates(op, e, old, prev_dir, new_dir, out_dir):
    """For rebuilt operator `op` (entry `e`, its new file in `new_dir`) with a previous version `old`:
    the new file numbered as the previous one, a delta from it, and the deltas before it that still
    lead here. Updates `e` (its file, sizes and checksums change with the numbers). Anything going
    wrong leaves the file as built, without deltas: phones then download it whole, as before."""
    db = os.path.join(new_dir, f'{op}.sqlite')
    work = os.path.join(new_dir, 'delta-work')
    os.makedirs(work, exist_ok=True)
    before = os.path.join(work, f'{op}-prev.sqlite')
    try:
        ungz(os.path.join(prev_dir, old['file']), before)
        if sha256(before) != old['sqliteSha256']:
            raise ValueError('the previous file does not match its SHA-256')
        kept = rows.renumber(before, db)
        print(f'{op}: numbers kept: ' + ', '.join(f'{k} {s}/{n}' for k, (s, n) in kept.items()), file=sys.stderr)
        packed = os.path.join(new_dir, e['file'])
        gz(db, packed)
        e.update(bytes=os.path.getsize(packed), sha256=sha256(packed), sqliteBytes=os.path.getsize(db), sqliteSha256=sha256(db))
        tmp = os.path.join(work, f'{op}.delta.gz')
        proof = rows.checked(before, db, tmp, work)
        if proof is None:
            print(f'{op}: tables changed, no delta: phones download the file whole', file=sys.stderr)
            e['content'] = rows.content_hash(db)
            return
        frm, to = proof
        name = f"{op}-{old['sha256'][:12]}-{e['sha256'][:12]}.delta.gz"
        shutil.copyfile(tmp, os.path.join(out_dir, name))
        d = {'fromSha256': old['sha256'], 'toSha256': e['sha256'], 'from': frm, 'to': to, 'file': name, 'bytes': os.path.getsize(tmp), 'sha256': sha256(tmp)}
        # The deltas that led to the previous version still lead here, through this one.
        chain = [x for x in old.get('deltas', []) if old.get('content') == frm and os.path.exists(os.path.join(prev_dir, x['file']))]
        for x in chain[:DELTAS - 1]:
            shutil.copyfile(os.path.join(prev_dir, x['file']), os.path.join(out_dir, x['file']))
        e['content'] = to
        e['deltas'] = [d] + chain[:DELTAS - 1]
        print(f"{op}: delta {d['bytes'] / 1e3:.0f} kB instead of {e['bytes'] / 1e6:.1f} MB; {len(e['deltas'])} kept", file=sys.stderr)
    except Exception as ex:  # noqa: BLE001 - any failure: the file as built, whole
        print(f'{op}: no small update ({ex}); phones download the file whole', file=sys.stderr)
        e.pop('deltas', None)
        e.pop('content', None)
    finally:
        shutil.rmtree(work, ignore_errors=True)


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
            if op in kept and kept[op].get('format') == e.get('format') and os.path.exists(os.path.join(a.new, f'{op}.sqlite')):
                small_updates(op, e, kept[op], a.prev, a.new, a.out)
            name = f"{op}-{e['sha256'][:12]}.sqlite.gz"
            shutil.copyfile(os.path.join(a.new, e['file']), os.path.join(a.out, name))
            e['file'] = name
            if op == SIDES_FOR:
                e['platformSides'] = sides_sha()
        elif op in kept:
            e = dict(kept[op])
            e.setdefault('window', prev['window'])
            shutil.copyfile(os.path.join(a.prev, e['file']), os.path.join(a.out, e['file']))
            # Its deltas go on as they were; one missing ends the list there.
            have = []
            for x in e.get('deltas', []):
                if not os.path.exists(os.path.join(a.prev, x['file'])):
                    break
                shutil.copyfile(os.path.join(a.prev, x['file']), os.path.join(a.out, x['file']))
                have.append(x)
            if 'deltas' in e:
                e['deltas'] = have
        elif op == BORDER:
            print(f'{op}: neither built nor in the previous release, left out', file=sys.stderr)
            continue
        else:
            sys.exit(f'{op}: neither built nor in the previous release')
        if sha256(os.path.join(a.out, e['file'])) != e['sha256']:
            sys.exit(f'{op}: {e["file"]} does not match its SHA-256')
        for x in e.get('deltas', []):
            if sha256(os.path.join(a.out, x['file'])) != x['sha256']:
                sys.exit(f'{op}: {x["file"]} does not match its SHA-256')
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
