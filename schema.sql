-- Compact mobile schema (format 2). Read by mobile/src/data/*.ts; keep both in step.
PRAGMA user_version=2;
CREATE TABLE stops(id INTEGER PRIMARY KEY,name TEXT NOT NULL,x REAL NOT NULL,y REAL NOT NULL,platform TEXT NOT NULL DEFAULT '');
CREATE TABLE routes(id TEXT PRIMARY KEY,num TEXT,name TEXT,mode INT,color TEXT);
CREATE TABLE calendar(service INTEGER PRIMARY KEY,start INT,end INT,days TEXT);
CREATE TABLE exceptions(service INT,day INT,kind INT,PRIMARY KEY(service,day)) WITHOUT ROWID;
-- line: space-separated encoded polylines (precision 1e5); gaps: same, for unmatched rail legs drawn dashed.
CREATE TABLE shapes(id INTEGER PRIMARY KEY,line TEXT NOT NULL,gaps TEXT);
CREATE TABLE patterns(id INTEGER PRIMARY KEY,route TEXT NOT NULL,head TEXT,shape INT,direction TEXT);
CREATE TABLE calls(pattern INT,seq INT,stop INT,dep INT,arr INT,board INT,alight INT,PRIMARY KEY(pattern,seq)) WITHOUT ROWID;
-- num: the train number (NMBS/SNCB only), to match a trip with live data. Apps that don't know it ignore it.
CREATE TABLE trips(pattern INT NOT NULL,service INT NOT NULL,start INT NOT NULL,num INT);
CREATE TABLE metadata(op TEXT,built INT,window_start INT,window_end INT,source_etag TEXT,routes INT,stops INT,patterns INT,trips INT);
-- Train stops only: the side to get out on, looking the way the train goes (1 left, -1 right).
-- Only where OpenStreetMap makes it certain (see tools/platform_sides.py); no row means unknown.
CREATE TABLE exits(pattern INT,seq INT,side INT,PRIMARY KEY(pattern,seq)) WITHOUT ROWID;
-- Other names of a stop, from the feed's translations.txt ("ZUIDSTATION" for "GARE DU MIDI"), for search.
-- Added within format 2: apps that don't know the table ignore it.
CREATE TABLE aliases(alias TEXT NOT NULL,name TEXT NOT NULL,PRIMARY KEY(alias,name)) WITHOUT ROWID;
-- Trains only, from the feed's transfers.txt: the least time NMBS/SNCB allows to change trains, as
-- its own planner uses it. station: the station each train stop belongs to (its UIC number).
-- changes: per station pair (from_stop/to_stop null: any platform), per platform pair, or per
-- platform and train pair (from_num/to_num: train numbers); the most specific rule wins. min in seconds.
-- Added within format 2: apps that don't know the tables ignore them.
CREATE TABLE stations(stop INTEGER PRIMARY KEY,station INT NOT NULL);
CREATE TABLE changes(from_station INT NOT NULL,to_station INT NOT NULL,from_stop INT,to_stop INT,from_num INT,to_num INT,min INT NOT NULL);
