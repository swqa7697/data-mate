SELECT c.relname::text,am.amname::text,pg_catalog.pg_get_indexdef(i.indexrelid)
 FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class c ON c.oid=i.indexrelid JOIN pg_catalog.pg_am am ON am.oid=c.relam
 WHERE i.indrelid=$1 ORDER BY c.relname::text COLLATE "C"
