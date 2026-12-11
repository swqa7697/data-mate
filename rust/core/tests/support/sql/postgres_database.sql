CREATE SCHEMA picker_vacant; CREATE SCHEMA picker; CREATE SCHEMA picker_empty; GRANT USAGE ON SCHEMA picker,picker_empty TO reader;
CREATE TYPE picker.status AS ENUM ('new','done');
 CREATE TYPE picker.priority AS ENUM ('x'); CREATE SEQUENCE picker.shared;
 CREATE SEQUENCE picker.items_id_seq;
 CREATE EXTENSION hstore SCHEMA picker; ALTER EXTENSION hstore ADD TYPE picker.status;
 CREATE SCHEMA describe_denied; CREATE TABLE describe_denied.items(id int);
 GRANT SELECT ON describe_denied.items TO reader;
 CREATE TABLE picker_empty.unreadable(id int);
 CREATE TABLE picker.unreadable(id int);
 CREATE TABLE picker.column_only(id int, secret text); GRANT SELECT(id) ON picker.column_only TO reader;
 CREATE VIEW picker.a_view AS SELECT 1 AS id;
 CREATE MATERIALIZED VIEW picker.materialized AS SELECT 1 AS id;
 CREATE TABLE picker.partitioned(id int) PARTITION BY RANGE(id);
 CREATE INDEX column_idx ON picker.column_only(id);
 ALTER TABLE picker.unreadable ADD PRIMARY KEY(id);
 CREATE INDEX partitioned_idx ON picker.partitioned(id);
 CREATE FUNCTION picker.lookup(integer) RETURNS integer LANGUAGE sql AS 'SELECT $1';
 CREATE FUNCTION picker.lookup(text) RETURNS text LANGUAGE sql AS 'SELECT $1';
 REVOKE EXECUTE ON FUNCTION picker.lookup(integer),picker.lookup(text) FROM PUBLIC;
 DO $$ BEGIN
 EXECUTE format('CREATE FUNCTION picker.window_probe() RETURNS bigint LANGUAGE internal WINDOW AS %L',
 (SELECT prosrc FROM pg_catalog.pg_proc WHERE oid='pg_catalog.row_number()'::regprocedure));
 END $$;
 CREATE PROCEDURE picker.procedure_probe() LANGUAGE sql AS 'SELECT 1';
 CREATE AGGREGATE picker.aggregate_probe(integer) (SFUNC=pg_catalog.int4pl, STYPE=integer);
 CREATE FOREIGN DATA WRAPPER describe_fdw;
 CREATE SERVER describe_server FOREIGN DATA WRAPPER describe_fdw;
 CREATE FOREIGN TABLE picker.foreign_table(id int) SERVER describe_server;
 GRANT SELECT ON picker.a_view,picker.materialized,picker.partitioned,picker.foreign_table TO reader;
