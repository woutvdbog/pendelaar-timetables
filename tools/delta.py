#!/usr/bin/env python3
"""Small timetable updates: what changed between two versions of an operator's file, as rows.

A phone that has yesterday's timetable doesn't need today's whole file (30 MB for De Lijn): only the
rows that changed (a few hundred kB). Three steps make that work, all here:

  renumber  A new build numbers its stops, lines (patterns), shapes and services afresh, so nearly
            every row looks changed. The new file gets the previous version's numbers instead, for
            everything that is the same; only what is new gets new numbers. Content is untouched.
  make      The rows to remove and to add, per table, to turn the old file into the new one.
  apply     Does that to a copy of the old file. The app does the same (mobile/src/data/delta.ts),
            then checks the result against the new version's content fingerprint.

The content fingerprint (`content_hash`) is of the rows, not of the file's bytes: a file brought up
to date on the phone holds exactly the same rows as the published file, but SQLite lays them out on
disk its own way. The app computes it natively (mobile/modules/timetable-check); keep all three in step.

    delta.py renumber --prev OLD.sqlite --new NEW.sqlite     rewrites NEW in place
    delta.py make --old OLD.sqlite --new NEW.sqlite --out X.delta.gz
    delta.py apply --db COPY.sqlite --delta X.delta.gz       (to test)
    delta.py hash FILE.sqlite
"""

import argparse, collections, gzip, hashlib, json, os, shutil, sqlite3, struct, sys

FORMAT = 1
# Rows per statement when applying: well under SQLite's limit on bound values.
BATCH = 100


# --- The content fingerprint ---------------------------------------------------------------------

# SQLite's own tables that are content all the same: the statistics its query planner goes by
# (PRAGMA optimize writes them), so a file brought up to date plans its queries as the published one.
STATS = "'sqlite_stat1','sqlite_stat4'"
OWN = f"(name NOT LIKE 'sqlite\\_%' ESCAPE '\\' OR name IN ({STATS}))"


def tables(db):
    """Every table of the file, by name. Indexes aren't content: SQLite derives them from the rows."""
    return [r[0] for r in db.execute(f"SELECT name FROM sqlite_master WHERE type='table' AND {OWN} ORDER BY name")]


def columns(db, t):
    return [r[1] for r in db.execute(f'PRAGMA table_info("{t}")')]


def content_hash(path):
    """SHA-256 of every row of every table, in a fixed order and encoding (kept the same in Swift):
    per table (by name) 'T', its name, 'C', its column names, then per row (ORDER BY every column)
    'R' and each value: 0 null, 1 + int64, 2 + float64 (both little-endian), 3 + text, 4 + blob
    (text and blob as uint32 length + bytes, text in UTF-8). Names as uint32 length + UTF-8."""
    db = sqlite3.connect(f'file:{path}?mode=ro', uri=True)
    h = hashlib.sha256()
    name = lambda s: struct.pack('<I', len(s.encode())) + s.encode()
    for t in tables(db):
        cols = columns(db, t)
        h.update(b'T' + name(t) + b'C' + struct.pack('<I', len(cols)) + b''.join(name(c) for c in cols))
        order = ','.join(str(i + 1) for i in range(len(cols)))
        for row in db.execute(f'SELECT * FROM "{t}" ORDER BY {order}'):
            out = [b'R']
            for v in row:
                if v is None:
                    out.append(b'\0')
                elif isinstance(v, int):
                    out.append(b'\1' + struct.pack('<q', v))
                elif isinstance(v, float):
                    out.append(b'\2' + struct.pack('<d', v))
                elif isinstance(v, str):
                    b = v.encode()
                    out.append(b'\3' + struct.pack('<I', len(b)) + b)
                else:
                    out.append(b'\4' + struct.pack('<I', len(v)) + bytes(v))
            h.update(b''.join(out))
    db.close()
    return h.hexdigest()


# --- Stable numbers ------------------------------------------------------------------------------

def _match(old, new, start):
    """New ids → old ids for equal content (each old id once, in id order); the rest numbered on from `start`."""
    free = {}
    for i in sorted(old):
        free.setdefault(old[i], []).append(i)
    m, nxt = {}, start
    for i in sorted(new):
        f = free.get(new[i])
        if f:
            m[i] = f.pop(0)
        else:
            m[i] = nxt
            nxt += 1
    return m


def _read(db):
    has = set(tables(db))
    stops = {r[0]: tuple(r[1:]) for r in db.execute('SELECT * FROM stops')}
    shapes = {r[0]: tuple(r[1:]) for r in db.execute('SELECT * FROM shapes')}
    calls = collections.defaultdict(list)
    for r in db.execute('SELECT pattern,seq,stop,dep,arr,board,alight FROM calls ORDER BY pattern,seq'):
        calls[r[0]].append(r[1:])
    patterns = {r[0]: tuple(r[1:]) for r in db.execute('SELECT id,route,head,shape,direction FROM patterns')}
    trips = list(db.execute('SELECT pattern,service,start FROM trips'))
    services = {r[0] for r in db.execute('SELECT service FROM calendar')}
    return has, stops, shapes, calls, patterns, trips, services


def renumber(prev_path, new_path):
    """Gives `new_path` the previous version's numbers wherever its content is the same: stops (same
    name, place and platform), lines (same route, heading, direction, shape and calls), their shapes,
    and services (the old one with the most trips in common). Rewrites the file in place. Returns
    how many of each kept their number, for the log."""
    o = sqlite3.connect(f'file:{prev_path}?mode=ro', uri=True)
    n = sqlite3.connect(new_path)
    ohas, ost, osh, ocl, opa, otr, osv = _read(o)
    nhas, nst, nsh, ncl, npa, ntr, nsv = _read(n)
    o.close()
    top = lambda d: max(list(d) + [0]) + 1

    stop = _match(ost, nst, top(ost))
    # A line by everything about it, its stops and shape by content (their numbers differ yet).
    sig = lambda pa, cl, st, sh: {p: (r, h, sh.get(s) if s is not None else None, d, tuple((c[0], st[c[1]]) + c[2:] for c in cl.get(p, ())))
                                  for p, (r, h, s, d) in pa.items()}
    osig, nsig = sig(opa, ocl, ost, osh), sig(npa, ncl, nst, nsh)
    pattern = _match(osig, nsig, top(opa))
    # A shape is the one its line had: of identical shapes, the same copy; then any equal one; else new.
    shape, taken = {}, set()
    for p, (_, _, s, _) in sorted(npa.items()):
        q = pattern[p]
        if s is None or s in shape or q not in opa or opa[q][2] is None:
            continue
        os_ = opa[q][2]
        if osh.get(os_) == nsh[s] and os_ not in taken:
            shape[s] = os_
            taken.add(os_)
    rest = _match({i: v for i, v in osh.items() if i not in taken}, {i: v for i, v in nsh.items() if i not in shape}, top(osh))
    shape.update(rest)
    # A service by what it runs: the old one sharing the most trips, largest overlaps first.
    runs = lambda tr, sg: collections.Counter((s, (sg[p], st)) for p, s, st in tr)
    owner = collections.defaultdict(set)
    for (s, x) in runs(otr, osig):
        owner[x].add(s)
    overlap = collections.Counter()
    for (s, x), k in runs(ntr, nsig).items():
        for os_ in owner.get(x, ()):
            overlap[(s, os_)] += k
    service, used = {}, set()
    for (s, os_), k in sorted(overlap.items(), key=lambda kv: (-kv[1], kv[0])):
        if s not in service and os_ not in used:
            service[s] = os_
            used.add(os_)
    nxt = top({s: 0 for s in osv})
    for s in sorted(nsv):
        if s not in service:
            service[s] = nxt
            nxt += 1

    # Each id column and the numbering it follows. Twice: first to minus the new number, then
    # flipped, so no row ever takes a number another row still has.
    refs = [('stops', 'id', stop), ('calls', 'stop', stop), ('stations', 'stop', stop), ('changes', 'from_stop', stop), ('changes', 'to_stop', stop),
            ('shapes', 'id', shape), ('patterns', 'shape', shape),
            ('patterns', 'id', pattern), ('calls', 'pattern', pattern), ('trips', 'pattern', pattern), ('exits', 'pattern', pattern),
            ('calendar', 'service', service), ('exceptions', 'service', service), ('trips', 'service', service)]
    n.execute('BEGIN')
    for kind, m in (('stop', stop), ('shape', shape), ('pattern', pattern), ('service', service)):
        n.execute(f'CREATE TEMP TABLE map_{kind}(a INTEGER PRIMARY KEY, b INT)')
        n.executemany(f'INSERT INTO map_{kind} VALUES(?,?)', m.items())
    kinds = {id(stop): 'stop', id(shape): 'shape', id(pattern): 'pattern', id(service): 'service'}
    # Every number in use must have its new one: else the file is left as built (no small update then).
    for t, c, m in refs:
        if t in nhas and c in columns(n, t):
            k = kinds[id(m)]
            miss = n.execute(f'SELECT count(*) FROM "{t}" WHERE "{c}" IS NOT NULL AND "{c}" NOT IN (SELECT a FROM map_{k})').fetchone()[0]
            if miss:
                n.execute('ROLLBACK')
                n.close()
                raise ValueError(f'{t}.{c}: {miss} numbers without a match')
    for t, c, m in refs:
        if t in nhas and c in columns(n, t):
            n.execute(f'UPDATE "{t}" SET "{c}" = -(SELECT b FROM map_{kinds[id(m)]} WHERE a = "{c}") WHERE "{c}" IS NOT NULL')
    for t, c, m in refs:
        if t in nhas and c in columns(n, t):
            n.execute(f'UPDATE "{t}" SET "{c}" = -"{c}" WHERE "{c}" IS NOT NULL')
    n.execute('COMMIT')
    n.execute('VACUUM')
    n.close()
    same = lambda m, old: sum(1 for k, v in m.items() if v in old)
    return {'stops': (same(stop, ost), len(nst)), 'shapes': (same(shape, osh), len(nsh)), 'patterns': (sum(1 for k, v in pattern.items() if osig.get(v) == nsig[k]), len(npa)),
            'services': (same(service, osv), len(nsv))}


# --- Make and apply ------------------------------------------------------------------------------

def schema(db):
    return sorted(db.execute(f"SELECT type,name,tbl_name,ifnull(sql,'') FROM sqlite_master WHERE {OWN}")) + [db.execute('PRAGMA user_version').fetchone()]


def key_of(db, t):
    """The columns that pick out one row: the primary key; none (every column) for a table without one."""
    pk = sorted((r[5], r[1]) for r in db.execute(f'PRAGMA table_info("{t}")') if r[5] > 0)
    return [c for _, c in pk]


def make(old_path, new_path):
    """The rows to remove and add, per table, turning OLD into NEW; None when their tables differ
    (a new table or column): the phone then downloads the whole file. Removed rows are given by their
    primary key; in a table without one by all their values, every row with them going (`gone` says
    how many), and the ones that stay added back."""
    db = sqlite3.connect(f'file:{old_path}?mode=ro', uri=True)
    db.execute(f"ATTACH 'file:{new_path}?mode=ro' AS n")
    nw = sqlite3.connect(f'file:{new_path}?mode=ro', uri=True)
    if schema(db) != schema(nw):
        return None
    nw.close()
    out = []
    for t in tables(db):
        cols = columns(db, t)
        cl = ','.join(f'"{c}"' for c in cols)
        key = key_of(db, t)
        have = collections.Counter(db.execute(f'SELECT {cl} FROM main."{t}"'))
        want = collections.Counter(db.execute(f'SELECT {cl} FROM n."{t}"'))
        if key:
            at = [cols.index(c) for c in key]
            k = lambda r: tuple(r[i] for i in at)
            keep = set(k(r) for r in want)
            dels = sorted(k(r) for r in have if r not in want or k(r) not in keep)
            dels = sorted(set(dels), key=_order)
            adds = sorted((r for r in want if r not in have), key=_order)
            gone = len(dels)
        else:
            changed = set(r for r in set(have) | set(want) if have[r] != want[r])
            dels = sorted((r for r in changed if have[r]), key=_order)
            gone = sum(have[r] for r in dels)
            adds = sorted((r for r in changed for _ in range(want[r])), key=_order)
        if dels or adds:
            # Binary values (none in these files) don't go in JSON: the whole file then.
            if any(isinstance(v, (bytes, memoryview)) for r in adds + dels for v in r):
                return None
            out.append({'table': t, 'cols': cols, 'key': key, 'del': [list(r) for r in dels], 'gone': gone, 'add': [list(r) for r in adds]})
    db.close()
    return {'format': FORMAT, 'tables': out}


def _order(r):
    return tuple((v is None, '' if v is None else (0, v) if not isinstance(v, str) else (1, v)) for v in r)


def apply(path, delta):
    """As the app does it (mobile/src/data/delta.ts), in one transaction: every removal first, then
    every addition. A removal that doesn't find what it should is an error: the file isn't the version
    the delta is from."""
    if delta.get('format') != FORMAT:
        raise ValueError(f'delta format {delta.get("format")}')
    db = sqlite3.connect(path, isolation_level=None)
    try:
        db.execute('BEGIN')
        for t in delta['tables']:
            name, cols, key = t['table'], t['cols'], t['key']
            if not t['del']:
                continue
            by = key or cols
            db.execute('CREATE TEMP TABLE gone(' + ','.join(f'"{c}"' for c in by) + ')')
            for i in range(0, len(t['del']), BATCH):
                part = t['del'][i:i + BATCH]
                db.execute('INSERT INTO gone VALUES ' + ','.join('(' + ','.join('?' * len(by)) + ')' for _ in part), [v for r in part for v in r])
            n = db.execute(remove_sql(name, key, by)).rowcount
            db.execute('DROP TABLE gone')
            if n != t['gone']:
                raise ValueError(f'{name}: removed {n} rows, expected {t["gone"]}')
        for t in delta['tables']:
            name, cols = t['table'], t['cols']
            for i in range(0, len(t['add']), BATCH):
                part = t['add'][i:i + BATCH]
                db.execute(f'INSERT INTO "{name}"(' + ','.join(f'"{c}"' for c in cols) + ') VALUES ' + ','.join('(' + ','.join('?' * len(cols)) + ')' for _ in part),
                           [v for r in part for v in r])
        db.execute('COMMIT')
    except Exception:
        db.execute('ROLLBACK')
        raise
    finally:
        db.close()


def remove_sql(name, key, by):
    """Removes the rows listed in temp table `gone`, looking each one up (not scanning the table for
    each): by its primary key, or, in a table without one, every row with all those values."""
    if key:
        cl = ','.join(f'"{c}"' for c in key)
        return f'DELETE FROM "{name}" WHERE ({cl}) IN (SELECT {cl} FROM gone)'
    on = ' AND '.join(f'"{name}"."{c}" IS gone."{c}"' for c in by)
    return f'DELETE FROM "{name}" WHERE rowid IN (SELECT "{name}".rowid FROM gone CROSS JOIN "{name}" ON {on})'


def write(delta, path):
    raw = json.dumps(delta, separators=(',', ':'), ensure_ascii=False, allow_nan=False).encode()
    with gzip.GzipFile(path, 'wb', compresslevel=9, mtime=0) as f:
        f.write(raw)


def read(path):
    with gzip.open(path, 'rb') as f:
        return json.loads(f.read())


def checked(old_path, new_path, out_path, work):
    """Makes the delta OLD → NEW and proves it: applied to a copy of OLD, the content is NEW's.
    Returns (content hash of OLD, of NEW) when it holds, None when there is no delta to make."""
    d = make(old_path, new_path)
    if d is None:
        return None
    write(d, out_path)
    copy = os.path.join(work, 'proof.sqlite')
    shutil.copyfile(old_path, copy)
    apply(copy, read(out_path))
    want = content_hash(new_path)
    got = content_hash(copy)
    os.remove(copy)
    if got != want:
        raise ValueError(f'{out_path}: applied, the content is {got[:12]}, not {want[:12]}')
    return content_hash(old_path), want


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('step', choices=['renumber', 'make', 'apply', 'hash'])
    ap.add_argument('file', nargs='?')
    ap.add_argument('--prev')
    ap.add_argument('--new')
    ap.add_argument('--old')
    ap.add_argument('--out')
    ap.add_argument('--db')
    ap.add_argument('--delta')
    a = ap.parse_args()
    if a.step == 'renumber':
        for k, (same, of) in renumber(a.prev, a.new).items():
            print(f'{k}: {same} of {of} kept their number', file=sys.stderr)
    elif a.step == 'make':
        d = make(a.old, a.new)
        if d is None:
            sys.exit('the tables differ: no delta')
        write(d, a.out)
        print(f'{a.out}: {os.path.getsize(a.out)} bytes, ' + ', '.join(f"{t['table']} -{len(t['del'])} +{len(t['add'])}" for t in d['tables']), file=sys.stderr)
    elif a.step == 'apply':
        apply(a.db, read(a.delta))
    else:
        print(content_hash(a.file))


if __name__ == '__main__':
    main()
