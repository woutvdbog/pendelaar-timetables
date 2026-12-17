# Pendelaar timetables

Compact timetables for the Pendelaar app: every scheduled
departure of De Lijn, NMBS/SNCB, MIVB/STIB and TEC for the coming four weeks, as one small
SQLite file per operator. GitHub Actions builds them every night and publishes them as the
[`data-latest`](../../releases/tag/data-latest) release, which the app downloads.

## What runs

| Workflow | When | What |
| --- | --- | --- |
| [`data`](.github/workflows/data.yml) | every night | Downloads the four GTFS feeds and rebuilds an operator only when its timetable or exit sides changed, or fewer than 14 of its 28 days are left. Unchanged operators keep their file, so phones don't download them again. |
| [`exit-sides`](.github/workflows/exit-sides.yml) | the 1st of each month | Derives from OpenStreetMap which side of the train each NMBS platform is on, and commits [`platform_sides.json`](platform_sides.json) when it changed. |

Both can also be started by hand from the Actions tab (`data` can rebuild everything).

## Files

- `manifest.json`: per operator the file name, size, SHA-256, days covered and source.
  A copy of the last published one is kept in this repository.
- `<operator>-<sha>.sqlite.gz`: the timetable. The name changes with the content, so a
  phone that is still downloading the previous file can finish.
- `<operator>-<from>-<to>.delta.gz`: a small update, the rows that changed from one version to
  the next (`tools/delta.py`). The manifest lists the last ten per operator (`deltas`) and the
  content fingerprint the result must have (`content`); a phone a few versions behind applies
  them in turn, and downloads the whole file when it can't.

## Building locally

```bash
cargo run --release -- --input .cache --out dist --days 28
```

with `.cache/<operator>.zip` the GTFS feeds from Belgian Mobility open data, and optionally
`.cache/intl.zip`: gtfs.de's free long-distance feed
(<https://download.gtfs.de/germany/fv_free/latest.zip>), whose ICE and Eurostar trains through
Belgium are folded into the NMBS file (see `src/intl.rs`).

## Sources

- De Lijn, NMBS/SNCB, MIVB/STIB and TEC: Belgian Mobility open data, CC BY 4.0.
- ICE and Eurostar through Belgium: [GTFS.DE](https://gtfs.de), data by DELFI e.V., CC BY 4.0.
- Across the border (`border`, the lines within about 20 km of Belgium that come near it):
  Germany: [GTFS.DE](https://gtfs.de), data by DELFI e.V., CC BY 4.0. Luxembourg: Administration des
  transports publics, via data.public.lu, CC BY 4.0. France: Ilévia, Fluo Grand Est, Stibus, Transvilles
  and TGL, via transport.data.gouv.fr, Licence Ouverte 2.0. Belgium's outline: Natural Earth, public domain.
- Exit sides: © OpenStreetMap contributors, ODbL.

## Sources and licences

- Timetables: De Lijn, NMBS/SNCB, MIVB/STIB and TEC via
  Belgian Mobility open data, CC BY 4.0.
- Railway tracks (`rail.bin`: Belgium, and the main lines just across its borders,
  from `tools/rail_border.py`) and exit sides (`platform_sides.json`):
  © [OpenStreetMap contributors](https://www.openstreetmap.org/copyright), ODbL.
