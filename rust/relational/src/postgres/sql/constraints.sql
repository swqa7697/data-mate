SELECT k.conname::text,
 CASE k.contype WHEN 'p' THEN 'primary' WHEN 'u' THEN 'unique' WHEN 'f' THEN 'foreign' WHEN 'c' THEN 'check' WHEN 'x' THEN 'exclusion' WHEN 'n' THEN 'not_null' ELSE k.contype::text END,
 pg_catalog.pg_get_constraintdef(k.oid)
 FROM pg_catalog.pg_constraint k
 WHERE k.conrelid=$1 ORDER BY k.conname::text COLLATE "C"
