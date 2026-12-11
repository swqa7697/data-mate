WITH RECURSIVE types(oid) AS (
 SELECT unnest($1::oid[]) UNION
 SELECT child FROM types x JOIN pg_catalog.pg_type t ON t.oid=x.oid
 CROSS JOIN LATERAL unnest(ARRAY[t.typbasetype,CASE WHEN t.typcategory='A' AND t.typinput='pg_catalog.array_in'::regproc THEN t.typelem ELSE 0::oid END]) child WHERE child<>0)
 SELECT t.oid,t.typbasetype,CASE WHEN t.typcategory='A' AND t.typinput='pg_catalog.array_in'::regproc THEN t.typelem ELSE 0::oid END,
 CASE WHEN n.nspname='pg_catalog' THEN t.typname::text ELSE pg_catalog.quote_ident(n.nspname)||'.'||pg_catalog.quote_ident(t.typname) END,t.typdelim::text
 FROM types JOIN pg_catalog.pg_type t USING(oid) JOIN pg_catalog.pg_namespace n ON n.oid=t.typnamespace
