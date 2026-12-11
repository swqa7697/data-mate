WITH schemas AS MATERIALIZED (
 SELECT oid,nspname FROM pg_catalog.pg_namespace
 WHERE nspname <> 'information_schema' AND left(nspname::text,3) <> 'pg_'
 ), objects AS (
 SELECT c.relnamespace AS namespace,c.relname::text AS name,c.relkind::text AS kind
 FROM pg_catalog.pg_class c JOIN schemas n ON n.oid=c.relnamespace
 WHERE (c.relkind IN ('r','p','v','m','f')) OR c.relkind IN ('S','i','I')
 UNION ALL
 SELECT t.typnamespace,t.typname::text,'enum'::text
 FROM pg_catalog.pg_type t JOIN schemas n ON n.oid=t.typnamespace WHERE t.typtype='e'
 UNION ALL
 SELECT DISTINCT p.pronamespace,p.proname::text COLLATE "C",'function'::text
 FROM pg_catalog.pg_proc p JOIN schemas n ON n.oid=p.pronamespace WHERE p.prokind IN ('f','w')
 ) SELECT n.nspname::text,COALESCE(o.name,''),COALESCE(o.kind,'')
 FROM schemas n LEFT JOIN objects o ON o.namespace=n.oid
 ORDER BY n.nspname::text COLLATE "C",o.name COLLATE "C",o.kind COLLATE "C"
