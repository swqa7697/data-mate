SELECT tgname::text,pg_catalog.pg_get_triggerdef(oid),
 CASE tgenabled WHEN 'O' THEN 'origin' WHEN 'D' THEN 'disabled' WHEN 'R' THEN 'replica' ELSE 'always' END,tgisinternal
 FROM pg_catalog.pg_trigger WHERE tgrelid=$1 ORDER BY tgname::text COLLATE "C"
