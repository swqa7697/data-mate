WITH objects AS (
 SELECT p.oid,p.pronamespace AS namespace,p.proname AS name,'routine'::text AS kind,
 'pg_catalog.pg_proc'::regclass::oid AS classid FROM pg_catalog.pg_proc p
 UNION ALL
 SELECT t.oid,t.typnamespace,t.typname,'type','pg_catalog.pg_type'::regclass::oid
 FROM pg_catalog.pg_type t WHERE t.typisdefined
 UNION ALL
 SELECT c.oid,c.relnamespace,c.relname,'sequence','pg_catalog.pg_class'::regclass::oid
 FROM pg_catalog.pg_class c WHERE c.relkind='S'
 ) SELECT o.oid,n.nspname::text,o.name::text,o.kind,
 CASE WHEN o.kind='routine' THEN pg_catalog.pg_get_function_identity_arguments(o.oid) END,
 (SELECT e.extname::text FROM pg_catalog.pg_depend d JOIN pg_catalog.pg_extension e ON e.oid=d.refobjid
 WHERE d.classid=o.classid AND d.objid=o.oid AND d.objsubid=0 AND d.refclassid='pg_catalog.pg_extension'::regclass AND d.deptype='e')
 FROM objects o JOIN pg_catalog.pg_namespace n ON n.oid=o.namespace WHERE true
