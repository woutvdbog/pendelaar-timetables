#!/usr/bin/env python3
"""Tests for tools/delta.py: python3 -m unittest discover -s tools"""

import os, shutil, sqlite3, sys, tempfile, unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import delta  # noqa: E402

SCHEMA = open(os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'schema.sql')).read()

# The content fingerprint of `tiny()`: the app's own (mobile/src/data/__tests__/delta.test.ts, and
# the native one) must come to this very value.
TINY_HASH = None  # set below, printed by `python3 tools/test_delta.py hash`


def tiny(path, extra_trip=False, late=0, renamed=False):
    db = sqlite3.connect(path)
    db.executescript(SCHEMA)
    db.executemany('INSERT INTO stops VALUES(?,?,?,?,?)', [(1, 'Gent-Sint-Pieters' if not renamed else 'Gent Sint-Pieters', 3.71, 51.036, '4'), (2, 'Brugge', 3.217, 51.197, ''), (3, 'Aalter', 3.45, 51.09, '')])
    db.execute("INSERT INTO routes VALUES('r1','IC','Brussel - Oostende',2,'0064ab')")
    db.execute("INSERT INTO calendar VALUES(1,20261201,20270131,'1111100')")
    db.execute('INSERT INTO exceptions VALUES(1,20261225,2)')
    db.execute("INSERT INTO shapes VALUES(1,'abc',NULL)")
    db.execute("INSERT INTO patterns VALUES(1,'r1','Oostende',1,'0')")
    db.executemany('INSERT INTO calls VALUES(?,?,?,?,?,?,?)', [(1, 1, 1, 0, 0, 1, 0), (1, 2, 3, 600 + late, 600 + late, 1, 1), (1, 3, 2, 1200 + late, 1200 + late, 0, 1)])
    # Two identical trips (the same train under two calendars): rows without a key, kept twice.
    db.executemany('INSERT INTO trips VALUES(?,?,?,?)', [(1, 1, 25200, 1529), (1, 1, 25200, 1529), (1, 1, 28800, None)] + ([(1, 1, 32400, None)] if extra_trip else []))
    db.execute("INSERT INTO aliases VALUES('GAND','Gent-Sint-Pieters')")
    db.execute('INSERT INTO metadata VALUES(?,?,?,?,?,?,?,?,?)', ('test', 1, 20261201, 20261228, None, 1, 3, 1, 3))
    db.commit()
    db.close()


class Delta(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.p = lambda n: os.path.join(self.dir, n)

    def tearDown(self):
        shutil.rmtree(self.dir)

    def roundtrip(self, old, new):
        d = delta.make(old, new)
        copy = self.p('copy.sqlite')
        shutil.copyfile(old, copy)
        out = self.p('d.delta.gz')
        delta.write(d, out)
        delta.apply(copy, delta.read(out))
        self.assertEqual(delta.content_hash(copy), delta.content_hash(new))
        return d

    def test_fingerprint_is_fixed(self):
        tiny(self.p('a.sqlite'))
        self.assertEqual(delta.content_hash(self.p('a.sqlite')), TINY_HASH)

    def test_changed_rows_only(self):
        tiny(self.p('a.sqlite'))
        tiny(self.p('b.sqlite'), extra_trip=True, late=60, renamed=True)
        d = self.roundtrip(self.p('a.sqlite'), self.p('b.sqlite'))
        by = {t['table']: t for t in d['tables']}
        self.assertEqual(set(by), {'calls', 'stops', 'trips'})
        self.assertEqual(len(by['calls']['del']), 2)  # by key: (pattern, seq)
        self.assertEqual(by['trips']['add'], [[1, 1, 32400, None]])

    def test_duplicate_rows_without_a_key(self):
        tiny(self.p('a.sqlite'))
        tiny(self.p('b.sqlite'))
        db = sqlite3.connect(self.p('b.sqlite'))
        db.execute('DELETE FROM trips WHERE rowid = (SELECT min(rowid) FROM trips WHERE num = 1529)')
        db.commit()
        db.close()
        d = self.roundtrip(self.p('a.sqlite'), self.p('b.sqlite'))
        t = d['tables'][0]
        # Every copy goes, and the one that stays comes back.
        self.assertEqual((t['gone'], t['add']), (2, [[1, 1, 25200, 1529]]))

    def test_nothing_changed(self):
        tiny(self.p('a.sqlite'))
        tiny(self.p('b.sqlite'))
        self.assertEqual(delta.make(self.p('a.sqlite'), self.p('b.sqlite'))['tables'], [])

    def test_new_table_means_whole_file(self):
        tiny(self.p('a.sqlite'))
        tiny(self.p('b.sqlite'))
        db = sqlite3.connect(self.p('b.sqlite'))
        db.execute('CREATE TABLE extra(x INT)')
        db.close()
        self.assertIsNone(delta.make(self.p('a.sqlite'), self.p('b.sqlite')))

    def test_wrong_base_is_known_by_its_fingerprint(self):
        # The phone checks the file it has against `from` before applying anything (sync.ts).
        tiny(self.p('a.sqlite'))
        tiny(self.p('b.sqlite'), late=60)
        tiny(self.p('other.sqlite'), late=30)
        self.assertNotEqual(delta.content_hash(self.p('other.sqlite')), delta.content_hash(self.p('a.sqlite')))

    def test_rows_missing_from_the_base_are_refused_and_nothing_stays(self):
        tiny(self.p('a.sqlite'))
        tiny(self.p('b.sqlite'), late=60)
        d = delta.make(self.p('a.sqlite'), self.p('b.sqlite'))
        tiny(self.p('other.sqlite'))
        db = sqlite3.connect(self.p('other.sqlite'))
        db.execute('DELETE FROM calls WHERE seq = 3')
        db.commit()
        db.close()
        before = delta.content_hash(self.p('other.sqlite'))
        with self.assertRaises(ValueError):
            delta.apply(self.p('other.sqlite'), d)
        self.assertEqual(delta.content_hash(self.p('other.sqlite')), before)

    def test_renumber_keeps_numbers_and_content(self):
        tiny(self.p('a.sqlite'))
        tiny(self.p('b.sqlite'), extra_trip=True)
        # The next build numbers everything differently.
        db = sqlite3.connect(self.p('b.sqlite'))
        for t, c, k in [('stops', 'id', 10), ('calls', 'stop', 10), ('patterns', 'id', 7), ('calls', 'pattern', 7), ('trips', 'pattern', 7),
                        ('shapes', 'id', 5), ('patterns', 'shape', 5), ('calendar', 'service', 3), ('trips', 'service', 3), ('exceptions', 'service', 3)]:
            db.execute(f'UPDATE {t} SET {c} = {c} + {k}')
        db.commit()
        db.close()
        kept = delta.renumber(self.p('a.sqlite'), self.p('b.sqlite'))
        self.assertEqual(kept, {'stops': (3, 3), 'shapes': (1, 1), 'patterns': (1, 1), 'services': (1, 1)})
        d = delta.make(self.p('a.sqlite'), self.p('b.sqlite'))
        self.assertEqual([(t['table'], t['add']) for t in d['tables']], [('trips', [[1, 1, 32400, None]])])


TINY_HASH = '44bf53aabb448851045f3856accc9fac390e76645b5237db622254192ad009a3'

if __name__ == '__main__':
    if sys.argv[1:] == ['hash']:
        d = tempfile.mkdtemp()
        tiny(os.path.join(d, 't.sqlite'))
        print(delta.content_hash(os.path.join(d, 't.sqlite')))
        shutil.rmtree(d)
    else:
        unittest.main()
