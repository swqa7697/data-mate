SELECT n.nspname::text,c.relname::text,at.attname::text FROM pg_catalog.pg_depend d
 JOIN pg_catalog.pg_class c ON c.oid=d.refobjid JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
 JOIN pg_catalog.pg_attribute at ON at.attrelid=c.oid AND at.attnum=d.refobjsubid
 WHERE d.classid='pg_catalog.pg_class'::regclass AND d.objid=$1 AND d.refclassid='pg_catalog.pg_class'::regclass AND d.deptype IN ('a','i') AND c.relkind IN ('r','p','v','m','f')
