SELECT CASE typtype WHEN 'e' THEN 'enum' WHEN 'd' THEN 'domain' WHEN 'c' THEN 'composite' WHEN 'r' THEN 'range' WHEN 'm' THEN 'multirange' WHEN 'p' THEN 'pseudo' ELSE 'base' END,
 typcategory::text,CASE WHEN typbasetype<>0 THEN pg_catalog.format_type(typbasetype,typtypmod) END,
 typnotnull,pg_catalog.pg_get_expr(typdefaultbin,0),typrelid FROM pg_catalog.pg_type WHERE oid=$1
